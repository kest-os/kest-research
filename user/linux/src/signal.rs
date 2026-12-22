//! Signals: what a program asked for and the frame that a handler gets.

use crate::{Errno, Result};
use kest::registers as at;

pub const ILL: u8 = 4;
pub const TRAP: u8 = 5;
pub const ABRT: u8 = 6;
pub const BUS: u8 = 7;
pub const FPE: u8 = 8;
pub const KILL: u8 = 9;
pub const SEGV: u8 = 11;
pub const PIPE: u8 = 13;
pub const CHLD: u8 = 17;
pub const CONT: u8 = 18;
pub const STOP: u8 = 19;
pub const URG: u8 = 23;
pub const WINCH: u8 = 28;
/// The highest number.
pub const LAST: u8 = 64;

const DEFAULT: u64 = 0;
const IGNORE: u64 = 1;

const NO_CHILDREN: u64 = 2;
const ON_STACK: u64 = 0x0800_0000;
const RESTART: u64 = 0x1000_0000;
const DO_NOT_MASK: u64 = 0x4000_0000;
const ONCE: u64 = 0x8000_0000;

// Reasons, as `si_code` gives them.
pub const FROM_THREAD: i32 = -6;
pub const FROM_PROGRAM: i32 = 0;
/// A child ended by itself, or because of a signal.
pub const CHILD_EXITED: i32 = 1;
pub const CHILD_KILLED: i32 = 2;
pub const NOT_MAPPED: i32 = 1;
pub const NOT_ALLOWED: i32 = 2;
pub const FROM_CPU: i32 = 128;

/// The number of a signal that a program names, or zero.
pub fn number(number: u64) -> Result<u8> {
    let number = u8::try_from(number).ok();
    number.filter(|&number| number <= LAST).ok_or(Errno::INVAL)
}

/// A set of signals has bit `number - 1` for each.
pub fn bit(number: u8) -> u64 {
    1 << (number - 1)
}

/// What a program asked for, in the order of the kernel's structure:
/// handler, flags, the function that returns, and what to block meanwhile.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Action(pub [u64; 4]);

/// What happens when a signal arrives.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Effect {
    Nothing,
    End,
    Handle,
}

impl Action {
    pub fn effect(&self, number: u8) -> Effect {
        match self.0[0] {
            DEFAULT if matches!(number, CHLD | CONT | URG | WINCH) => Effect::Nothing,
            DEFAULT => Effect::End,
            IGNORE => Effect::Nothing,
            _ => Effect::Handle,
        }
    }

    /// Whether a call that this signal ends early is made again.
    pub fn restarts(&self) -> bool {
        self.0[1] & RESTART != 0
    }

    pub fn is_once(&self) -> bool {
        self.0[1] & ONCE != 0
    }

    /// Whether a child that ends is forgotten at once.
    pub fn leaves_no_children(&self) -> bool {
        self.0[0] == IGNORE || self.0[1] & NO_CHILDREN != 0
    }

    /// What is blocked while the handler runs.
    pub fn mask(&self, number: u8, before: u64) -> u64 {
        let own = if self.0[1] & DO_NOT_MASK == 0 {
            bit(number)
        } else {
            0
        };
        (before | self.0[3] | own) & BLOCKABLE
    }
}

/// Nobody can block these two.
pub const BLOCKABLE: u64 = !(1 << (KILL - 1) | 1 << (STOP - 1));

/// A second stack for handlers.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Stack {
    pub start: u64,
    pub bytes: u64,
}

impl Stack {
    pub fn contains(&self, address: u64) -> bool {
        address.wrapping_sub(self.start) < self.bytes
    }
}

/// Why the signal was sent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cause {
    pub number: u8,
    /// `si_code`.
    pub code: i32,
    /// Where memory was missing, or who sent the signal.
    pub detail: u64,
    /// How a child ended.
    pub status: u8,
    pub vector: u64,
    pub error: u64,
}

// Word positions within the frame, which starts at the stack pointer that
// the handler sees: the return address, `ucontext_t`, `siginfo_t` and the
// vector registers.
const CONTEXT: usize = 1;
const STACK: usize = CONTEXT + 2;
const REGISTERS: usize = CONTEXT + 5;
/// Selectors, the error, the vector, the mask and the address follow.
const SELECTORS: usize = REGISTERS + 18;
const VECTORS: usize = REGISTERS + 23;
const MASK: usize = CONTEXT + 37;
/// The C library's structure has a mask of 128 bytes.
const INFO: usize = MASK + 16;
const FLOAT: usize = INFO + 17;
const FLOAT_WORDS: usize = 64;
/// Keep the vector registers aligned to 16 bytes while the stack pointer
/// is eight bytes off, as after a call.
pub const WORDS: usize = FLOAT + FLOAT_WORDS;
pub const BYTES: u64 = WORDS as u64 * 8;
const _: () = assert!(FLOAT % 2 == 1);

/// The kernel's order in `struct sigcontext`.
const ORDER: [usize; 18] = [
    at::R8,
    at::R9,
    at::R10,
    at::R11,
    at::R12,
    at::R13,
    at::R14,
    at::R15,
    at::RDI,
    at::RSI,
    at::RBP,
    at::RBX,
    at::RDX,
    at::RAX,
    at::RCX,
    at::RSP,
    at::RIP,
    at::FLAGS,
];

/// The red zone, which belongs to the interrupted function.
const RED_ZONE: u64 = 128;
/// CS and SS of a program, as Linux has them.
const USER_SELECTORS: u64 = 0x33 | 0x2b << 48;
/// Only these flags change when a handler starts: direction and trap.
const CLEARED: u64 = 0x500;

pub type Registers = [u64; at::WORDS];

/// Build the frame of a handler and set `registers` to run it. Returns the
/// frame, which belongs at the new stack pointer.
pub fn enter(
    registers: &mut Registers,
    action: &Action,
    cause: &Cause,
    mask: u64,
    alternate: Stack,
) -> Option<[u64; WORDS]> {
    let [handler, flags, back, _] = action.0;
    let now = registers[at::RSP];
    let top = if flags & ON_STACK != 0 && alternate.bytes != 0 && !alternate.contains(now) {
        alternate.start.checked_add(alternate.bytes)?
    } else {
        now.checked_sub(RED_ZONE)?
    };
    let pointer = (top.checked_sub(BYTES)? & !15).checked_sub(8)?;
    let mut frame = [0; WORDS];
    frame[0] = back;
    frame[STACK] = alternate.start;
    // Whether the stack was in use, or that there is none.
    frame[STACK + 1] = match alternate.bytes {
        0 => 2,
        _ => alternate.contains(now).into(),
    };
    frame[STACK + 2] = alternate.bytes;
    for (index, register) in ORDER.into_iter().enumerate() {
        frame[REGISTERS + index] = registers[register];
    }
    let detail = if cause.vector == PAGE_FAULT {
        cause.detail
    } else {
        0
    };
    frame[SELECTORS] = USER_SELECTORS;
    frame[SELECTORS + 1..SELECTORS + 5].copy_from_slice(&[cause.error, cause.vector, mask, detail]);
    frame[VECTORS] = pointer + FLOAT as u64 * 8;
    frame[MASK] = mask;
    frame[INFO] = cause.number.into();
    frame[INFO + 1] = u64::from(cause.code as u32);
    frame[INFO + 2] = cause.detail;
    frame[INFO + 3] = cause.status.into();
    frame[FLOAT..].copy_from_slice(&registers[at::FLOAT..]);

    registers[at::RSP] = pointer;
    registers[at::RIP] = handler;
    registers[at::RAX] = 0;
    registers[at::RDI] = cause.number.into();
    registers[at::RSI] = pointer + INFO as u64 * 8;
    registers[at::RDX] = pointer + CONTEXT as u64 * 8;
    registers[at::FLAGS] &= !CLEARED;
    Some(frame)
}

const PAGE_FAULT: u64 = 14;

/// Undo [`enter`] with a frame that the handler may have changed. Returns
/// the mask. The handler has already taken its return address, so its stack
/// pointer is eight bytes above the frame.
pub fn leave(registers: &mut Registers, frame: &[u64; WORDS]) -> u64 {
    for (index, register) in ORDER.into_iter().enumerate() {
        registers[register] = frame[REGISTERS + index];
    }
    registers[at::FLOAT..].copy_from_slice(&frame[FLOAT..]);
    frame[MASK] & BLOCKABLE
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAUSE: Cause = Cause {
        number: SEGV,
        code: 1,
        detail: 0xbad,
        status: 3,
        vector: 14,
        error: 6,
    };

    fn registers() -> Registers {
        let mut registers = core::array::from_fn(|index| 0x100 + index as u64);
        registers[at::RSP] = 0x9_0000 + 40;
        registers
    }

    #[test]
    fn a_handler_gets_a_frame_and_the_thread_goes_on_as_it_was() {
        let action = Action([0x4000, 0, 0x5000, bit(ABRT)]);
        let before = registers();
        let mut changed = before;
        let frame = enter(&mut changed, &action, &CAUSE, 5, Stack::default()).unwrap();
        let pointer = changed[at::RSP];
        assert_eq!(pointer % 16, 8, "as after a call");
        assert!(pointer + BYTES <= before[at::RSP] - RED_ZONE);
        assert_eq!(changed[at::RIP], 0x4000);
        assert_eq!(changed[at::RDI], SEGV.into());
        assert_eq!(frame[0], 0x5000);

        // The offsets that `ucontext_t` and `siginfo_t` have in C.
        let word = |address: u64| frame[((address - pointer) / 8) as usize];
        let context = changed[at::RDX];
        assert_eq!(word(context + 40), before[at::R8]);
        assert_eq!(word(context + 144), before[at::RAX]);
        assert_eq!(word(context + 160), before[at::RSP]);
        assert_eq!(word(context + 168), before[at::RIP]);
        assert_eq!(word(context + 192), 6, "error");
        assert_eq!(word(context + 200), 14, "vector");
        assert_eq!(word(context + 216), 0xbad);
        let vectors = word(context + 224);
        assert!(vectors.is_multiple_of(16));
        assert_eq!(word(vectors), before[at::FLOAT]);
        assert_eq!(word(context + 296), 5);
        let info = changed[at::RSI];
        assert_eq!([0, 8, 16, 24].map(|at| word(info + at)), [11, 1, 0xbad, 3]);

        let mask = leave(&mut changed, &frame);
        assert_eq!((changed, mask), (before, 5));
    }

    #[test]
    fn a_second_stack_is_used_unless_the_thread_is_already_on_it() {
        let alternate = Stack {
            start: 0x2_0000,
            bytes: 0x4000,
        };
        let wanted = Action([0x4000, ON_STACK, 0, 0]);
        let mut changed = registers();
        enter(&mut changed, &wanted, &CAUSE, 0, alternate).unwrap();
        assert!(alternate.contains(changed[at::RSP]));
        let first = changed[at::RSP];
        enter(&mut changed, &wanted, &CAUSE, 0, alternate).unwrap();
        assert!(alternate.contains(changed[at::RSP]) && changed[at::RSP] < first);
        let mut changed = registers();
        enter(
            &mut changed,
            &Action([0x4000, 0, 0, 0]),
            &CAUSE,
            0,
            alternate,
        )
        .unwrap();
        assert!(!alternate.contains(changed[at::RSP]));

        let mut low = registers();
        low[at::RSP] = 100;
        assert!(enter(&mut low, &wanted, &CAUSE, 0, Stack::default()).is_none());
    }

    #[test]
    fn effects_and_masks_follow_the_request() {
        let default = Action::default();
        assert_eq!(default.effect(SEGV), Effect::End);
        assert_eq!(default.effect(CHLD), Effect::Nothing);
        assert_eq!(Action([1, 0, 0, 0]).effect(SEGV), Effect::Nothing);
        let action = Action([0x4000, 0, 0, u64::MAX]);
        assert_eq!(action.effect(SEGV), Effect::Handle);
        assert_eq!(action.mask(SEGV, 0) & bit(KILL), 0);
        let open = Action([0x4000, DO_NOT_MASK | ONCE, 0, bit(ABRT)]);
        assert_eq!(open.mask(SEGV, 0), bit(ABRT));
        assert!(open.is_once() && !action.is_once());
    }
}
