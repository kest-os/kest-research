//! Grants supplied by trusted launch code for a single dispatch.

use crate::prompt::{Child, Session};
use crate::service::block::Block;
use crate::service::shared::{Shared, Workload};
use crate::service::{Client, Port};

/// One full interval of the reference machine timer.
pub const TURN: u32 = 65_536;
pub const DENIED: u64 = u64::MAX;

#[derive(Debug, PartialEq, Eq)]
pub enum Wait {
    Paused,
    Input,
    Read,
    Busy,
    Receive,
    Device,
    Launch(Child),
    Exhausted,
    Cancelled,
}

/// The image binds opaque keys to immutable values before the launch.
/// An explicitly withheld value distinguishes denial from absence.
pub struct Input {
    pub key: u64,
    pub value: Option<[u64; 8]>,
}

const INPUT: u64 = 11;
pub const ABSENT: u64 = DENIED - 4;

pub enum Role<'a> {
    Ordinary,
    Inputs(&'a [Input]),
    Prompt(&'a mut Session),
    Client(&'a mut Port, &'a mut Client),
    Provider(&'a mut Port, &'a mut Client),
    Block(&'a mut Port, &'a mut Client, &'a mut Block),
    Member(&'a mut Shared, Workload),
    Server(&'a mut Shared),
    /// The supervisor has withdrawn the dependent's next resume.
    CancelOnEntry,
}

impl Role<'_> {
    /// Only blocking requests suspend the countdown. An immediate
    /// reply, including a denial, leaves any pending timer intact.
    pub fn request(
        &mut self,
        handle: u64,
        id: u64,
        words: [u64; 8],
        remaining: impl FnOnce() -> u32,
    ) -> Result<Wait, u64> {
        match self {
            Self::Prompt(session) => session.request(handle, id, remaining),
            Self::Client(port, client) => port.read(client, handle, remaining),
            Self::Provider(port, client) => Err(port.provide(client, handle, id, words)),
            Self::Block(port, client, grant) => {
                grant.request(port, client, handle, id, words, remaining)
            }
            Self::Member(port, owner) => port.read(*owner, handle, remaining),
            Self::Server(port) => port.provide(handle, id, words, remaining),
            Self::Ordinary | Self::Inputs(_) | Self::CancelOnEntry => Err(DENIED),
        }
    }

    /// Fixed inputs have immediate replies. Other roles use their
    /// ordinary request path, which cannot grant access to this table.
    pub fn input(&self, handle: u64, key: u64) -> Option<Result<[u64; 8], u64>> {
        let Self::Inputs(inputs) = self else {
            return None;
        };
        if handle != INPUT {
            return Some(Err(DENIED));
        }
        let mut found = inputs.iter().filter(|entry| entry.key == key);
        Some(match (found.next(), found.next()) {
            (None, _) => Err(ABSENT),
            (Some(entry), None) => entry.value.ok_or(DENIED),
            _ => Err(DENIED),
        })
    }
}

#[test]
fn a_read_requires_the_exact_handle_and_an_unambiguous_granted_key() {
    let bytes = [1, 2, 3, 4, 5, 6, 7, 8];
    let inputs = [
        Input {
            key: 7,
            value: Some(bytes),
        },
        Input {
            key: 8,
            value: None,
        },
        Input {
            key: 9,
            value: Some(bytes),
        },
        Input {
            key: 9,
            value: None,
        },
    ];
    let role = Role::Inputs(&inputs);
    for handle in [0, 1, 4, 10, 12, (1 << 32) | 11] {
        assert_eq!(role.input(handle, 7), Some(Err(DENIED)));
    }
    assert_eq!(role.input(11, 7), Some(Ok(bytes)));
    assert_eq!(role.input(11, 7 | (1 << 32)), Some(Err(ABSENT)));
    assert_eq!(role.input(11, 8), Some(Err(DENIED)));
    assert_eq!(role.input(11, 9), Some(Err(DENIED)));
    assert_eq!(role.input(11, 7), Some(Ok(bytes)));
    assert_eq!(Role::Ordinary.input(11, 7), None);
    assert_eq!(
        Role::Ordinary.request(11, 7, bytes, || panic!()),
        Err(DENIED)
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::{BUSY, Reply};

    #[test]
    fn a_live_generation_alone_cannot_authorise_a_reply_or_release_the_slot() {
        let mut port = Port::default();
        let mut owner = Client::default();
        let mut other = Client::default();
        assert_eq!(
            Role::Client(&mut port, &mut owner).request(4, 0, [0; 8], || 42),
            Ok(Wait::Read)
        );
        let immediate = || panic!("an immediate reply must not suspend the timer");
        assert_eq!(
            Role::Provider(&mut port, &mut owner).request(5, 0, [0; 8], immediate),
            Err(1)
        );
        for mut role in [
            Role::Ordinary,
            Role::Prompt(&mut Session::default()),
            Role::Client(&mut port, &mut other),
        ] {
            assert_eq!(role.request(6, 1, [7; 8], immediate), Err(DENIED));
        }
        port.cancel(&mut owner);
        assert_eq!(
            Role::Provider(&mut port, &mut owner).request(6, 1, [7; 8], immediate),
            Err(DENIED)
        );
        assert_eq!(owner.take(), Some(Reply::Cancelled));
        assert_eq!(port.read(&mut other, 4, immediate), Err(BUSY));
        assert!(port.charged());
        port.retire(&mut owner);
        assert!(!port.charged());
    }
}
