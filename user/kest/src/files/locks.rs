//! Only the provider sees all clients of the same file.

use super::{Failure, File, Kind, Lock, Result, Store};
use crate::clients::{Clients, MOST};

const PER_CLIENT: usize = 256;

#[derive(Clone, Copy)]
struct Held {
    file: File,
    owner: u64,
    exclusive: bool,
}

struct Set {
    entries: [Held; PER_CLIENT],
    count: usize,
}

impl Set {
    fn release(&mut self, file: File, owner: u64) {
        let mut held = self.entries[..self.count].iter();
        if let Some(at) = held.position(|lock| lock.file == file && lock.owner == owner) {
            self.count -= 1;
            self.entries[at] = self.entries[self.count];
        }
    }

    fn conflicts(&self, file: File, exclusive: bool) -> bool {
        self.entries[..self.count]
            .iter()
            .any(|lock| lock.file == file && (exclusive || lock.exclusive))
    }
}

/// One set per client slot. A new attachment starts with an empty set.
pub struct Locks([Set; MOST]);

impl Locks {
    pub const EMPTY: Self = Self(
        [const {
            Set {
                entries: [Held {
                    file: File::ROOT,
                    owner: 0,
                    exclusive: false,
                }; PER_CLIENT],
                count: 0,
            }
        }; MOST],
    );

    pub(super) fn clear(&mut self, clients: &Clients, badge: u64) {
        if let Some(slot) = clients.known(badge) {
            self.0[slot].count = 0;
        }
    }

    pub(super) fn change(
        &mut self,
        clients: &Clients,
        badge: u64,
        [_, number, owner, mode]: [u64; 4],
        store: &mut impl Store,
    ) -> Result<[u64; 3]> {
        let slot = clients
            .known(badge)
            .filter(|&i| clients.live(i))
            .ok_or(Failure::NotAttached)?;
        let file = File(number);
        if mode == 0 {
            self.0[slot].release(file, owner);
            return Ok([1, 0, 0]);
        }
        let exclusive = match mode {
            x if x == Lock::Shared as u64 => false,
            x if x == Lock::Exclusive as u64 => true,
            _ => return Err(Failure::Invalid),
        };
        if file == File::ROOT || store.describe(file)?.kind != Kind::File {
            return Err(Failure::Invalid);
        }
        self.0[slot].release(file, owner);
        for (other, held) in self.0.iter_mut().enumerate() {
            if held.conflicts(file, exclusive) {
                // A stopped client cannot send a release. Check its buffer
                // only when one of its locks would keep someone out.
                if other == slot || clients.live(other) {
                    return Ok([0; 3]);
                }
                held.count = 0;
            }
        }
        let held = &mut self.0[slot];
        let next = held.entries.get_mut(held.count).ok_or(Failure::NoSpace)?;
        *next = Held {
            file,
            owner,
            exclusive,
        };
        held.count += 1;
        Ok([1, 0, 0])
    }
}
