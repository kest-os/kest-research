//! What a Kest program uses to talk to the kernel and to services.
//!
//! [`object`] wraps each kernel object in a type that closes its handle when
//! dropped. [`startup`] finds the handles a program was given. [`launch`]
//! starts another program, [`thread`] another thread, and [`map`] makes
//! memory accessible. [`console`] talks to the console service, and `print!`
//! writes to it.
//!
//! [`block`], [`net`], [`inet`], [`files`] and [`random`] are contracts: what
//! clients of such a service may rely on, a client and a loop that serves one.
//! [`pci`] and [`virtio`] help with writing a driver, and [`testing`] with
//! testing a contract.
#![no_std]

#[cfg(test)]
extern crate std;

pub mod block;
mod clients;
pub mod console;
pub mod elf;
pub mod files;
pub mod inet;
pub mod input;
pub mod launch;
pub mod map;
pub mod net;
pub mod object;
pub mod pci;
pub mod random;
pub mod startup;
pub mod sys;
pub mod system;
pub mod testing;
pub mod thread;
pub mod virtio;

pub use kest_abi::{Call, Error, FOREVER, PAGE, bundle, registers, rights};

pub type Result<T> = core::result::Result<T, Error>;

/// Nanoseconds since boot.
pub fn now() -> u64 {
    sys::clock()
}

/// End the program.
pub fn exit(code: u64) -> ! {
    sys::exit(code, true)
}

/// End only the calling thread.
pub fn end_thread() -> ! {
    sys::exit(0, false)
}

/// The code a program ends with after a panic.
pub const PANICKED: u64 = 101;

#[cfg(target_os = "none")]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    println!("{info}");
    exit(PANICKED)
}

/// Define the entry point. `main` returns the exit code.
#[macro_export]
macro_rules! main {
    ($main:path) => {
        #[cfg(target_os = "none")]
        $crate::entry!($crate::startup::enter::<{ 0 }>);

        #[cfg(target_os = "none")]
        #[unsafe(no_mangle)]
        extern "Rust" fn kest_main() -> u64 {
            $main()
        }
    };
}

/// Define the first instruction of a program: call a function that never
/// returns with the registers the kernel supplied.
#[macro_export]
macro_rules! entry {
    ($start:path) => {
        // SAFETY: The linker script puts this symbol at the program's entry
        // point. The kernel starts the first thread with an aligned stack,
        // and CALL leaves it as a function expects it.
        #[unsafe(no_mangle)]
        #[unsafe(link_section = ".text.start")]
        #[unsafe(naked)]
        unsafe extern "C" fn _start() -> ! {
            core::arch::naked_asm!(
                "xor ebp, ebp",
                "mov rcx, r10",
                "call {}",
                "ud2",
                sym $start,
            )
        }
    };
}
