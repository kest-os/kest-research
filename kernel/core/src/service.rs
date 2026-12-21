//! One copied read at a time. The port keeps the request generation
//! across service launches. A generation alone grants no access.

pub mod block;
pub mod project;
pub mod result;
pub mod shared;

use crate::dispatch::{DENIED, TURN, Wait};

pub const BUSY: u64 = DENIED - 1;
pub const LOST: u64 = DENIED - 2;
pub const CANCELLED: u64 = DENIED - 3;
const READ: u64 = 4;
const RECEIVE: u64 = 5;
const REPLY: u64 = 6;
const PREFIX: u64 = 7;
const SUFFIX: u64 = 8;
const PREFIX_WORDS: usize = 3;

#[derive(Debug, PartialEq, Eq)]
pub enum Reply {
    Data([u64; 8]),
    Cancelled,
    Lost,
}

/// Trusted launch code holds this grant with one client across dispatches.
/// A nonzero generation permanently spends its single admission.
pub struct Client {
    generation: u64,
    ticks: u32,
    result: Option<Reply>,
}

impl Default for Client {
    fn default() -> Self {
        Self {
            generation: 0,
            ticks: TURN,
            result: None,
        }
    }
}

impl Client {
    fn may_read(&self, handle: u64) -> bool {
        handle == READ && !self.admitted() && self.ticks > 0
    }

    fn pause(&mut self, remaining: u32) -> bool {
        self.ticks = remaining.min(self.ticks - 1);
        self.ticks != 0
    }

    pub fn ticks(&self) -> u32 {
        self.ticks
    }

    pub fn admitted(&self) -> bool {
        self.generation != 0
    }

    pub fn take(&mut self) -> Option<Reply> {
        self.result.take()
    }
}

#[derive(Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Queued,
    Delivered,
    Partial([u64; PREFIX_WORDS]),
    Draining,
    Closed,
}

#[derive(Default)]
pub struct Port {
    generation: u64,
    phase: Phase,
}

impl Port {
    /// Supply a fresh service only after retiring the old launch.
    /// Its first request must not reuse an old generation.
    pub fn restart(&mut self) -> bool {
        if self.phase != Phase::Closed {
            return false;
        }
        self.phase = Phase::Idle;
        true
    }

    pub fn charged(&self) -> bool {
        !matches!(self.phase, Phase::Idle | Phase::Closed)
    }

    pub fn read(
        &mut self,
        client: &mut Client,
        handle: u64,
        remaining: impl FnOnce() -> u32,
    ) -> Result<Wait, u64> {
        self.read_after(client, handle, self.generation, remaining)
    }

    fn read_after(
        &mut self,
        client: &mut Client,
        handle: u64,
        last: u64,
        remaining: impl FnOnce() -> u32,
    ) -> Result<Wait, u64> {
        if !client.may_read(handle) {
            return Err(DENIED);
        }
        if self.phase == Phase::Closed {
            return Err(LOST);
        }
        if self.charged() || last >= DENIED - 1 {
            return Err(BUSY);
        }
        if !client.pause(remaining()) {
            return Ok(Wait::Exhausted);
        }
        self.generation = last + 1;
        client.generation = self.generation;
        self.phase = Phase::Queued;
        Ok(Wait::Read)
    }

    pub(crate) fn provide(
        &mut self,
        client: &mut Client,
        handle: u64,
        generation: u64,
        words: [u64; 8],
    ) -> u64 {
        if handle == RECEIVE {
            self.receive(handle)
        } else {
            self.reply(client, handle, generation, words)
        }
    }

    /// Only the designated service may receive this fixed read request.
    fn receive(&mut self, handle: u64) -> u64 {
        if handle != RECEIVE || self.phase != Phase::Queued {
            return DENIED;
        }
        self.phase = Phase::Delivered;
        self.generation
    }

    fn reply(&mut self, client: &mut Client, handle: u64, generation: u64, words: [u64; 8]) -> u64 {
        if generation != self.generation || client.generation != self.generation {
            return DENIED;
        }
        // Only a complete result crosses into the waiting client.
        let data = match (&self.phase, handle) {
            (Phase::Delivered, REPLY) => words,
            (Phase::Delivered, PREFIX) => {
                self.phase = Phase::Partial(*words.first_chunk().unwrap());
                return 0;
            }
            (Phase::Partial(prefix), SUFFIX) => {
                let mut data = [0; 8];
                let (head, tail) = data.split_at_mut(PREFIX_WORDS);
                head.copy_from_slice(prefix);
                tail.copy_from_slice(&words[..tail.len()]);
                data
            }
            _ => return DENIED,
        };
        client.result = Some(Reply::Data(data));
        self.phase = Phase::Idle;
        0
    }

    pub fn cancel(&mut self, client: &mut Client) {
        if client.generation != self.generation {
            return;
        }
        self.phase = match self.phase {
            Phase::Queued => Phase::Idle,
            Phase::Delivered | Phase::Partial(_) => Phase::Draining,
            _ => return,
        };
        client.result = Some(Reply::Cancelled);
    }

    pub fn stop(&mut self, client: &mut Client) {
        self.cancel(client);
        client.result = None;
        client.ticks = 0;
    }

    /// Call after the service has verifiably stopped. A committed
    /// result stays in the client even when the service then faults.
    pub fn retire(&mut self, client: &mut Client) {
        if matches!(
            self.phase,
            Phase::Queued | Phase::Delivered | Phase::Partial(_)
        ) {
            assert_eq!(client.generation, self.generation);
            client.result = Some(Reply::Lost);
        }
        self.phase = Phase::Closed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_checks_the_grant_capacity_and_remaining_time_in_order() {
        let mut port = Port::default();
        let mut a = Client::default();
        let mut b = Client::default();
        for handle in [0, 5, 6, 0x1_0000_0004] {
            assert_eq!(port.read(&mut a, handle, || panic!()), Err(DENIED));
        }
        assert_eq!(port.read(&mut a, 4, || TURN), Ok(Wait::Read));
        assert_eq!(a.ticks(), TURN - 1);
        assert_eq!(port.read(&mut a, 4, || panic!()), Err(DENIED));
        assert_eq!(port.read(&mut b, 4, || panic!()), Err(BUSY));
        assert_eq!(b.ticks(), TURN);
        port.cancel(&mut a);
        assert_eq!(a.take(), Some(Reply::Cancelled));
        assert_eq!(port.read(&mut b, 4, || 0), Ok(Wait::Exhausted));
        assert!(!port.charged());
        assert_eq!(port.receive(5), DENIED);
    }

    #[test]
    fn a_generation_binds_one_reply_to_one_client_even_after_slot_reuse() {
        let mut port = Port::default();
        let mut a = Client::default();
        let mut b = Client::default();
        assert_eq!(port.read(&mut a, 4, || 50), Ok(Wait::Read));
        assert_eq!(port.reply(&mut a, 6, 1, [1; 8]), DENIED);
        assert_eq!(port.receive(0x1_0000_0005), DENIED);
        let first = port.receive(5);
        assert_eq!(first, 1);
        assert_eq!(port.receive(5), DENIED);
        assert_eq!(port.reply(&mut b, 6, first, [1; 8]), DENIED);
        assert_eq!(port.reply(&mut a, 0x1_0000_0006, first, [1; 8]), DENIED);
        assert_eq!(port.reply(&mut a, 6, first, [1; 8]), 0);
        assert_eq!(port.read(&mut b, 4, || 31), Ok(Wait::Read));
        let second = port.receive(5);
        assert_eq!(second, 2);
        port.cancel(&mut a);
        assert_eq!(port.reply(&mut b, 6, first, [3; 8]), DENIED);
        assert!(port.charged());
        assert_eq!(port.reply(&mut b, 6, second, [2; 8]), 0);
        assert_eq!(port.reply(&mut b, 6, second, [3; 8]), DENIED);
        assert_eq!(a.take(), Some(Reply::Data([1; 8])));
        assert_eq!(b.take(), Some(Reply::Data([2; 8])));
        assert_eq!(b.take(), None);
        assert_eq!(b.ticks(), 31);
        assert_eq!(port.read(&mut b, 4, || panic!()), Err(DENIED));
    }

    #[test]
    fn the_first_valid_event_decides_the_wait_but_only_retirement_ends_cancelled_work() {
        // Independent model: the first event in the order wins. A stop
        // additionally discards any earlier result. Replay every event.
        for order in 0..256 {
            let events = [order & 3, (order >> 2) & 3, (order >> 4) & 3, order >> 6];
            if !(0..4).all(|n| events.contains(&n)) {
                continue;
            }
            let mut port = Port::default();
            let mut client = Client::default();
            assert_eq!(port.read(&mut client, 4, || 200), Ok(Wait::Read));
            let id = port.receive(5);
            let mut result = match events[0] {
                0 => Some(Reply::Data([9; 8])),
                1 => Some(Reply::Cancelled),
                2 => Some(Reply::Lost),
                _ => None,
            };
            let mut retired = false;
            for (i, event) in events.into_iter().chain(events).enumerate() {
                match event {
                    0 => assert_eq!(
                        port.reply(&mut client, 6, id, [9; 8]),
                        if i == 0 { 0 } else { DENIED }
                    ),
                    1 => port.cancel(&mut client),
                    2 => {
                        port.retire(&mut client);
                        retired = true;
                    }
                    _ => {
                        port.stop(&mut client);
                        result = None;
                    }
                }
                assert_eq!(port.charged(), events[0] != 0 && !retired);
                assert_eq!(client.result, result);
            }
            assert_eq!(client.take(), None);
            assert_eq!(port.read(&mut Client::default(), 4, || panic!()), Err(LOST));
        }
    }

    #[test]
    fn only_the_matching_suffix_can_complete_a_partial_read() {
        let mut port = Port::default();
        let mut client = Client::default();
        assert_eq!(port.read(&mut client, 4, || 80), Ok(Wait::Read));
        assert_eq!(port.provide(&mut client, 7, 1, [9; 8]), DENIED);
        let id = port.receive(5);
        assert_eq!(port.provide(&mut client, 8, id, [9; 8]), DENIED);
        assert_eq!(
            port.provide(&mut client, 7, id, [1, 2, 3, 9, 9, 9, 9, 9]),
            0
        );
        for (handle, tag) in [(7, id), (6, id), (8, id + 1), (0x1_0000_0008, id), (5, id)] {
            assert_eq!(port.provide(&mut client, handle, tag, [9; 8]), DENIED);
            assert!(port.charged());
            assert_eq!(client.take(), None);
        }
        assert_eq!(
            port.provide(&mut client, 8, id, [4, 5, 6, 7, 8, 9, 9, 9]),
            0
        );
        assert_eq!(port.provide(&mut client, 8, id, [9; 8]), DENIED);
        assert!(!port.charged());
        port.retire(&mut client);
        assert_eq!(client.take(), Some(Reply::Data([1, 2, 3, 4, 5, 6, 7, 8])));
        assert_eq!(client.take(), None);
        assert_eq!(client.ticks(), 80);
    }

    #[test]
    fn a_replacement_cannot_finish_or_inherit_a_lost_read() {
        for action in 0..3 {
            let mut port = Port::default();
            let mut first = Client::default();
            assert_eq!(port.read(&mut first, 4, || 99), Ok(Wait::Read));
            let old = port.receive(5);
            assert_eq!(port.provide(&mut first, 7, old, [1; 8]), 0);
            let expected = match action {
                0 => Some(Reply::Lost),
                1 => {
                    port.cancel(&mut first);
                    Some(Reply::Cancelled)
                }
                _ => {
                    port.stop(&mut first);
                    None
                }
            };
            if action != 0 {
                assert_eq!(port.provide(&mut first, 8, old, [1; 8]), DENIED);
            }
            assert!(port.charged());
            assert!(!port.restart());
            port.retire(&mut first);
            assert!(port.restart());
            assert!(!port.restart());
            let mut next = Client::default();
            assert_eq!(port.read(&mut next, 4, || 88), Ok(Wait::Read));
            let live = port.receive(5);
            assert_ne!(old, live);
            assert_eq!(port.provide(&mut next, 8, live, [2; 8]), DENIED);
            assert_eq!(port.provide(&mut next, 7, old, [1; 8]), DENIED);
            assert_eq!(port.provide(&mut first, 7, live, [1; 8]), DENIED);
            assert_eq!(port.provide(&mut next, 7, live, [2; 8]), 0);
            assert_eq!(port.provide(&mut next, 8, old, [1; 8]), DENIED);
            assert_eq!(port.provide(&mut next, 8, live, [2; 8]), 0);
            assert_eq!(first.take(), expected);
            assert_eq!(first.take(), None);
            assert_eq!(next.take(), Some(Reply::Data([2; 8])));
        }
    }

    #[test]
    fn exhausted_identifiers_never_wrap_or_alias_denial() {
        let mut port = Port {
            generation: u64::MAX - 1,
            ..Port::default()
        };
        assert_eq!(port.read(&mut Client::default(), 4, || panic!()), Err(BUSY));
        assert!(!port.charged());
    }
}
