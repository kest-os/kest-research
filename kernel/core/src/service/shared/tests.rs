use super::*;
use crate::dispatch::Role;
use crate::service::{BUSY, LOST, Reply};
use Workload::{A, B};

fn read(port: &mut Shared, owner: Workload) -> Result<Wait, u64> {
    Role::Member(port, owner).request(4, 0, [0; 8], || TURN)
}

fn provider(port: &mut Shared, handle: u64, tag: u64) -> u64 {
    Role::Server(port)
        .request(handle, tag, [tag; 8], || panic!("unexpected suspension"))
        .unwrap_err()
}

#[test]
fn a_replacement_must_wait_for_its_own_abandoned_use() {
    let mut port = Shared::default();
    assert_eq!(read(&mut port, A), Ok(Wait::Read));
    assert_eq!(provider(&mut port, 5, 0), 1);
    assert_eq!(provider(&mut port, 9, 1), DENIED);
    assert!(!port.replace(A));
    port.stop(A);
    assert!(port.replace(A));
    assert_eq!(read(&mut port, A), Ok(Wait::Busy));
    assert!(!port.client(A).admitted());
    assert_eq!(port.client(A).ticks(), TURN - 1);
    assert_eq!(read(&mut port, B), Ok(Wait::Read));
    for handle in [5, 6, 9] {
        for mut role in [Role::Member(&mut port, A), Role::Ordinary] {
            assert_eq!(role.request(handle, 1, [0; 8], || panic!()), Err(DENIED));
        }
    }
    assert_eq!(provider(&mut port, 5, 0), 2);
    assert_eq!(provider(&mut port, 6, 1), DENIED);
    assert_eq!(provider(&mut port, 9, 2), DENIED);
    assert_eq!(provider(&mut port, 0x1_0000_0009, 1), DENIED);
    assert_eq!(port.charges(), [true, true]);
    assert_eq!(provider(&mut port, 6, 2), 0);
    assert_eq!(port.charges(), [true, false]);
    assert_eq!(provider(&mut port, 9, 1), 0);
    assert_eq!(port.charges(), [false, false]);
    assert_eq!(read(&mut port, A), Ok(Wait::Read));
    assert_eq!(port.client(A).ticks(), TURN - 2);
    assert_eq!(provider(&mut port, 5, 0), 3);
    for (handle, tag) in [(9, 1), (6, 1), (6, 2), (9, 3), (7, 3), (8, 3)] {
        assert_eq!(provider(&mut port, handle, tag), DENIED);
        assert_eq!(port.charges(), [true, false]);
        assert_eq!(port.take(A), None);
    }
    assert_eq!(provider(&mut port, 6, 3), 0);
    assert_eq!(provider(&mut port, 6, 3), DENIED);
    assert_eq!(read(&mut port, A), Err(DENIED));
    port.retire();
    for (owner, tag) in [(A, 3), (B, 2)] {
        assert_eq!(port.take(owner), Some(Reply::Data([tag; 8])));
        assert_eq!(port.take(owner), None);
    }
}

#[test]
fn a_provider_receives_in_admission_order_and_keeps_its_remaining_time() {
    let mut port = Shared::default();
    assert_eq!(
        Role::Server(&mut port).request(5, 0, [0; 8], || 40),
        Ok(Wait::Receive)
    );
    assert_eq!(port.ticks(), 40);
    assert_eq!(read(&mut port, B), Ok(Wait::Read));
    assert_eq!(read(&mut port, A), Ok(Wait::Read));
    assert_eq!(port.resume(), Some(1));
    assert_eq!(port.resume(), None);
    assert_eq!(provider(&mut port, 5, 0), 2);
    assert_eq!(
        Role::Server(&mut port).request(5, 0, [0; 8], || TURN),
        Ok(Wait::Receive)
    );
    assert_eq!(port.ticks(), 39);
    port.stop(B);
    assert!(port.replace(B));
    assert_eq!(
        Role::Member(&mut port, B).request(4, 0, [0; 8], || 0),
        Ok(Wait::Exhausted)
    );
    assert_eq!(port.charges(), [true, true]);
    port.retire();
    assert_eq!(port.take(A), Some(Reply::Lost));
    assert_eq!(port.take(B), None);
    assert_eq!(port.charges(), [false, false]);
    assert_eq!(provider(&mut port, 5, 0), DENIED);
}

#[test]
fn a_withdrawn_read_never_needs_retirement_and_an_expired_turn_cannot_wait() {
    let mut port = Shared::default();
    assert_eq!(read(&mut port, A), Ok(Wait::Read));
    port.stop(A);
    assert_eq!(port.charges(), [false, false]);
    assert!(port.replace(A));
    assert_eq!(provider(&mut port, 9, 1), DENIED);
    assert_eq!(
        Role::Server(&mut port).request(5, 0, [0; 8], || 0),
        Ok(Wait::Exhausted)
    );
    port.retire();
    assert_eq!(read(&mut port, A), Err(LOST));
    let mut port = Shared {
        generation: u64::MAX - 1,
        ..Shared::default()
    };
    assert_eq!(read(&mut port, A), Err(BUSY));
    assert_eq!(port.charges(), [false, false]);
}

#[test]
fn each_delivered_use_ends_only_on_its_own_first_valid_event_or_verified_loss() {
    // Independent history model. For each prefix of every permutation,
    // deduce the result and charge from event positions alone.
    const STOP: usize = 0;
    const CANCEL: usize = 1;
    const RELEASE: usize = 2;
    const REPLY: usize = 3;
    const PEER: usize = 4;
    const LOSS: usize = 5;
    for mut order in 0..720 {
        let mut events = [STOP, CANCEL, RELEASE, REPLY, PEER, LOSS];
        for i in 1..events.len() {
            events.swap(i, order % (i + 1));
            order /= i + 1;
        }
        let mut port = Shared::default();
        for owner in [A, B] {
            assert_eq!(read(&mut port, owner), Ok(Wait::Read));
        }
        assert_eq!(provider(&mut port, 5, 0), 1);
        assert_eq!(provider(&mut port, 5, 0), 2);
        for (i, event) in events.iter().enumerate() {
            let at = |e| events[..=i].iter().position(|&v| v == e).unwrap_or(99);
            let abandoned = at(STOP).min(at(CANCEL));
            let answered = at(REPLY) < abandoned.min(at(LOSS));
            let released = abandoned < at(RELEASE) && at(RELEASE) < at(LOSS) && !answered;
            let peer = at(PEER) < at(LOSS);
            let status = |ok| if ok { 0 } else { DENIED };
            match *event {
                STOP => port.stop(A),
                CANCEL => port.cancel(A),
                RELEASE => assert_eq!(provider(&mut port, 9, 1), status(released)),
                REPLY => assert_eq!(provider(&mut port, 6, 1), status(answered)),
                PEER => assert_eq!(provider(&mut port, 6, 2), status(peer)),
                LOSS => port.retire(),
                _ => unreachable!(),
            }
            let live = at(LOSS) > i;
            assert_eq!(
                port.charges(),
                [live && !answered && !released, live && !peer]
            );
            let result = if at(STOP) <= i {
                None
            } else if answered {
                Some(Reply::Data([1; 8]))
            } else if at(CANCEL) < at(LOSS) {
                Some(Reply::Cancelled)
            } else {
                (!live).then_some(Reply::Lost)
            };
            assert_eq!(port.client(A).result, result);
            assert_eq!(
                port.client(B).result,
                if peer {
                    Some(Reply::Data([2; 8]))
                } else {
                    (!live).then_some(Reply::Lost)
                }
            );
        }
    }
}
