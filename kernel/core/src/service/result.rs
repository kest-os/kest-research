//! A result has one writer. Consuming the writer on permanent stop is
//! the only way to obtain the length that may be granted to an inspector.

use crate::dispatch::DENIED;
use crate::paging::{
    boot_frames,
    native::{BUNDLE_LIMIT, Native},
};
use crate::program::{Outcome, Program};
use crate::reject::Reject;
use core::ops::Range;

#[derive(Clone, Copy)]
pub struct Job {
    pub producer: Native,
    pub inspector: Program,
    attempts: [Attempt; 2],
    count: usize,
}

#[derive(Clone, Copy, Default)]
pub struct Attempt {
    start: usize,
    length: usize,
    limit: usize,
    pub diagnostics: bool,
}

impl Job {
    pub fn admit(
        length: usize,
        available: u64,
        read: impl Fn(usize) -> u8,
    ) -> Result<Self, Reject> {
        if length > BUNDLE_LIMIT {
            return Err(Reject::ModuleSize);
        }
        if length < 9 {
            return Err(Reject::ProgramHeader);
        }
        if core::array::from_fn(&read) != *b"KRS1" {
            return Err(Reject::ProgramFormat);
        }
        let size = u32::from_le_bytes(core::array::from_fn(|i| read(4 + i))) as usize;
        let count = usize::from(read(8));
        let mut attempts = [Attempt::default(); 2];
        let mut offset = 9;
        if !(1..=attempts.len()).contains(&count) {
            return Err(Reject::ProgramFormat);
        }
        for attempt in &mut attempts[..count] {
            if length - offset < 4 {
                return Err(Reject::ProgramHeader);
            }
            let limit = usize::from(u16::from_le_bytes([read(offset), read(offset + 1)]));
            let diagnostics = read(offset + 2);
            let bytes = usize::from(read(offset + 3));
            offset += 4;
            if limit > 4096 || diagnostics > 1 {
                return Err(Reject::ProgramSize);
            }
            if bytes > 64 || bytes > length - offset {
                return Err(Reject::InputLength);
            }
            *attempt = Attempt {
                start: offset,
                length: bytes,
                limit,
                diagnostics: diagnostics == 1,
            };
            offset += bytes;
        }
        if size > length - offset {
            return Err(Reject::ProgramLength);
        }
        let split = length - size;
        let inspector = Program::at(offset, split, &read)?;
        if inspector.code().end != split {
            return Err(Reject::ProgramLength);
        }
        let producer = Native::at(split, length, read)?;
        // Neither launch overlaps the other. The slot outlives both.
        if available < boot_frames(length as u64) + 1 + producer.count() as u64 {
            return Err(Reject::AddressSpace);
        }
        Ok(Self {
            producer,
            inspector,
            attempts,
            count,
        })
    }

    pub fn attempts(&self) -> impl Iterator<Item = (u64, Attempt)> + '_ {
        (1..).zip(self.attempts[..self.count].iter().copied())
    }
}

impl Attempt {
    pub fn source(self) -> Range<usize> {
        self.start..self.start + self.length
    }
    pub fn writer(self, id: u64) -> Writer {
        Writer::new(id, self.limit)
    }
}

const WRITE: u64 = 12;
const FINISH: u64 = 13;
const FULL: u64 = 2;
const ORDER: u64 = 3;
const LENGTH: u64 = 4;
const INCOMPLETE: u64 = 5;

#[derive(PartialEq)]
enum State {
    Open,
    Failed,
    Sealed,
}

pub struct Writer {
    tag: u64,
    limit: usize,
    accepted: usize,
    state: State,
}

impl Writer {
    fn new(id: u64, limit: usize) -> Self {
        assert!((1..=2).contains(&id) && limit <= 4096);
        Self {
            tag: id << 32,
            limit,
            accepted: 0,
            state: State::Open,
        }
    }

    pub fn tag(&self) -> u64 {
        self.tag
    }
    pub fn accepted(&self) -> usize {
        self.accepted
    }

    /// The high half of the argument echoes the launch tag. A write
    /// carries a count and next offset, a finish carries only the total.
    pub fn request(
        &mut self,
        handle: u64,
        arg: u64,
        words: [u64; 8],
        store: impl FnOnce(usize, &[u8]),
    ) -> u64 {
        if !matches!(handle, WRITE | FINISH)
            || arg >> 32 != self.tag >> 32
            || self.state != State::Open
        {
            return DENIED;
        }
        let total = arg as u32 as usize;
        let count = total >> 16;
        let offset = total & 0xffff;
        let error = if handle == FINISH {
            if total != 0 && total == self.accepted {
                self.state = State::Sealed;
                return 0;
            }
            INCOMPLETE
        } else if !(1..=64).contains(&count) {
            LENGTH
        } else if offset != self.accepted {
            ORDER
        } else if count > self.limit - offset {
            FULL
        } else {
            let bytes = words.map(u64::to_le_bytes);
            store(offset, &bytes.as_flattened()[..count]);
            self.accepted += count;
            return 0;
        };
        self.state = State::Failed;
        error
    }

    pub fn stop(self, outcome: Option<Outcome>) -> Option<usize> {
        (self.state == State::Sealed && outcome == Some(Outcome::Exit(0))).then_some(self.accepted)
    }
}

#[cfg(test)]
mod tests;
