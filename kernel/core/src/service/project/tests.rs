use super::*;
use crate::dispatch::Role;

fn immediate() -> u32 {
    panic!("immediate result stopped the clock")
}

#[test]
fn only_a_whole_matching_reply_can_wake_the_reader() {
    let mut port = Port::new(513);
    let mut reader = Role::Reader(&mut port);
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
    assert_eq!(port.take(), None);
    assert_eq!(port.provide(6, 1, words, || TURN), Ok(Wait::Receive));
    assert_eq!(port.provide(6, 1, words, immediate), Err(DENIED));
    port.close();
    assert_eq!(port.take(), Some(Ok((3, words))));
    assert_eq!(port.take(), None);
    assert_eq!(port.read(0, immediate), Err(LOST));
    assert_eq!((port.reader_ticks(), port.provider_ticks()), (55, 43));
}

#[test]
fn reads_spend_one_admission_and_never_refresh_either_turn() {
    let mut port = Port::new(32768);
    for id in 1..=1024 {
        let offset = if id % 2 == 0 { 0 } else { 32704 };
        assert_eq!(port.read(offset, || TURN), Ok(Wait::Read));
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
        assert!(port.complete(id, 64, [id as u8; 64]));
        let (n, words) = port.fetch().unwrap();
        assert_eq!(port.provide(6, id - 1, words, immediate), Err(DENIED));
        assert_eq!(port.provide(6, id, words, || TURN), Ok(Wait::Receive));
        assert_eq!(port.take(), Some(Ok((n, words))));
        assert_eq!(port.reader_ticks(), TURN - id as u32);
        assert_eq!(port.provider_ticks(), TURN - 2 * id as u32);
    }
    assert_eq!(port.read(0, immediate), Err(LIMIT));
}

#[test]
fn an_expired_turn_or_interrupted_transfer_cannot_publish_partial_bytes() {
    let mut port = Port::new(1);
    assert_eq!(port.read(0, || 0), Ok(Wait::Exhausted));
    assert_eq!(port.provide(5, 0, [0; 8], immediate), Err(DENIED));
    for ticks in [0, 1] {
        let mut port = Port::new(1);
        assert_eq!(port.read(0, || 100), Ok(Wait::Read));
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
        assert_eq!(port.take(), Some(Err(LOST)));
        assert_eq!(port.take(), None);
        assert_eq!(port.read(0, immediate), Err(LOST));
    }
}
