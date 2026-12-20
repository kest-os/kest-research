//! One provider, one outstanding read per workload. Each port outlives
//! its child. The two buffers themselves live in the provider's memory.

use super::{Client, DENIED, Phase, Port, RECEIVE, REPLY, Reply, TURN, Wait};

const RELEASE: u64 = 9;

/// Assigned by the supervisor at launch, never supplied by the caller.
#[derive(Clone, Copy)]
pub enum Workload {
    A,
    B,
}

pub struct Shared {
    slots: [(Port, Client); 2],
    generation: u64,
    ticks: u32,
    waiting: bool,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            slots: Default::default(),
            generation: 0,
            ticks: TURN,
            waiting: false,
        }
    }
}

impl Shared {
    pub fn charges(&self) -> [bool; 2] {
        self.slots.each_ref().map(|(port, _)| port.charged())
    }

    pub fn client(&self, owner: Workload) -> &Client {
        &self.slots[owner as usize].1
    }

    pub fn take(&mut self, owner: Workload) -> Option<Reply> {
        self.slots[owner as usize].1.take()
    }

    pub fn ticks(&self) -> u32 {
        self.ticks
    }

    pub(crate) fn read(
        &mut self,
        owner: Workload,
        handle: u64,
        remaining: impl FnOnce() -> u32,
    ) -> Result<Wait, u64> {
        let (port, client) = &mut self.slots[owner as usize];
        if port.charged() && client.may_read(handle) {
            // Pause at the refusal so the peer can run. No queued retry.
            return Ok(if client.pause(remaining()) {
                Wait::Busy
            } else {
                Wait::Exhausted
            });
        }
        let result = port.read_after(client, handle, self.generation, remaining);
        if result == Ok(Wait::Read) {
            self.generation = port.generation;
        }
        result
    }

    pub fn cancel(&mut self, owner: Workload) {
        let (port, client) = &mut self.slots[owner as usize];
        port.cancel(client);
    }

    pub fn stop(&mut self, owner: Workload) {
        let (port, client) = &mut self.slots[owner as usize];
        port.stop(client);
    }

    pub fn replace(&mut self, owner: Workload) -> bool {
        let (port, client) = &mut self.slots[owner as usize];
        if client.ticks != 0 || port.phase == Phase::Closed {
            return false;
        }
        *client = Client::default();
        true
    }

    fn receive(&mut self) -> Option<u64> {
        let (port, _) = self
            .slots
            .iter_mut()
            .filter(|(p, _)| p.phase == Phase::Queued)
            .min_by_key(|(p, _)| p.generation)?;
        Some(port.receive(RECEIVE))
    }

    /// Resume only when there is a request to deliver to the saved receive.
    pub fn resume(&mut self) -> Option<u64> {
        if !self.waiting {
            return None;
        }
        let id = self.receive().expect("no request for waiting provider");
        self.waiting = false;
        Some(id)
    }

    pub(crate) fn provide(
        &mut self,
        handle: u64,
        id: u64,
        words: [u64; 8],
        remaining: impl FnOnce() -> u32,
    ) -> Result<Wait, u64> {
        if self.ticks == 0 || self.waiting {
            return Err(DENIED);
        }
        if handle == RECEIVE {
            if let Some(id) = self.receive() {
                return Err(id);
            }
            self.ticks = remaining().min(self.ticks - 1);
            if self.ticks == 0 {
                return Ok(Wait::Exhausted);
            }
            self.waiting = true;
            return Ok(Wait::Receive);
        }
        let (port, client) = self
            .slots
            .iter_mut()
            .find(|(p, _)| p.generation == id)
            .ok_or(DENIED)?;
        Err(match handle {
            RELEASE if port.phase == Phase::Draining => {
                port.phase = Phase::Idle;
                0
            }
            REPLY => port.reply(client, handle, id, words),
            _ => DENIED,
        })
    }

    /// Called only after verified provider stop.
    pub fn retire(&mut self) {
        self.ticks = 0;
        self.waiting = false;
        for (port, client) in &mut self.slots {
            port.retire(client);
        }
    }
}

#[cfg(test)]
mod tests;
