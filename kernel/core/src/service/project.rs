//! A single immutable range bound to one reader and one provider for their
//! entire lifetime. The supervisor never rebinds a closed port.
use super::{BUSY, DENIED, LOST, RECEIVE, REPLY, TURN, Wait};
use crate::dispatch::Data;

const FETCH: u64 = 10;
const ADMISSIONS: u64 = 1024;
const LIMIT: u64 = DENIED - 5;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct Request {
    pub id: u64,
    pub offset: u64,
    pub count: u8,
}

enum State {
    Idle,
    Queued,
    Delivered,
    Reading,
    Ready([u64; 8]),
    Fetched([u64; 8]),
    Committed([u64; 8]),
    Lost,
}

pub struct Port {
    length: u64,
    reader: u32,
    provider: u32,
    request: Request,
    state: State,
    closed: bool,
}

fn pause(ticks: &mut u32, remaining: u32) -> bool {
    *ticks = remaining.min(ticks.saturating_sub(1));
    *ticks != 0
}

impl Port {
    pub fn new(bytes: usize) -> Self {
        assert!(bytes <= crate::program::Project::LIMIT);
        Self {
            length: bytes as u64,
            reader: TURN,
            provider: TURN,
            request: Request {
                id: 0,
                offset: 0,
                count: 0,
            },
            state: State::Idle,
            closed: false,
        }
    }

    pub fn reader_ticks(&self) -> u32 {
        self.reader
    }

    pub fn provider_ticks(&self) -> u32 {
        self.provider
    }

    pub(crate) fn eof(&self, offset: u64) -> bool {
        offset >= self.length
    }

    pub(crate) fn read(
        &mut self,
        offset: u64,
        remaining: impl FnOnce() -> u32,
    ) -> Result<Wait, u64> {
        if self.eof(offset) {
            return Err(DENIED);
        }
        if self.closed {
            return Err(LOST);
        }
        if !matches!(self.state, State::Idle) {
            return Err(BUSY);
        }
        if self.request.id >= ADMISSIONS {
            return Err(LIMIT);
        }
        if !pause(&mut self.reader, remaining()) {
            return Ok(Wait::Exhausted);
        }
        self.request = Request {
            id: self.request.id + 1,
            offset,
            count: (self.length - offset).min(64) as u8,
        };
        self.state = State::Queued;
        Ok(Wait::Read)
    }

    pub(crate) fn provide(
        &mut self,
        handle: u64,
        id: u64,
        words: [u64; 8],
        remaining: impl FnOnce() -> u32,
    ) -> Result<Wait, u64> {
        match (&self.state, handle) {
            (State::Queued, RECEIVE) => {
                self.state = State::Delivered;
                Err(self.request.id)
            }
            (State::Delivered, FETCH) if id == self.request.id => {
                if !pause(&mut self.provider, remaining()) {
                    return Ok(Wait::Exhausted);
                }
                self.state = State::Reading;
                Ok(Wait::Device)
            }
            // Reply is always eight words. The provider cannot shorten a
            // result, change its count, substitute data or alter padding.
            (State::Fetched(expected), REPLY) if id == self.request.id && *expected == words => {
                if !pause(&mut self.provider, remaining()) {
                    return Ok(Wait::Exhausted);
                }
                self.state = State::Committed(words);
                Ok(Wait::Receive)
            }
            _ => Err(DENIED),
        }
    }

    pub fn request(&self) -> Option<Request> {
        matches!(self.state, State::Reading).then_some(self.request)
    }

    pub fn complete(&mut self, id: u64, count: u8, bytes: [u8; 64]) -> bool {
        if !matches!(self.state, State::Reading)
            || self.request.id != id
            || self.request.count != count
            || bytes[count as usize..].iter().any(|&byte| byte != 0)
        {
            return false;
        }
        let words: &[[u8; 8]; 8] = bytes.as_chunks().0.try_into().unwrap();
        self.state = State::Ready(words.map(u64::from_le_bytes));
        true
    }

    pub fn fetch(&mut self) -> Option<Data> {
        let State::Ready(words) = self.state else {
            return None;
        };
        self.state = State::Fetched(words);
        Some((self.request.count.into(), words))
    }

    /// The supervisor has stopped the provider and ended transport access.
    pub fn close(&mut self) {
        self.closed = true;
        if !matches!(self.state, State::Idle | State::Committed(_)) {
            self.state = State::Lost;
        }
    }

    pub fn take(&mut self) -> Option<Result<Data, u64>> {
        let result = match self.state {
            State::Committed(words) => Ok((self.request.count.into(), words)),
            State::Lost => Err(LOST),
            _ => return None,
        };
        self.state = State::Idle;
        Some(result)
    }
}

#[cfg(test)]
mod tests;
