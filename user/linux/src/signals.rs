//! Delivering signals.
//!
//! A signal reaches a thread that is stopped here, for a call or a fault.
//! One that only computes learns about it with its next call.

use crate::process::{Process, Wait};
use kest::registers as at;
use kest_linux::signal::{self, Action, BLOCKABLE, Cause, Effect, Registers, Stack};
use kest_linux::{Errno, Result};

const SET_BYTES: u64 = 8;

impl Process<'_> {
    /// The next signal that a thread has to deal with.
    pub fn pending(&mut self, index: usize) -> Option<u8> {
        let thread = self.thread(index)?;
        let open = thread.pending & !thread.mask;
        if open == 0 {
            return None;
        }
        thread.pending &= !(1 << open.trailing_zeros());
        Some(open.trailing_zeros() as u8 + 1)
    }

    /// Do what the program asked for when this signal arrives. If the thread
    /// was in a call, `result` is what the call left. Returns whether the
    /// program goes on.
    pub fn handle(&mut self, index: usize, cause: &Cause, result: Option<u64>) -> bool {
        let number = usize::from(cause.number);
        let action = self.actions[number];
        match action.effect(cause.number) {
            Effect::Nothing => return true,
            Effect::End => {
                self.end_by(cause.number, 0, 0);
                return false;
            }
            Effect::Handle => {}
        }
        let entered = self.registers(index).and_then(|mut registers| {
            if let Some(value) = result {
                registers[at::RAX] = value;
            }
            self.enter(index, &mut registers, &action, cause)
        });
        if entered.is_err() {
            // There is no room for the handler.
            self.end_by(signal::SEGV, 0, 0);
            return false;
        }
        if action.is_once() {
            self.actions[number] = Action::default();
        }
        true
    }

    fn enter(
        &mut self,
        index: usize,
        registers: &mut Registers,
        action: &Action,
        cause: &Cause,
    ) -> Result<()> {
        let thread = self.thread(index).ok_or(Errno::SRCH)?;
        let (mask, alternate) = (thread.mask, thread.alternate);
        thread.mask = action.mask(cause.number, mask);
        let frame = signal::enter(registers, action, cause, mask, alternate).ok_or(Errno::FAULT)?;
        self.store_words(registers[at::RSP], &frame)?;
        self.set_registers(index, registers)
    }

    /// The end of a handler.
    pub fn leave(&mut self, index: usize) -> Result<u64> {
        let mut registers = self.registers(index)?;
        let frame = registers[at::RSP].checked_sub(8).ok_or(Errno::FAULT)?;
        let frame = self.load_words(frame)?;
        let mask = signal::leave(&mut registers, &frame);
        self.set_registers(index, &registers)?;
        self.thread(index).ok_or(Errno::SRCH)?.mask = mask;
        Ok(registers[at::RAX])
    }

    /// Send a signal to one thread, or to any if `target` is `None`.
    pub fn send(&mut self, target: Option<u64>, number: u64) -> Result<u64> {
        let number = u8::try_from(number).map_err(|_| Errno::INVAL)?;
        if number > signal::LAST {
            return Err(Errno::INVAL);
        }
        let threads = self.tables.threads.iter().flatten();
        let fits = |thread: &&crate::process::Thread| target.is_none_or(|t| t == thread.number);
        let bit = if number == 0 { 0 } else { signal::bit(number) };
        let mut found = threads.filter(fits);
        let first = found.next().ok_or(Errno::SRCH)?;
        let open = core::iter::once(first)
            .chain(found)
            .find(|t| t.mask & bit == 0);
        let chosen = open.unwrap_or(first).number;
        if number == 0 {
            return Ok(0);
        }
        match self.actions[usize::from(number)].effect(number) {
            Effect::Nothing => return Ok(0),
            Effect::End if open.is_some() => {
                self.end_by(number, 0, 0);
                return Ok(0);
            }
            _ => {}
        }
        let threads = &mut self.tables.threads;
        let index = threads
            .iter()
            .position(|t| t.as_ref().is_some_and(|t| t.number == chosen))
            .ok_or(Errno::SRCH)?;
        let thread = threads[index].as_mut().ok_or(Errno::SRCH)?;
        thread.pending |= bit;
        let interrupted = thread.mask & bit == 0
            && !matches!(thread.wait, Wait::Nothing | Wait::Start)
            && thread.token.is_some();
        if interrupted {
            self.finish(index, Err(Errno::INTR));
        }
        Ok(0)
    }

    pub fn set_action(&mut self, [number, new, old]: [u64; 3], bytes: u64) -> Result<u64> {
        let number = u8::try_from(number).map_err(|_| Errno::INVAL)?;
        let fixed = matches!(number, signal::KILL | signal::STOP) && new != 0;
        if number == 0 || number > signal::LAST || fixed || bytes != SET_BYTES {
            return Err(Errno::INVAL);
        }
        let before = self.actions[usize::from(number)];
        let after = match new {
            0 => before,
            _ => Action(self.load_words(new)?),
        };
        if old != 0 {
            self.store_words(old, &before.0)?;
        }
        self.actions[usize::from(number)] = after;
        Ok(0)
    }

    pub fn set_mask(&mut self, index: usize, [how, new, old]: [u64; 3], bytes: u64) -> Result<u64> {
        const BLOCK: u64 = 0;
        const UNBLOCK: u64 = 1;
        const SET: u64 = 2;
        if bytes != SET_BYTES {
            return Err(Errno::INVAL);
        }
        let before = self.thread(index).ok_or(Errno::SRCH)?.mask;
        let after = if new == 0 {
            before
        } else {
            let [set] = self.load_words(new)?;
            match how {
                BLOCK => before | set,
                UNBLOCK => before & !set,
                SET => set,
                _ => return Err(Errno::INVAL),
            }
        };
        if old != 0 {
            self.store_words(old, &[before])?;
        }
        self.thread(index).ok_or(Errno::SRCH)?.mask = after & BLOCKABLE;
        Ok(0)
    }

    pub fn set_stack(&mut self, index: usize, [new, old, _]: [u64; 3]) -> Result<u64> {
        const IN_USE: u64 = 1;
        const NONE: u64 = 2;
        const LEAST: u64 = 2048;
        let pointer = self.registers(index)?[at::RSP];
        let before = self.thread(index).ok_or(Errno::SRCH)?.alternate;
        let in_use = before.contains(pointer);
        let wanted = match new {
            0 => None,
            _ => Some(self.load_words::<3>(new)?),
        };
        if old != 0 {
            let flags = match before.bytes {
                0 => NONE,
                _ => in_use.into(),
            };
            self.store_words(old, &[before.start, flags, before.bytes])?;
        }
        let Some([start, flags, bytes]) = wanted else {
            return Ok(0);
        };
        if in_use {
            return Err(Errno::PERM);
        }
        // The upper half of this word is padding.
        let after = match flags & 0xffff_ffff {
            NONE => Stack::default(),
            0 | IN_USE if bytes < LEAST => return Err(Errno::NOMEM),
            0 | IN_USE => Stack { start, bytes },
            _ => return Err(Errno::INVAL),
        };
        self.thread(index).ok_or(Errno::SRCH)?.alternate = after;
        Ok(0)
    }
}
