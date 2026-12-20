//! A provider can issue one fixed device read for the request it received.
use super::{Client, DENIED, Phase, Port, RECEIVE, REPLY, TURN, Wait};

const SECTOR: u64 = 10;

enum State {
    Fresh,
    Reading(u64),
    Ready(u64, [u64; 8]),
    Returned(u64),
    Stopped,
}

pub struct Block {
    ticks: u32,
    state: State,
}

impl Default for Block {
    fn default() -> Self {
        Self {
            ticks: TURN,
            state: State::Fresh,
        }
    }
}

impl Block {
    pub fn ticks(&self) -> u32 {
        self.ticks
    }

    pub(crate) fn request(
        &mut self,
        port: &mut Port,
        client: &mut Client,
        handle: u64,
        id: u64,
        words: [u64; 8],
        remaining: impl FnOnce() -> u32,
    ) -> Result<Wait, u64> {
        match (&self.state, handle) {
            (State::Fresh, RECEIVE) => Err(port.receive(handle)),
            (State::Fresh, SECTOR)
                if port.phase == Phase::Delivered
                    && id == port.generation
                    && id == client.generation =>
            {
                self.ticks = remaining().min(self.ticks - 1);
                if self.ticks == 0 {
                    self.stop();
                    return Ok(Wait::Exhausted);
                }
                self.state = State::Reading(id);
                Ok(Wait::Device)
            }
            (State::Returned(tag), REPLY) if *tag == id => {
                Err(port.reply(client, handle, id, words))
            }
            _ => Err(DENIED),
        }
    }

    /// Publish a copy only after checking the completion and retiring DMA.
    pub fn complete(&mut self, port: &Port, words: [u64; 8]) -> bool {
        let State::Reading(tag) = self.state else {
            return false;
        };
        if port.phase != Phase::Delivered || port.generation != tag {
            return false;
        }
        self.state = State::Ready(tag, words);
        true
    }

    pub fn take(&mut self) -> Option<[u64; 8]> {
        let State::Ready(tag, words) = self.state else {
            return None;
        };
        self.state = State::Returned(tag);
        Some(words)
    }

    pub fn stop(&mut self) {
        self.state = State::Stopped;
        self.ticks = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::Role;
    use crate::service::Reply;

    #[test]
    fn only_the_provider_of_a_delivered_read_can_request_one_sector() {
        let mut port = Port::default();
        let mut client = Client::default();
        let mut grant = Block::default();
        let now = || panic!("immediate reply changed the timer");
        assert_eq!(port.read(&mut client, 4, || 50), Ok(Wait::Read));
        assert_eq!(
            Role::Provider(&mut port, &mut client).request(10, 1, [0; 8], now),
            Err(DENIED)
        );
        let mut role = Role::Block(&mut port, &mut client, &mut grant);
        assert_eq!(role.request(10, 1, [0; 8], now), Err(DENIED));
        assert_eq!(role.request(5, 0, [0; 8], now), Err(1));
        for (handle, id) in [(6, 1), (7, 1), (8, 1), (10, 2), (0x1_0000_000a, 1)] {
            assert_eq!(role.request(handle, id, [0; 8], now), Err(DENIED));
        }
        assert_eq!(role.request(10, 1, [0; 8], || 31), Ok(Wait::Device));
        assert_eq!(role.request(10, 1, [0; 8], now), Err(DENIED));
        assert_eq!(role.request(6, 1, [9; 8], now), Err(DENIED));
        assert_eq!(grant.ticks(), 31);
        assert!(grant.complete(&port, [9; 8]));
        assert!(!grant.complete(&port, [5; 8]));
        assert_eq!(grant.take(), Some([9; 8]));
        assert_eq!(grant.take(), None);
        let mut role = Role::Block(&mut port, &mut client, &mut grant);
        assert_eq!(role.request(10, 1, [0; 8], now), Err(DENIED));
        assert_eq!(role.request(6, 1, [9; 8], now), Err(0));
        assert_eq!(role.request(6, 1, [9; 8], now), Err(DENIED));
        assert_eq!(client.take(), Some(Reply::Data([9; 8])));
        assert!(!port.charged());
    }

    #[test]
    fn cancellation_loss_or_expiry_cannot_complete_a_block_read() {
        for event in 0..4 {
            let mut port = Port::default();
            let mut client = Client::default();
            let mut grant = Block::default();
            assert_eq!(port.read(&mut client, 4, || 32), Ok(Wait::Read));
            let mut role = Role::Block(&mut port, &mut client, &mut grant);
            assert_eq!(role.request(5, 0, [0; 8], || panic!()), Err(1));
            let result = role.request(10, 1, [0; 8], || if event == 0 { 0 } else { TURN });
            assert_eq!(
                result,
                Ok(if event == 0 {
                    Wait::Exhausted
                } else {
                    Wait::Device
                })
            );
            match event {
                1 => port.cancel(&mut client),
                2 => port.retire(&mut client),
                3 => grant.stop(),
                _ => {}
            }
            assert!(!grant.complete(&port, [9; 8]));
            assert_eq!(grant.take(), None);
            assert_eq!(port.charged(), event != 2);
            port.retire(&mut client);
            assert_eq!(
                client.take(),
                Some(if event == 1 {
                    Reply::Cancelled
                } else {
                    Reply::Lost
                })
            );
        }
    }
}
