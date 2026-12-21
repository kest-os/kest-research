use super::*;
use crate::dispatch::Role;
use crate::service::shared::Workload::{A, B};

fn immediate() -> u32 {
    panic!("immediate result stopped the clock")
}

#[test]
fn only_a_whole_matching_reply_can_wake_the_reader() {
    let mut port = Port::new(513);
    let mut reader = Role::Reader(&mut port, A);
    for handle in [1, 5, 6, 10, 11 + (1 << 32)] {
        assert_eq!(reader.input(handle, 0), Some(Err(DENIED)));
    }
    for offset in [513, 514, 1 << 32, u64::MAX] {
        assert_eq!(reader.input(11, offset), Some(Ok((0, [0; 8]))));
    }
    assert_eq!(reader.request(11, 510, [0; 8], || 55), Ok(Wait::Read));
    assert_eq!(reader.request(11, 0, [0; 8], immediate), Err(BUSY));
    let mut provider = Role::Source(&mut port);
    for handle in [6, 10, 11, 5 + (1 << 32)] {
        assert_eq!(provider.request(handle, 1, [0; 8], immediate), Err(DENIED));
    }
    assert_eq!(provider.request(5, 0, [0; 8], immediate), Err(1));
    assert_eq!(provider.request(5, 0, [0; 8], immediate), Err(DENIED));
    assert_eq!(provider.request(10, 2, [0; 8], immediate), Err(DENIED));
    assert_eq!(provider.request(10, 1, [0; 8], || 44), Ok(Wait::Device));
    assert_eq!(
        port.request(),
        Some(Request {
            id: 1,
            offset: 510,
            count: 3
        })
    );
    assert!(port.submit(1));
    let mut bytes = [0; 64];
    bytes[..3].copy_from_slice(b"abc");
    assert!(!port.complete(0, 3, bytes));
    assert!(!port.complete(1, 2, bytes));
    assert!(!port.complete(1, 4, bytes));
    assert!(!port.complete(1, 3, [1; 64]));
    assert!(port.complete(1, 3, bytes));
    assert!(!port.complete(1, 3, bytes));
    let words = [0x636261, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(port.provide(6, 1, words, immediate), Err(DENIED));
    assert_eq!(port.fetch(), Some((3, words)));
    assert_eq!(port.fetch(), None);
    assert_eq!(port.provide(6, 1, [0; 8], immediate), Err(DENIED));
    assert_eq!(port.provide(6, 0, words, immediate), Err(DENIED));
    assert_eq!(port.take(A), None);
    assert_eq!(port.provide(6, 1, words, || TURN), Ok(Wait::Receive));
    assert_eq!(port.provide(6, 1, words, immediate), Err(DENIED));
    port.close();
    assert_eq!(port.take(A), Some(Ok((3, words))));
    assert_eq!(port.take(A), None);
    assert_eq!(port.read(A, 0, immediate), Err(LOST));
    assert_eq!((port.reader_ticks(A), port.provider_ticks()), (55, 43));
}

#[test]
fn reads_spend_one_admission_and_never_refresh_either_turn() {
    let mut port = Port::new(32768);
    for id in 1..=1024 {
        let offset = if id % 2 == 0 { 0 } else { 32704 };
        assert_eq!(port.read(A, offset, || TURN), Ok(Wait::Read));
        assert_eq!(port.provide(5, 0, [0; 8], immediate), Err(id));
        assert_eq!(port.provide(10, id - 1, [0; 8], immediate), Err(DENIED));
        assert_eq!(port.provide(10, id, [0; 8], || TURN), Ok(Wait::Device));
        assert_eq!(
            port.request(),
            Some(Request {
                id,
                offset,
                count: 64
            })
        );
        assert!(port.submit(id));
        assert!(port.complete(id, 64, [id as u8; 64]));
        let (n, words) = port.fetch().unwrap();
        assert_eq!(port.provide(6, id - 1, words, immediate), Err(DENIED));
        assert_eq!(port.provide(6, id, words, || TURN), Ok(Wait::Receive));
        assert_eq!(port.take(A), Some(Ok((n, words))));
        assert_eq!(port.reader_ticks(A), TURN - id as u32);
        assert_eq!(port.provider_ticks(), TURN - 2 * id as u32);
    }
    assert_eq!(port.read(A, 0, immediate), Err(LIMIT));
}

#[test]
fn an_expired_turn_or_interrupted_transfer_cannot_publish_partial_bytes() {
    let mut port = Port::new(1);
    assert_eq!(port.read(A, 0, || 0), Ok(Wait::Exhausted));
    assert_eq!(port.provide(5, 0, [0; 8], immediate), Err(DENIED));
    for ticks in [0, 1] {
        let mut port = Port::new(1);
        assert_eq!(port.read(A, 0, || 100), Ok(Wait::Read));
        assert_eq!(port.provide(5, 0, [0; 8], immediate), Err(1));
        assert_eq!(
            port.provide(10, 1, [0; 8], || ticks),
            Ok(if ticks == 0 {
                Wait::Exhausted
            } else {
                Wait::Device
            })
        );
        port.close();
        assert!(!port.complete(1, 1, [0; 64]));
        assert_eq!(port.take(A), Some(Err(LOST)));
        assert_eq!(port.take(A), None);
        assert_eq!(port.read(A, 0, immediate), Err(LOST));
    }
}

fn fetch(port: &mut Port, owner: Workload, id: u64) {
    assert_eq!(port.read(owner, 0, || TURN), Ok(Wait::Read));
    assert_eq!(port.provide(5, 0, [0; 8], immediate), Err(id));
    assert_eq!(port.provide(10, id, [0; 8], || TURN), Ok(Wait::Device));
}

#[test]
fn an_abandoned_use_cannot_spend_a_peer_or_refresh_a_workload() {
    let mut port = Port::new(64);
    fetch(&mut port, A, 1);
    assert_eq!(port.provide(9, 1, [0; 8], immediate), Err(DENIED));
    port.stop(A);
    assert_eq!(port.read(A, 0, immediate), Err(DENIED));
    assert!(port.replace(A));
    assert_eq!(port.take(A), None);
    assert_eq!(port.read(A, 0, immediate), Err(BUSY));
    assert_eq!(port.reader_ticks(A), TURN);
    assert_eq!(port.fetch_status(), Some(CANCELLED));
    fetch(&mut port, B, 2);
    assert_eq!(port.charges(), [true, true]);
    for (handle, id) in [(9, 2), (6, 1), (9 + (1 << 32), 1)] {
        assert_eq!(port.provide(handle, id, [0; 8], immediate), Err(DENIED));
    }
    assert_eq!(port.provide(9, 1, [0; 8], immediate), Err(0));
    assert_eq!(port.charges(), [false, true]);
    assert!(port.submit(2));
    assert!(port.complete(2, 64, [0; 64]));
    port.fetch().unwrap();
    assert_eq!(port.provide(6, 2, [0; 8], || TURN), Ok(Wait::Receive));
    assert_eq!(port.take(B), Some(Ok((64, [0; 8]))));
    for id in 3..=1025 {
        fetch(&mut port, A, id);
        assert!(port.submit(id));
        assert!(port.complete(id, 64, [0; 64]));
        port.fetch().unwrap();
        for handle in [6, 9] {
            assert_eq!(port.provide(handle, 1, [0; 8], immediate), Err(DENIED));
        }
        assert_eq!(port.provide(6, id, [0; 8], || TURN), Ok(Wait::Receive));
        port.take(A).unwrap().unwrap();
    }
    assert_eq!(port.read(A, 0, immediate), Err(LIMIT));
    port.stop(A);
    assert!(!port.replace(A));
    fetch(&mut port, B, 1026);
}

#[test]
fn provider_stop_and_transport_retirement_are_distinct() {
    let mut port = Port::new(64);
    fetch(&mut port, B, 1);
    assert!(port.submit(1));
    port.close();
    assert_eq!(port.take(B), Some(Err(LOST)));
    assert_eq!(port.take(B), None);
    assert!(!port.replace_provider());
    assert!(!port.complete(2, 64, [0; 64]));
    assert!(!port.complete(1, 63, [0; 64]));
    assert_eq!(port.charges(), [false, true]);
    assert!(port.complete(1, 64, [0; 64]));
    assert_eq!(port.charges(), [false, false]);
    assert!(port.replace_provider());
    fetch(&mut port, B, 2);
    assert!(port.submit(2));
    assert!(!port.complete(1, 64, [0; 64]));
    assert!(port.complete(2, 64, [7; 64]));
    let data = port.fetch().unwrap();
    assert_eq!(port.provide(6, 1, data.1, immediate), Err(DENIED));
    assert_eq!(port.provide(9, 1, data.1, immediate), Err(DENIED));
    assert_eq!(port.provide(6, 2, data.1, || TURN), Ok(Wait::Receive));
    port.close();
    assert!(!port.replace_provider());
    assert_eq!(port.take(B), Some(Ok(data)));
}

#[test]
fn the_first_terminal_event_wins_until_permanent_stop() {
    #[derive(Clone, Copy, PartialEq)]
    enum Event {
        Commit,
        Cancel,
        Loss,
        Stop,
    }
    use Event::*;
    // An independent model keeps only the first outcome and whether
    // the reader survived. All orderings include repeated operations.
    for mut order in 0..256 {
        let mut port = Port::new(64);
        fetch(&mut port, A, 1);
        assert!(port.submit(1));
        assert!(port.complete(1, 64, [0; 64]));
        port.fetch().unwrap();
        let mut winner = None;
        let mut stopped = false;
        let mut lost = false;
        for _ in 0..4 {
            let event = [Commit, Cancel, Loss, Stop][order % 4];
            order /= 4;
            match event {
                Commit => assert_eq!(
                    port.provide(6, 1, [0; 8], || TURN).is_ok(),
                    winner.is_none()
                ),
                Cancel => port.cancel(A),
                Loss => {
                    port.close();
                    lost = true;
                }
                Stop => {
                    port.stop(A);
                    stopped = true;
                }
            }
            winner.get_or_insert(event);
            assert_eq!(port.charges(), [winner != Some(Commit) && !lost, false]);
        }
        let expected = match winner.unwrap() {
            _ if stopped => None,
            Commit => Some(Ok((64, [0; 8]))),
            Cancel => Some(Err(CANCELLED)),
            Loss => Some(Err(LOST)),
            Stop => unreachable!(),
        };
        assert_eq!(port.take(A), expected);
        assert_eq!(port.take(A), None);
    }
}

#[test]
fn cancellation_needs_no_reply_but_reuse_needs_both_owners_to_finish() {
    for first in [true, false] {
        let mut port = Port::new(64);
        assert_eq!(port.read(A, 0, || TURN), Ok(Wait::Read));
        port.cancel(A);
        assert_eq!(port.charges(), [false, false]);
        assert_eq!(port.take(A), Some(Err(CANCELLED)));
        fetch(&mut port, A, 2);
        assert!(port.submit(2));
        port.cancel(A);
        assert_eq!(port.take(A), Some(Err(CANCELLED)));
        for release in [first, !first] {
            assert_eq!(port.read(A, 0, immediate), Err(BUSY));
            if release {
                assert_eq!(port.provide(9, 2, [0; 8], immediate), Err(0));
                assert_eq!(port.provide(9, 2, [0; 8], immediate), Err(DENIED));
            } else {
                assert!(port.complete(2, 64, [0; 64]));
            }
        }
        assert_eq!(port.fetch(), None);
        assert_eq!(port.charges(), [false, false]);
    }
}

#[test]
fn stopped_readers_have_no_eof_grant_and_replacement_discards_old_results() {
    let mut port = Port::new(64);
    fetch(&mut port, A, 1);
    assert!(port.submit(1));
    assert!(port.complete(1, 64, [7; 64]));
    let (_, words) = port.fetch().unwrap();
    assert_eq!(port.provide(6, 1, words, || TURN), Ok(Wait::Receive));
    port.stop(A);
    assert_eq!(Role::Reader(&mut port, A).input(11, 64), Some(Err(DENIED)));
    assert!(port.replace(A));
    assert_eq!(port.take(A), None);
    assert_eq!(
        Role::Reader(&mut port, A).input(11, 64),
        Some(Ok((0, [0; 8])))
    );
    fetch(&mut port, A, 2);
    assert_eq!(port.provide(6, 1, words, immediate), Err(DENIED));
}
