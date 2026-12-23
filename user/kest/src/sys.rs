//! The `syscall` instruction, once.

use kest_abi::{Call, Error};

/// What the kernel left in the result registers.
#[derive(Clone, Copy, Debug, Default)]
pub struct Results {
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub r10: u64,
    pub r8: u64,
    pub r9: u64,
    pub r12: u64,
    pub r13: u64,
}

/// Ask the kernel for something. Memory that another handle or mapping
/// refers to can change across this call.
#[cfg(not(test))]
pub fn call(call: Call, arguments: [u64; 6]) -> Result<Results, Error> {
    let [rdi, rsi, rdx, r10, r8, r9] = arguments;
    let mut results = Results::default();
    let mut status = call as u64;
    // SAFETY: The kernel changes only the listed registers and what the
    // handles permit. Unmapping memory that is still in use is the one way
    // to break this program, and `map` prevents it.
    unsafe {
        core::arch::asm!(
            "syscall",
            inout("rax") status,
            inout("rdi") rdi => results.rdi,
            inout("rsi") rsi => results.rsi,
            inout("rdx") rdx => results.rdx,
            inout("r10") r10 => results.r10,
            inout("r8") r8 => results.r8,
            inout("r9") r9 => results.r9,
            out("r12") results.r12,
            out("r13") results.r13,
            out("rcx") _,
            out("r11") _,
            options(nostack),
        );
    }
    if status == 0 {
        Ok(results)
    } else {
        Err(Error::from_raw(status).unwrap_or(Error::UnknownCall))
    }
}

/// There is no kernel on the host. A test sees what it would have been asked.
#[cfg(test)]
pub fn call(call: Call, arguments: [u64; 6]) -> Result<Results, Error> {
    ASKED.with_borrow_mut(|asked| asked.push((call, arguments)));
    REFUSAL.take().map_or(Ok(Results::default()), Err)
}

#[cfg(test)]
std::thread_local! {
    pub static ASKED: core::cell::RefCell<std::vec::Vec<(Call, [u64; 6])>> = const {
        core::cell::RefCell::new(std::vec::Vec::new())
    };
    /// How the next call fails, if it does.
    pub static REFUSAL: core::cell::Cell<Option<Error>> = const { core::cell::Cell::new(None) };
}

pub fn clock() -> u64 {
    call(Call::Clock, [0; 6]).map_or(0, |results| results.rdi)
}

pub fn yield_now() {
    let _ = call(Call::Yield, [0; 6]);
}

/// End the calling thread, and every other thread if `all`.
pub fn exit(code: u64, all: bool) -> ! {
    let _ = call(Call::Exit, [code, all.into(), 0, 0, 0, 0]);
    unreachable!("a thread cannot survive its end")
}
