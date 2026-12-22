//! Delivering signals.
//!
//! A signal reaches a thread that is stopped here, for a call or a fault.
//! One that only computes learns about it with its next call.

use crate::clock;
use crate::process::{FIRST_THREAD, Process, Wait};
use kest::{FOREVER, now, registers as at};
use kest_linux::signal::{self, Action, BLOCKABLE, Cause, Effect, Registers, Stack};
use kest_linux::{Errno, Result};

const SET_BYTES: u64 = 8;

impl Process<'_> {
    /// The next signal that a thread has to deal with, and why it has it.
    pub fn pending(&mut self, index: usize) -> Option<(u8, i32)> {
        let thread = self.tables.threads.get_mut(index)?.as_mut()?;
        for (set, reason) in [
            (&mut thread.pending, signal::FROM_THREAD),
            (&mut self.pending, signal::FROM_PROGRAM),
        ] {
            let open = *set & !thread.mask;
            if open != 0 {
                *set &= !(1 << open.trailing_zeros());
                return Some((open.trailing_zeros() as u8 + 1, reason));
            }
        }
        None
    }

    /// Handle every signal that waits for a stopped thread. If it is in a
    /// call, `result` is what the call leaves. Returns the value that the
    /// thread goes on with, or nothing if the program has ended.
    ///
    /// If the call may be made `again`, that happens unless a handler runs
    /// that does not want it.
    pub fn deliver(&mut self, index: usize, result: Option<u64>, mut again: bool) -> Option<u64> {
        let mut value = result;
        while let Some((number, code)) = self.pending(index) {
            let action = self.actions[usize::from(number)];
            if action.effect(number) == Effect::Nothing {
                continue;
            }
            if again && action.restarts() {
                value = self.step_back(index).or(value);
            }
            again = false;
            let cause = Cause {
                number,
                code,
                detail: FIRST_THREAD,
                vector: 0,
                error: 0,
            };
            if !self.handle(index, &cause, value) {
                return None;
            }
            // The handler starts with zero, and gets the value back later.
            value = value.map(|_| 0);
        }
        if again {
            value = self.step_back(index).or(value);
        }
        Some(value.unwrap_or(0))
    }

    /// Put a thread back in front of its call. Returns the call's number,
    /// which belongs in RAX again.
    fn step_back(&mut self, index: usize) -> Option<u64> {
        const CALL_BYTES: u64 = 2;
        let mut registers = self.registers(index).ok()?;
        registers[at::RIP] = registers[at::RIP].checked_sub(CALL_BYTES)?;
        self.set_registers(index, &registers).ok()?;
        Some(registers[at::RAX])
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

    /// Send a signal to one thread, or to the whole program if `target` is
    /// `None`. Then the first thread that does not block it takes it.
    pub fn send(&mut self, sender: usize, target: Option<u64>, number: u64) -> Result<u64> {
        let number = u8::try_from(number).map_err(|_| Errno::INVAL)?;
        if number > signal::LAST {
            return Err(Errno::INVAL);
        }
        let threads = self.tables.threads.iter_mut().enumerate();
        let mut found = threads
            .filter_map(|(index, thread)| Some((index, thread.as_mut()?)))
            .filter(|(_, thread)| target.is_none_or(|number| number == thread.number))
            .peekable();
        if found.peek().is_none() {
            return Err(Errno::SRCH);
        }
        if number == 0 {
            return Ok(0);
        }
        let effect = self.actions[usize::from(number)].effect(number);
        if effect == Effect::Nothing {
            return Ok(0);
        }
        let bit = signal::bit(number);
        if target.is_none() {
            self.pending |= bit;
        }
        let (mut open, mut waits) = (None, None);
        for (index, thread) in found {
            if target.is_some() {
                thread.pending |= bit;
            }
            if thread.mask & bit == 0 {
                // The sender takes it when this call ends.
                if open.is_none() || index == sender {
                    open = Some(index);
                }
                if thread.is_waiting() {
                    waits = waits.or(Some(index));
                }
            }
        }
        if open.is_some() && effect == Effect::End {
            self.end_by(number, 0, 0);
        } else if open != Some(sender)
            && let Some(index) = waits
        {
            self.interrupt(index);
        }
        Ok(0)
    }

    /// A thread that starts to wait may have a signal already. It could not
    /// be told while it ran.
    pub fn interrupt_if_signalled(&mut self, index: usize) {
        let shared = self.pending;
        if self.thread(index).is_some_and(|thread| {
            thread.is_waiting() && (thread.pending | shared) & !thread.mask != 0
        }) {
            self.interrupt(index);
        }
    }

    /// End the wait of a thread early.
    fn interrupt(&mut self, index: usize) {
        let mut result = Err(Errno::INTR);
        // Making a call again would start a limited wait from its beginning.
        let again = self.thread(index).is_some_and(|thread| match thread.wait {
            Wait::Input { .. } | Wait::Lock { .. } => true,
            Wait::Futex { .. } => thread.deadline == FOREVER,
            _ => false,
        });
        if let Some(thread) = self.thread(index)
            && let Wait::Time { left } = thread.wait
            && left != 0
        {
            let rest = thread.deadline.saturating_sub(now());
            if let Err(error) = self.store_words(left, &clock::split(rest)) {
                result = Err(error);
            }
        }
        self.leave_call(index, result, again);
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
        if after.effect(number) == Effect::Nothing {
            let others = !signal::bit(number);
            self.pending &= others;
            for thread in self.tables.threads.iter_mut().flatten() {
                thread.pending &= others;
            }
        }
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
