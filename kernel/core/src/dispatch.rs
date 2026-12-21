//! Grants supplied by trusted launch code for a single dispatch.

use crate::prompt::Session;
use crate::service::block::Block;
use crate::service::project;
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
    Launch(u8),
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

/// The number of valid bytes followed by the zero-padded register values.
pub type Data = (u64, [u64; 8]);

pub fn snapshot(range: core::ops::Range<usize>, key: u64, read: impl Fn(usize) -> u8) -> Data {
    // Clamp before adding the user offset to the bundle position.
    let offset = key.min(range.len() as u64) as usize;
    let mut bytes = [[0; 8]; 8];
    let dest = bytes.as_flattened_mut();
    let count = dest.len().min(range.len() - offset);
    for (i, byte) in dest[..count].iter_mut().enumerate() {
        *byte = read(range.start + offset + i);
    }
    (count as u64, bytes.map(u64::from_le_bytes))
}

pub enum Role<'a> {
    Producer(
        core::ops::Range<usize>,
        &'a dyn Fn(usize) -> u8,
        &'a mut crate::service::result::Writer,
        &'a mut dyn FnMut(usize, &[u8]),
    ),
    Inspector(&'a mut dyn FnMut(u64) -> Data),
    /// The selected command's range in the immutable bundle and the image's reader.
    Snapshot(core::ops::Range<usize>, &'a dyn Fn(usize) -> u8),
    Reader(&'a mut project::Port, Workload),
    Source(&'a mut project::Port),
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
            Self::Producer(_, _, writer, store) => Err(writer.request(handle, id, words, store)),
            Self::Inspector(_) => Err(DENIED),
            Self::Reader(port, owner) if handle == INPUT => port.read(*owner, id, remaining),
            Self::Reader(..) => Err(DENIED),
            Self::Source(port) => port.provide(handle, id, words, remaining),
            Self::Prompt(session) => session.request(handle, id, remaining),
            Self::Client(port, client) => port.read(client, handle, remaining),
            Self::Provider(port, client) => Err(port.provide(client, handle, id, words)),
            Self::Block(port, client, grant) => {
                grant.request(port, client, handle, id, words, remaining)
            }
            Self::Member(port, owner) => port.read(*owner, handle, remaining),
            Self::Server(port) => port.provide(handle, id, words, remaining),
            Self::Snapshot(..) | Self::Ordinary | Self::Inputs(_) | Self::CancelOnEntry => {
                Err(DENIED)
            }
        }
    }

    /// Fixed inputs have immediate replies. Other roles use their
    /// ordinary request path, which cannot grant access to this table.
    pub fn input(&mut self, handle: u64, key: u64) -> Option<Result<Data, u64>> {
        let inputs = match self {
            Self::Inputs(_) | Self::Reader(..) | Self::Snapshot(..) if handle != INPUT => {
                return Some(Err(DENIED));
            }
            Self::Reader(port, owner) if port.reader_ticks(*owner) == 0 => {
                return Some(Err(DENIED));
            }
            Self::Reader(port, _) if port.eof(key) => return Some(Ok((0, [0; 8]))),
            Self::Snapshot(range, read) | Self::Producer(range, read, ..) if handle == INPUT => {
                return Some(Ok(snapshot(range.clone(), key, *read)));
            }
            Self::Producer(..) => return None,
            Self::Inspector(read) => {
                return Some(if handle == INPUT {
                    Ok(read(key))
                } else {
                    Err(DENIED)
                });
            }
            Self::Inputs(inputs) => inputs,
            _ => return None,
        };
        let mut found = inputs.iter().filter(|entry| entry.key == key);
        Some(match (found.next(), found.next()) {
            (None, _) => Err(ABSENT),
            (Some(entry), None) => entry.value.map(|words| (64, words)).ok_or(DENIED),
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
    let mut role = Role::Inputs(&inputs);
    for handle in [0, 1, 4, 10, 12, (1 << 32) | 11] {
        assert_eq!(role.input(handle, 7), Some(Err(DENIED)));
    }
    assert_eq!(role.input(11, 7), Some(Ok((64, bytes))));
    assert_eq!(role.input(11, 7 | (1 << 32)), Some(Err(ABSENT)));
    assert_eq!(role.input(11, 8), Some(Err(DENIED)));
    assert_eq!(role.input(11, 9), Some(Err(DENIED)));
    assert_eq!(role.input(11, 7), Some(Ok((64, bytes))));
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

#[test]
fn snapshot_reads_are_bounded_by_the_grant_at_every_offset() {
    for size in [0, 1, 63, 64, 65, 129, 4000, 16384 - 87] {
        let start = 87;
        let mut role = Role::Snapshot(start..start + size, &|i| i as u8);
        for offset in (0..=size as u64 + 1).chain([1 << 32, u64::MAX]) {
            let mut expected = [0; 64];
            let mut count = 0;
            for i in (start..start + size).skip(offset as usize).take(64) {
                expected[count] = i as u8;
                count += 1;
            }
            let Some(Ok((n, words))) = role.input(11, offset) else {
                panic!("read denied")
            };
            assert_eq!(n, count as u64);
            assert!(words.into_iter().flat_map(u64::to_le_bytes).eq(expected));
        }
    }
    let mut denied = Role::Snapshot(8..16, &|_| panic!("read without authority"));
    for handle in [0, 1, 2, 3, 12, (1 << 32) | 11] {
        assert_eq!(denied.input(handle, 0), Some(Err(DENIED)));
    }
}
