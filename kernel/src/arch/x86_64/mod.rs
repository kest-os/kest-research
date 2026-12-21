//! The single boot CPU: entry from the loader, the switch to the kernel's
//! own stack and page tables, CPU state sampling and the final halt.

mod exception;
pub(crate) mod image;
pub(crate) mod serial;
pub(crate) mod timer;

pub(crate) use exception::{Context, install as install_exceptions};

use core::arch::x86_64::__cpuid;
use core::arch::{asm, naked_asm};
use kest_kernel_core::dispatch::{Role, Wait};
use kest_kernel_core::machine::{self, Cpu};
use kest_kernel_core::output::Output;
use kest_kernel_core::program::Outcome;

/// Model-specific register (MSR) holding long-mode and no-execute bits.
const EFER: u32 = 0xc000_0080;
/// Model-specific register (MSR) holding the Page Attribute Table (PAT).
const PAT: u32 = 0x277;

/// CPUID leaves and the feature bits read from them.
const FEATURES: u32 = 1;
const FEATURES_EDX_PAT: u32 = 1 << 16;
const HIGHEST_EXTENDED_LEAF: u32 = 0x8000_0000;
const EXTENDED_FEATURES: u32 = 0x8000_0001;
const EXTENDED_FEATURES_EDX_GIGABYTE_PAGES: u32 = 1 << 26;
const ADDRESS_SIZES: u32 = 0x8000_0008;

// SAFETY: This binary owns the unique ELF entry and its executable section.
// The loader supplies a writable, aligned System V stack at CPL 0 (kernel
// privilege). PUSHFQ saves RFLAGS before CLI/CLD change them; the stub then
// restores RSP and tail-enters the non-returning Rust entry with RFLAGS,
// entry RSP and CR3 (root table) as its three arguments.
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.entry")]
#[unsafe(naked)]
unsafe extern "C" fn _start() -> ! {
    naked_asm!(
        "pushfq",
        "cli",
        "cld",
        "pop rdi",
        "mov rsi, rsp",
        "mov rdx, cr3",
        "jmp {}",
        sym crate::enter,
    )
}

/// Leave the loader's stack and page tables for good and continue in
/// [`crate::run`].
///
/// # Safety
/// Call once with interrupts masked and a fully checked, inactive `root`.
/// Code, state, descriptors and stacks must have identical backing under
/// both root tables. Nothing may return to, or borrow from, the loader's
/// stack.
#[unsafe(naked)]
pub(crate) unsafe extern "C" fn switch(
    _memory: &'static mut crate::memory::Memory,
    _root: u64,
) -> ! {
    // RDI (`memory`) and RSI (`root`) pass through to `run`. Pivot RSP first;
    // nothing touches memory on any stack until CALL pushes onto the new one.
    naked_asm!(
        "lea rsp, [rip + {stack} + {size}]",
        "xor ebp, ebp",
        "mov cr3, rsi",
        "call {run}",
        "ud2",
        stack = sym image::KEST_BOOT_STACK,
        size = const image::BOOT_STACK_BYTES,
        run = sym crate::run,
    )
}

/// Run one turn with a private deadline and retire it before reuse.
///
/// # Safety
/// Call on the boot CPU after timer routing with interrupts masked.
/// Hold the verified private root and its backing exclusively until
/// return. Both roots must share the kernel mappings.
/// Use only this program's initial or last interrupted context, in
/// supervisor memory shared by both roots.
/// Supply only this launch's grants. A suspended caller must retain
/// its verified frames and context until completion or cancellation.
pub(crate) unsafe fn run_program(
    root: u64,
    context: &mut Context,
    output: &mut Output,
    mut role: Role<'_>,
) -> Result<Outcome, Wait> {
    let budget = match &mut role {
        Role::Reader(port, owner) => {
            if let Some(result) = port.take(*owner) {
                match result {
                    Ok((count, words)) => context.data(count, words),
                    Err(status) => context.reply(status),
                }
            }
            Some(port.reader_ticks(*owner))
        }
        Role::Source(port) => {
            if let Some((count, words)) = port.fetch() {
                context.data(count, words);
            } else {
                context.reply(port.fetch_status().unwrap_or(0));
            }
            Some(port.provider_ticks())
        }
        Role::Prompt(session) => Some(session.ticks()),
        Role::Client(_, client) => {
            if client.admitted() {
                context.complete_read(client.take().expect("client still waiting"));
            }
            Some(client.ticks())
        }
        Role::Block(_, _, grant) => {
            if let Some(words) = grant.take() {
                context.complete_read(kest_kernel_core::service::Reply::Data(words));
            }
            Some(grant.ticks())
        }
        Role::Member(port, owner) => {
            if port.client(*owner).admitted() {
                context.complete_read(port.take(*owner).expect("client still waiting"));
            }
            Some(port.client(*owner).ticks())
        }
        Role::Server(port) => {
            if let Some(id) = port.resume() {
                context.reply(id);
            }
            Some(port.ticks())
        }
        _ => None,
    };
    if let Some(ticks) = budget {
        if !timer::arm_for(ticks) {
            assert_eq!(timer::retire(), 0);
            return Err(Wait::Exhausted);
        }
    } else {
        timer::arm();
    }
    loop {
        // SAFETY: The caller holds the verified address space and context.
        // Only the result and granted data registers can change
        // before re-entry. Only user execution enables interrupts.
        let raw = unsafe { exception::kest_run_program(root, context) };
        if !matches!(raw, exception::SESSION_RETURN | exception::APPEND_RETURN) {
            return Ok(Outcome::decode(raw, timer::retire()).expect("invalid program result"));
        }
        if matches!(role, Role::CancelOnEntry) {
            assert_eq!(timer::retire(), 0);
            return Err(Wait::Cancelled);
        }
        // Immediate replies, including denials, keep any pending IRQ.
        if raw == exception::APPEND_RETURN {
            context.append(output);
        } else {
            let (handle, id) = context.arguments();
            if let Some(result) = role.input(handle, id) {
                match result {
                    Ok((count, words)) => context.data(count, words),
                    Err(status) => context.reply(status),
                }
                continue;
            }
            match role.request(handle, id, context.words(), timer::remaining) {
                Ok(wait) => {
                    if wait == Wait::Busy {
                        context.reply(kest_kernel_core::service::BUSY);
                    }
                    assert_eq!(timer::retire(), 0);
                    return Err(wait);
                }
                Err(reply) => context.reply(reply),
            }
        }
    }
}

/// Panic unless the CPU runs on `root` and the boot stack, in the same
/// state the address space was planned for.
pub(crate) fn assert_switched(root: u64) {
    let cpu = sample();
    assert!(cpu.cr3 == root && cpu.controls_ready() && cpu.write_back() && cpu.flags_quiet());
    assert!(image::boot_stack().contains(&cpu.rsp));
}

pub(crate) fn sample() -> Cpu {
    let (flags, rsp, cr0, cr3, cr4): (u64, u64, u64, u64, u64);
    let (efer_low, efer_high): (u32, u32);
    // SAFETY: Runs at CPL 0 with no red zone. PUSHFQ is balanced before RSP
    // is read, and RFLAGS is saved before MOV from CR registers can leave
    // flags undefined. Every CPU in long mode has the EFER MSR.
    unsafe {
        asm!(
            "pushfq", "pop {}", "mov {}, rsp",
            "mov {}, cr0", "mov {}, cr3", "mov {}, cr4", "rdmsr",
            out(reg) flags, out(reg) rsp, out(reg) cr0, out(reg) cr3, out(reg) cr4,
            in("ecx") EFER, out("eax") efer_low, out("edx") efer_high,
        );
    }
    let mut pat = 0u32;
    if __cpuid(FEATURES).edx & FEATURES_EDX_PAT != 0 {
        // SAFETY: CPUID reports the page attribute table, so its register
        // exists.
        unsafe {
            asm!("rdmsr", in("ecx") PAT, out("eax") pat, out("edx") _, options(nostack));
        }
    }
    Cpu {
        flags,
        rsp,
        cr0,
        cr3,
        cr4,
        efer: u64::from(efer_high) << 32 | u64::from(efer_low),
        // The table's first entry is its lowest byte.
        pat0: pat as u8,
        gigabyte_pages: __cpuid(EXTENDED_FEATURES).edx & EXTENDED_FEATURES_EDX_GIGABYTE_PAGES != 0,
    }
}

/// The width of a physical address in bits, if the CPU reports a
/// supported one.
pub(crate) fn physical_bits() -> Option<u8> {
    // CPUID is always available in long mode, and a leaf the CPU does not
    // have returns harmless data that the calculation ignores.
    machine::physical_bits(
        __cpuid(HIGHEST_EXTENDED_LEAF).eax,
        __cpuid(ADDRESS_SIZES).eax,
    )
}

/// Stop the CPU for good. A non-maskable interrupt can wake it, and its
/// handler then halts again.
// SAFETY: At CPL 0 the kernel may mask interrupts and halt. The loop uses no
// stack, so it is safe to enter on any stack, including an abandoned one.
#[unsafe(naked)]
pub(crate) extern "C" fn halt() -> ! {
    naked_asm!("cli", "2:", "hlt", "jmp 2b");
}
