//! Does one thing that must fail, or one thing that must survive.
//!
//! `check` starts this program with the name of an action and looks at how
//! it ends. Reaching the end of a forbidden action exits with 99.
#![no_std]
#![no_main]

use core::arch::asm;
use kest::launch::{STACK_PAGES, STACK_TOP};
use kest::map::Mapping;
use kest::object::{Channel, Memory, Message};
use kest::{FOREVER, startup};

kest::main!(main);

const SURVIVED: u64 = 99;

/// Bytes of `ud2` in writable memory.
static mut LANDING: [u8; 2] = [0x0f, 0x0b];
static CONSTANT: u64 = 7;

/// Run instructions that the CPU must not complete for a program.
macro_rules! forbidden {
    ($($assembly:tt)*) => {{
        // SAFETY: The CPU raises an exception instead, and the kernel ends
        // this program.
        unsafe { asm!($($assembly)*) }
    }};
}

fn read(address: u64) {
    // SAFETY: Either the read is allowed, or the kernel ends this program.
    unsafe {
        asm!("mov {0}, [{0}]", inout(reg) address => _, options(nostack, readonly, preserves_flags));
    }
}

fn write(address: u64) {
    // SAFETY: The caller names memory that this program must not be able to
    // change, so the kernel ends it before the write happens.
    unsafe {
        asm!("mov qword ptr [{0}], 1", in(reg) address, options(nostack, preserves_flags));
    }
}

fn jump(address: u64) {
    // SAFETY: The target is not executable.
    unsafe { asm!("call {0}", in(reg) address, clobber_abi("C")) }
}

fn main() -> u64 {
    let action = startup::arguments();
    match action {
        b"read-null" => read(8),
        b"read-kernel-image" => read(0xffff_ffff_8000_0000),
        b"read-direct-map" => read(0xffff_8000_0010_0000),
        b"read-interrupt-controller" => read(0xffff_ffff_0000_0000),
        b"read-below-stack" => read(STACK_TOP - STACK_PAGES * kest::PAGE - 8),
        b"write-code" => write(0x40_0000),
        b"write-constant" => write((&raw const CONSTANT).addr() as u64),
        b"write-startup" => write(kest_startup()),
        b"execute-data" => jump((&raw const LANDING).addr() as u64),
        b"execute-stack" => {
            let code = [0x0fu8, 0x0b];
            jump(code.as_ptr().addr() as u64);
        }
        b"halt" => forbidden!("hlt"),
        b"mask-interrupts" => forbidden!("cli"),
        b"port" => forbidden!("in al, dx", in("dx") 0x3f8, out("al") _),
        b"load-root" => forbidden!("mov {}, cr3", out(reg) _),
        b"software-interrupt" => forbidden!("int 0x20"),
        b"invalid-instruction" => forbidden!("ud2"),
        b"breakpoint" => forbidden!("int3"),
        b"divide" => {
            forbidden!("div {0:e}", in(reg) 0, inout("eax") 1 => _, inout("edx") 0 => _);
        }
        // Trace every instruction, starting with the one after POPF.
        b"single-step" => {
            forbidden!("pushfq", "or qword ptr [rsp], 0x100", "popfq", "nop");
        }
        // Load a selector for the kernel's data segment.
        b"kernel-selector" => forbidden!("mov ds, {0:x}", in(reg) 0x10),
        b"serve" => return serve(),
        b"strange-flags" => return strange_flags(),
        b"no-stack" => no_stack(),
        b"scribble" => scribble(),
        b"spin" => loop {
            core::hint::spin_loop();
        },
        _ => return 1,
    }
    SURVIVED
}

fn kest_startup() -> u64 {
    startup::arguments().as_ptr().addr() as u64 & !(kest::PAGE - 1)
}

/// Write to borrowed memory until it is taken away.
fn scribble() -> ! {
    let space = startup::space();
    let memory = Memory::from_raw(startup::require("memory"));
    let Ok(mapping) = Mapping::new(&space, &memory, true) else {
        kest::exit(1);
    };
    loop {
        for offset in (0..mapping.len()).step_by(8) {
            mapping.write(offset, u64::MAX);
        }
    }
}

/// Take one call and end without answering it.
fn serve() -> u64 {
    let listen = Channel::from_raw(startup::require(startup::LISTEN));
    match listen.receive(FOREVER) {
        Ok(Message::Call { .. }) => 0,
        _ => 1,
    }
}

/// Enter the kernel with the direction and alignment flags set. Neither may
/// change how the kernel runs, and both must still be set afterwards.
fn strange_flags() -> u64 {
    const FLAGS: u64 = 1 << 18 | 1 << 10;
    let after: u64;
    // SAFETY: The flags are restored before any other code runs. The call
    // is `Clock`, which changes RDI besides RAX, RCX and R11.
    unsafe {
        asm!(
            "pushfq",
            "or qword ptr [rsp], {flags}",
            "popfq",
            "mov eax, 2",
            "syscall",
            "pushfq",
            "pop {after}",
            "push 2",
            "popfq",
            flags = const FLAGS,
            after = out(reg) after,
            out("rax") _, out("rdi") _, out("rcx") _, out("r11") _,
        );
    }
    u64::from(after & FLAGS != FLAGS)
}

/// Use the CPU across several timer interrupts, and call the kernel, while
/// the stack pointer names the kernel. Then exit with 5.
fn no_stack() -> ! {
    // SAFETY: Nothing uses the stack again. The loop and both calls only
    // use registers.
    unsafe {
        asm!(
            "mov rsp, {kernel}",
            "mov eax, 2",
            "syscall",
            "mov rbx, rdi",
            "add rbx, 20000000",    // 20 ms
            "2:",
            "mov eax, 2",
            "syscall",
            "cmp rdi, rbx",
            "jb 2b",
            "xor eax, eax",
            "mov edi, 5",
            "xor esi, esi",
            "syscall",
            "ud2",
            kernel = in(reg) 0xffff_ffff_8000_0000_u64,
            options(noreturn),
        )
    }
}
