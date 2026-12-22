//! x86-64: entry from the loader, the switch to the kernel's own stack and
//! page tables, special registers, ports and the final halt.

pub(crate) mod apic;
pub(crate) mod cpus;
pub(crate) mod image;
pub(crate) mod serial;
mod traps;

pub(crate) use traps::{enable_calls, enter, install as install_traps, prepare, rest, wait};

use core::arch::x86_64::__cpuid;
use core::arch::{asm, naked_asm};
use kest_kernel_core::layout::tail;
use kest_kernel_core::machine::{self, Cpu, RUNNING_CR0, RUNNING_CR4};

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
/// The image must have identical backing under both root tables. Nothing may
/// return to, or borrow from, the loader's stack.
#[unsafe(naked)]
pub(crate) unsafe extern "C" fn switch(
    _root: u64,
    _prepared: &'static mut crate::boot::Prepared,
) -> ! {
    // RDI and RSI pass through to `run`. Nothing touches memory on any
    // stack between the pivot and the CALL, which pushes onto the new one.
    naked_asm!(
        "lea rsp, [rip + {stack} + {size}]",
        "xor ebp, ebp",
        "mov cr3, rdi",
        "call {run}",
        "ud2",
        stack = sym image::KEST_BOOT_STACK,
        size = const image::BOOT_STACK_BYTES,
        run = sym crate::run,
    )
}

/// Panic unless this CPU runs on `root` and its own stack, in the same
/// state the address space was planned for.
pub(crate) fn assert_switched(number: usize, root: u64) {
    let cpu = sample();
    assert!(cpu.cr3 == root && cpu.controls_ready() && cpu.write_back() && cpu.flags_quiet());
    assert!(cpus::stack(number, tail::BOOT_STACK).contains(&cpu.rsp));
}

/// Let programs use floating-point and vector registers.
pub(crate) fn enable_vectors() {
    // SAFETY: Every x86-64 CPU has SSE. The kernel itself never uses these
    // registers, and it saves them when it switches threads.
    unsafe {
        asm!("mov cr0, {}", "mov cr4, {}", in(reg) RUNNING_CR0, in(reg) RUNNING_CR4,
            options(nostack, preserves_flags));
    }
}

/// Use another set of page tables. This also drops every cached translation.
///
/// # Safety
/// `root` must map the kernel exactly as the active root does.
pub(crate) unsafe fn load_root(root: u64) {
    // SAFETY: Guaranteed by the caller.
    unsafe { asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags)) }
}

/// The address that caused the last page fault.
fn fault_address() -> u64 {
    let address;
    // SAFETY: Reading CR2 has no side effect.
    unsafe { asm!("mov {}, cr2", out(reg) address, options(nomem, nostack, preserves_flags)) };
    address
}

/// # Safety
/// The register must exist and `value` must be valid for it.
unsafe fn write_msr(register: u32, value: u64) {
    // SAFETY: Guaranteed by the caller.
    unsafe {
        asm!("wrmsr", in("ecx") register, in("eax") value as u32,
            in("edx") (value >> 32) as u32, options(nostack, preserves_flags));
    }
}

/// # Safety
/// The register must exist.
unsafe fn read_msr(register: u32) -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: Guaranteed by the caller.
    unsafe {
        asm!("rdmsr", in("ecx") register, out("eax") low, out("edx") high,
            options(nostack, preserves_flags));
    }
    u64::from(high) << 32 | u64::from(low)
}

/// Read one, two or four bytes from a port.
pub(crate) fn read_port(port: u16, width: u8) -> u32 {
    let mut value: u32 = 0;
    // SAFETY: Port input writes only EAX. Which ports may be read is decided
    // by the kernel or by whoever holds the port range.
    unsafe {
        match width {
            1 => asm!("in al, dx", in("dx") port, inout("eax") value,
                options(nomem, nostack, preserves_flags)),
            2 => asm!("in ax, dx", in("dx") port, inout("eax") value,
                options(nomem, nostack, preserves_flags)),
            4 => asm!("in eax, dx", in("dx") port, out("eax") value,
                options(nomem, nostack, preserves_flags)),
            _ => panic!("unsupported port width"),
        }
    }
    value
}

pub(crate) fn write_port(port: u16, width: u8, value: u32) {
    // SAFETY: Port output touches no memory. A device that can be told to
    // write to memory is only reachable by a program that was trusted with
    // it, because there is no IOMMU isolation yet.
    unsafe {
        match width {
            1 => asm!("out dx, al", in("dx") port, in("al") value as u8,
                options(nomem, nostack, preserves_flags)),
            2 => asm!("out dx, ax", in("dx") port, in("ax") value as u16,
                options(nomem, nostack, preserves_flags)),
            4 => asm!("out dx, eax", in("dx") port, in("eax") value,
                options(nomem, nostack, preserves_flags)),
            _ => panic!("unsupported port width"),
        }
    }
}

/// Copy bytes that a program may be changing at the same time.
///
/// # Safety
/// `to` must be writable and `from` readable for `bytes`, and the two must
/// not overlap.
pub(crate) unsafe fn copy(to: *mut u8, from: *const u8, bytes: usize) {
    // SAFETY: Guaranteed by the caller. The direction flag is clear in the
    // kernel. Unlike a Rust copy, this has no opinion about racing writes.
    unsafe {
        asm!("rep movsb", inout("rcx") bytes => _, inout("rdi") to => _,
            inout("rsi") from => _, options(nostack, preserves_flags));
    }
}

/// Save the floating-point and vector registers.
///
/// # Safety
/// `area` must be 512 writable bytes on a 16-byte boundary.
pub(crate) unsafe fn save_vectors(area: *mut u64) {
    // SAFETY: Guaranteed by the caller. `enable_vectors` ran at boot.
    unsafe { asm!("fxsave64 [{}]", in(reg) area, options(nostack, preserves_flags)) }
}

/// # Safety
/// `area` must hold a state that core initialised or this kernel saved.
pub(crate) unsafe fn restore_vectors(area: *const u64) {
    // SAFETY: Guaranteed by the caller.
    unsafe { asm!("fxrstor64 [{}]", in(reg) area, options(nostack, preserves_flags)) }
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
