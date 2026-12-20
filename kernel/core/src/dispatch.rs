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

pub enum Role<'a> {
    Ordinary,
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
            Self::Ordinary | Self::CancelOnEntry => Err(DENIED),
        }
    }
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
