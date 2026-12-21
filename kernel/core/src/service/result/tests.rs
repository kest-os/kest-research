use super::*;
use crate::dispatch::DENIED;
use crate::program::Outcome::*;

const FIRST: u64 = 1 << 32;

#[test]
fn only_an_exact_finish_followed_by_clean_exit_hands_off() {
    for capacity in 0..=4096 {
        let mut writer = Writer::new(1, capacity);
        let mut seen = 0;
        for start in (0..676).step_by(64) {
            let end = (start + 64).min(676);
            let id = FIRST | ((end - start) << 16) | start;
            let status = writer.request(12, id, [u64::MAX; 8], |at, bytes| {
                assert_eq!(seen, at);
                assert!(bytes.iter().all(|&b| b == 255));
                seen += bytes.len();
            });
            if end > capacity as u64 {
                assert_eq!(status, 2);
                break;
            }
            assert_eq!(status, 0);
        }
        assert_eq!(writer.accepted(), seen);
        if capacity == 675 {
            assert_eq!(seen, 640)
        }
        let ok = capacity >= 676;
        assert_eq!(
            writer.request(13, FIRST | seen as u64, [0; 8], |_, _| panic!()) == 0,
            ok
        );
        assert_eq!(writer.stop(Some(Exit(0))).is_some(), ok);
    }
}

#[test]
fn writer_checks_identity_before_state_and_never_repairs_failed_writes() {
    for (handle, arg, status) in [
        (12, 0, 4),
        (12, 65 << 16, 4),
        (12, 1 << 16 | 1, 3),
        (13, 0, 5),
        (13, 3, 5),
    ] {
        let mut writer = Writer::new(2, 64);
        for bad in [FIRST, 3 << 32, 0, u64::MAX] {
            assert_eq!(
                writer.request(handle, bad | arg, [1; 8], |_, _| panic!()),
                DENIED
            );
        }
        let tag = 2 << 32;
        assert_eq!(
            writer.request(12 | FIRST, tag, [1; 8], |_, _| panic!()),
            DENIED
        );
        assert_eq!(
            writer.request(handle, tag | arg, [1; 8], |_, _| panic!()),
            status
        );
        assert_eq!(
            writer.request(12, tag | 1 << 16, [0; 8], |_, _| panic!()),
            DENIED
        );
        assert!(writer.stop(Some(Exit(0))).is_none());
    }
}

#[test]
fn stopping_and_finishing_are_distinct_and_sealed_bytes_never_change() {
    for outcome in [
        None,
        Some(Deadline),
        Some(Fault(6)),
        Some(Exit(1)),
        Some(Exit(0)),
    ] {
        for finish in [None, Some(1), Some(2), Some(3)] {
            let mut w = Writer::new(1, 2);
            assert_eq!(
                w.request(12, FIRST | 2 << 16, [0x1234; 8], |at, b| {
                    assert_eq!(at, 0);
                    assert_eq!(b, [52, 18])
                }),
                0
            );
            if let Some(n) = finish {
                assert_eq!(
                    w.request(13, FIRST | n, [0; 8], |_, _| panic!()),
                    if n == 2 { 0 } else { 5 }
                );
                for h in [12, 13] {
                    assert_eq!(w.request(h, FIRST | 2, [0; 8], |_, _| panic!()), DENIED)
                }
            }
            assert_eq!(
                w.stop(outcome).is_some(),
                finish == Some(2) && outcome == Some(Exit(0))
            );
        }
    }
}

#[test]
fn validate_both_grants_and_files_before_charging_the_slot() {
    let file=b"KRS1\x19\0\0\0\x02\x00\x10\x01\x01a\0\0\0\0KEX1\x01\0\0\0aKEX2\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x01\0\0\0b";
    let parse = |file: &[u8], free| Job::admit(file.len(), free, |i| file[i]);
    assert!(parse(file, 15).is_err());
    assert!(parse(file, 16).is_ok());
    for i in 0..file.len() {
        assert!(parse(&file[..i], 100).is_err())
    }
    for (i, v) in [
        (0, 0),
        (4, 26),
        (8, 3),
        (8, 0),
        (9, 1),
        (11, 2),
        (12, 65),
        (17, 1),
        (18, 0),
        (27, 0),
    ] {
        let mut bad = *file;
        bad[i] = v;
        assert!(parse(&bad, 100).is_err(), "{i}");
    }
}
