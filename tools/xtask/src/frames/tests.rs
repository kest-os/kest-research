use super::Request::{Release, Take};
use super::*;

#[test]
fn setup_controls_the_hint_but_does_not_dilute_the_measured_cost() {
    let trace = Trace {
        extents: vec![Extent { first: 1, end: 2 }, Extent { first: 7, end: 8 }],
        setup: vec![Take(0), Take(1)],
        requests: vec![Release(1), Take(1), Take(2), Release(0), Take(2)],
    };
    let attempts = trace.replay().unwrap();
    let costs: Vec<_> = attempts
        .iter()
        .map(|a| (a.step, a.frame, a.words))
        .collect();
    assert_eq!(costs, [(2, Some(7), 2), (3, None, 2), (5, Some(1), 1)]);
}

#[test]
fn traces_keep_request_handles_separate_from_frame_choices() {
    let trace = Trace {
        extents: vec![Extent { first: 9, end: 74 }],
        setup: vec![Take(0)],
        requests: vec![Take(1), Release(0), Take(0)],
    };
    assert_eq!(
        trace.text(),
        "extent 9 74\ntake 0\nmeasure\ntake 1\nrelease 0\ntake 0\n"
    );
}

#[test]
fn the_baseline_includes_a_full_length_success_and_failure() {
    let cases = workloads();
    let get = |name| {
        cases
            .iter()
            .find(|(n, _)| *n == name)
            .unwrap()
            .1
            .replay()
            .unwrap()
    };
    let worst = get("worst");
    // At most 65,536 frames minus frame zero and 255 separating gaps.
    // Each of 256 extents can add at most 63 bits of padding.
    let max = (65536 - 256 + 256 * 63) / 64;
    assert_eq!(worst.len(), 2);
    assert_eq!((worst[0].frame, worst[0].words), (Some(65535), max));
    assert_eq!((worst[1].frame, worst[1].words), (None, max));
    for (name, count, exhausted, longest) in [
        ("empty", 1, true, 0),
        ("fresh", 4096, false, 1),
        ("churn", 1536, false, 1),
        ("fragmented", 48, false, 4),
        ("nearly-full", 64, false, 64),
        ("exhausted", 64, true, 64),
    ] {
        let attempts = get(name);
        assert_eq!(attempts.len(), count, "{name}");
        assert!(
            attempts.iter().all(|a| a.frame.is_none() == exhausted),
            "{name}"
        );
        assert_eq!(
            attempts.iter().map(|a| a.words).max(),
            Some(longest),
            "{name}"
        );
    }
}

#[test]
fn a_trace_cannot_replace_a_live_handle_or_release_an_absent_one() {
    for (requests, reason) in [
        (vec![Take(0), Take(0)], "already in use"),
        (vec![Take(0), Release(0), Release(0)], "unknown handle"),
        (vec![Take(0), Take(1), Release(1)], "unknown handle"),
    ] {
        let trace = Trace {
            extents: vec![Extent { first: 10, end: 11 }],
            setup: vec![],
            requests,
        };
        let error = trace.replay().err().expect("accepted an invalid handle");
        assert!(error.to_string().contains(reason), "{error}");
    }
}

#[test]
fn results_include_exhaustion_and_identify_the_first_worst_step() {
    let attempts = [
        Attempt {
            step: 1,
            frame: Some(42),
            words: 1,
        },
        Attempt {
            step: 3,
            frame: Some(7),
            words: 3,
        },
        Attempt {
            step: 4,
            frame: None,
            words: 3,
        },
    ];
    let (summary, rows) = report(&attempts).unwrap();
    assert_eq!(
        summary.split_whitespace().collect::<Vec<_>>(),
        ["3", "1", "7", "2.33", "3", "3"]
    );
    assert_eq!(
        rows,
        "step\tframe\twords\n1\t42\t1\n3\t7\t3\n4\texhausted\t3\n"
    );
    assert!(report(&[]).is_err());
}
