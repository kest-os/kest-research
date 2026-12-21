//! Each workload keeps its own admission count and outstanding use across
//! launches. Only the supervisor selects the workload. Generations are
//! unique across both slots and all launches for this immutable object.
use super::{BUSY, CANCELLED, DENIED, LOST, RECEIVE, REPLY, TURN, Wait, shared::Workload};
use crate::dispatch::Data;

const RELEASE: u64 = 9;
const FETCH: u64 = 10;
pub(crate) const ADMISSIONS: u64 = 1024;
const LIMIT: u64 = DENIED - 5;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct Request {
    pub id: u64,
    pub offset: u64,
    pub count: u8,
}

enum Phase {
    Idle,
    Queued,
    Delivered,
    Reading,
    Ready([u64; 8]),
    Fetched([u64; 8]),
    Abandoned,
}

struct Slot {
    ticks: u32,
    replaced: bool,
    spent: u64,
    request: Request,
    phase: Phase,
    result: Option<Result<Data, u64>>,
}

impl Slot {
    fn new() -> Self {
        Self {
            ticks: TURN,
            replaced: false,
            spent: 0,
            request: Request {
                id: 0,
                offset: 0,
                count: 0,
            },
            phase: Phase::Idle,
            result: None,
        }
    }

    fn held(&self) -> bool {
        !matches!(self.phase, Phase::Idle)
    }

    fn revoke(&mut self, status: u64) -> bool {
        let interrupted = matches!(self.phase, Phase::Reading | Phase::Ready(_));
        match self.phase {
            Phase::Idle | Phase::Abandoned => return false,
            Phase::Queued => self.phase = Phase::Idle,
            _ => self.phase = Phase::Abandoned,
        }
        self.result = Some(Err(status));
        interrupted
    }
}

pub struct Port {
    length: u64,
    slots: [Slot; 2],
    generation: u64,
    provider: u32,
    replaced: bool,
    closed: bool,
    cancelled_fetch: bool,
    // Only a verified end of access can remove this independent charge.
    transfer: Option<Request>,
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
            slots: [Slot::new(), Slot::new()],
            generation: 0,
            provider: TURN,
            replaced: false,
            closed: false,
            cancelled_fetch: false,
            transfer: None,
        }
    }

    pub fn waiting(&self, owner: Workload) -> bool {
        !matches!(
            self.slots[owner as usize].phase,
            Phase::Idle | Phase::Abandoned
        )
    }

    pub fn fetching(&self) -> Option<Workload> {
        [Workload::A, Workload::B]
            .into_iter()
            .find(|&owner| matches!(self.slots[owner as usize].phase, Phase::Reading))
    }

    pub fn reader_ticks(&self, owner: Workload) -> u32 {
        self.slots[owner as usize].ticks
    }

    pub fn provider_ticks(&self) -> u32 {
        self.provider
    }

    pub fn charges(&self) -> [bool; 2] {
        self.slots.each_ref().map(|s| self.charged(s))
    }

    fn charged(&self, slot: &Slot) -> bool {
        slot.held() || self.transfer == Some(slot.request)
    }

    pub(crate) fn eof(&self, offset: u64) -> bool {
        offset >= self.length
    }

    pub(crate) fn read(
        &mut self,
        owner: Workload,
        offset: u64,
        remaining: impl FnOnce() -> u32,
    ) -> Result<Wait, u64> {
        let slot = &self.slots[owner as usize];
        if self.eof(offset) || slot.ticks == 0 {
            return Err(DENIED);
        }
        if self.closed {
            return Err(LOST);
        }
        if self.charged(slot) || slot.result.is_some() {
            return Err(BUSY);
        }
        if slot.spent >= ADMISSIONS {
            return Err(LIMIT);
        }
        let slot = &mut self.slots[owner as usize];
        if !pause(&mut slot.ticks, remaining()) {
            return Ok(Wait::Exhausted);
        }
        // Two finite admission budgets bound the common generation.
        slot.spent += 1;
        self.generation += 1;
        slot.request = Request {
            id: self.generation,
            offset,
            count: (self.length - offset).min(64) as u8,
        };
        slot.phase = Phase::Queued;
        Ok(Wait::Read)
    }

    pub(crate) fn provide(
        &mut self,
        handle: u64,
        id: u64,
        words: [u64; 8],
        remaining: impl FnOnce() -> u32,
    ) -> Result<Wait, u64> {
        if self.closed || self.provider == 0 {
            return Err(DENIED);
        }
        if handle == RECEIVE {
            if self
                .slots
                .iter()
                .any(|s| !matches!(s.phase, Phase::Idle | Phase::Queued | Phase::Abandoned))
            {
                return Err(DENIED);
            }
            let slot = self
                .slots
                .iter_mut()
                .filter(|s| matches!(s.phase, Phase::Queued))
                .min_by_key(|s| s.request.id)
                .ok_or(DENIED)?;
            slot.phase = Phase::Delivered;
            return Err(slot.request.id);
        }
        let slot = self
            .slots
            .iter_mut()
            .find(|s| s.request.id == id)
            .ok_or(DENIED)?;
        match (&slot.phase, handle) {
            (Phase::Delivered, FETCH) if self.transfer.is_none() => {
                if !pause(&mut self.provider, remaining()) {
                    return Ok(Wait::Exhausted);
                }
                slot.phase = Phase::Reading;
                Ok(Wait::Device)
            }
            (Phase::Fetched(expected), REPLY) if *expected == words => {
                if !pause(&mut self.provider, remaining()) {
                    return Ok(Wait::Exhausted);
                }
                slot.phase = Phase::Idle;
                slot.result = Some(Ok((slot.request.count.into(), words)));
                Ok(Wait::Receive)
            }
            (Phase::Abandoned, RELEASE) => {
                slot.phase = Phase::Idle;
                Err(0)
            }
            _ => Err(DENIED),
        }
    }

    pub fn request(&self) -> Option<Request> {
        self.fetching()
            .map(|owner| self.slots[owner as usize].request)
    }

    pub fn submit(&mut self, id: u64) -> bool {
        let Some(request) = self.request() else {
            return false;
        };
        if self.transfer.is_some() || request.id != id {
            return false;
        }
        self.transfer = Some(request);
        true
    }

    /// Called after a complete serial frame or verified device retirement.
    /// Even a discarded transfer must match the exact outstanding use.
    pub fn complete(&mut self, id: u64, count: u8, bytes: [u8; 64]) -> bool {
        let Some(request) = self.transfer else {
            return false;
        };
        if request.id != id
            || request.count != count
            || bytes[count as usize..].iter().any(|&b| b != 0)
        {
            return false;
        }
        self.transfer = None;
        if let Some(slot) = self
            .slots
            .iter_mut()
            .find(|s| s.request == request && matches!(s.phase, Phase::Reading))
        {
            let words: &[[u8; 8]; 8] = bytes.as_chunks().0.try_into().unwrap();
            slot.phase = Phase::Ready(words.map(u64::from_le_bytes));
        }
        true
    }

    pub fn fetch(&mut self) -> Option<Data> {
        let slot = self
            .slots
            .iter_mut()
            .find(|s| matches!(s.phase, Phase::Ready(_)))?;
        let Phase::Ready(words) = slot.phase else {
            unreachable!()
        };
        slot.phase = Phase::Fetched(words);
        Some((slot.request.count.into(), words))
    }

    pub fn fetch_status(&mut self) -> Option<u64> {
        core::mem::take(&mut self.cancelled_fetch).then_some(CANCELLED)
    }

    pub fn take(&mut self, owner: Workload) -> Option<Result<Data, u64>> {
        self.slots[owner as usize].result.take()
    }

    pub fn cancel(&mut self, owner: Workload) {
        self.cancelled_fetch |= self.slots[owner as usize].revoke(CANCELLED);
    }

    pub fn stop(&mut self, owner: Workload) {
        self.cancel(owner);
        let slot = &mut self.slots[owner as usize];
        slot.ticks = 0;
        slot.result = None;
    }

    pub fn replace(&mut self, owner: Workload) -> bool {
        let slot = &mut self.slots[owner as usize];
        if slot.ticks != 0 || slot.replaced {
            return false;
        }
        slot.replaced = true;
        slot.ticks = TURN;
        true
    }

    /// Only after the supervisor has stopped and released the provider.
    pub fn close(&mut self) {
        self.closed = true;
        self.cancelled_fetch = false;
        for slot in &mut self.slots {
            slot.revoke(LOST);
            slot.phase = Phase::Idle;
        }
    }

    pub fn replace_provider(&mut self) -> bool {
        if !self.closed || self.replaced || self.transfer.is_some() {
            return false;
        }
        self.provider = TURN;
        self.closed = false;
        self.replaced = true;
        true
    }
}

#[cfg(test)]
mod tests;
