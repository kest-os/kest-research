use super::replay::claim;
use super::*;
use std::collections::BTreeSet;

#[test]
fn setup_controls_the_hint_but_does_not_dilute_the_measured_cost() {
    let trace = Trace {
        extents: vec![Extent { first: 1, end: 2 }, Extent { first: 7, end: 8 }],
        setup: vec![Take(0), Take(1)],
        requests: vec![Release(1), Take(1), Take(2), Release(0), Take(2)],
    };
    let attempts = trace.replay(Search::Current).unwrap();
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
            .replay(Search::Current)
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
        let error = trace
            .replay(Search::Current)
            .expect_err("accepted an invalid handle");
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

#[test]
fn replays_preserve_setup_and_ignore_valid_differences_in_frame_choice() {
    let trace = Trace {
        extents: vec![Extent { first: 1, end: 130 }],
        setup: vec![Take(7)],
        requests: vec![Take(3), Release(7), Take(0), Release(3), Take(3)],
    };
    let frames = |order| {
        trace
            .replay(order)
            .unwrap()
            .into_iter()
            .map(|a| (a.step, a.frame.unwrap()))
            .collect::<Vec<_>>()
    };
    assert_eq!(frames(Search::Current), [(1, 2), (3, 1), (5, 2)]);
    assert_eq!(frames(Search::Rotating), [(1, 65), (3, 129), (5, 1)]);
}

#[test]
fn both_searches_replay_every_saved_request() {
    for (name, trace) in workloads() {
        let loaded = Trace::parse(&trace.text()).unwrap();
        assert_eq!(loaded, trace);
        let a = trace.replay(Search::Current).unwrap();
        let b = loaded.replay(Search::Rotating).unwrap();
        assert_eq!(a.len(), b.len());
        for (left, right) in a.iter().zip(&b) {
            assert_eq!(left.step, right.step);
            assert_eq!(left.frame.is_some(), right.frame.is_some());
        }
        if name == "fresh" {
            assert!(a.iter().zip(&b).any(|(l, r)| l.frame != r.frame));
        }
    }
}

#[test]
fn a_search_can_only_claim_a_free_frame_it_cleared() {
    let runs = [Extent { first: 2, end: 4 }, Extent { first: 6, end: 7 }];
    let mut free = BTreeSet::from([2, 3, 6]);
    for (frame, cleared, reason) in [
        (None, None, "premature exhaustion"),
        (None, Some(2), "cleared on exhaustion"),
        (Some(4), Some(4), "frame outside the inventory"),
        (Some(2), None, "frame was not cleared"),
        (Some(3), Some(2), "cleared a different frame"),
    ] {
        assert_eq!(claim(&runs, &mut free, frame, cleared), Err(reason));
        assert_eq!(free.len(), 3);
    }
    claim(&runs, &mut free, Some(6), Some(6)).unwrap();
    assert_eq!(
        claim(&runs, &mut free, Some(6), Some(6)),
        Err("frame already held")
    );
    for n in [2, 3] {
        claim(&runs, &mut free, Some(n), Some(n)).unwrap();
    }
    claim(&runs, &mut free, None, None).unwrap();
    assert_eq!(
        claim(&runs, &mut free, Some(2), Some(2)),
        Err("frame already held")
    );
}

#[test]
fn malformed_traces_are_not_comparisons() {
    for text in [
        "",
        "take 0",
        "measure",
        "measure\nrelease 0",
        "measure\nmeasure\ntake 0",
        "measure\ntake junk",
        "measure\ntake 0 extra",
        "measure\nclaim 0",
        "measure\ntake -1",
        "take 1\nextent 1 2\nmeasure\ntake 0",
        "measure\nextent 1 2\ntake 0",
        "extent 1 18446744073709551616\nmeasure\ntake 0",
    ] {
        assert!(Trace::parse(text).is_err(), "accepted {text:?}");
    }
    for text in [
        "extent 0 9\nmeasure\ntake 0",
        "extent 3 2\nmeasure\ntake 0",
        "extent 1 3\nextent 2 4\nmeasure\ntake 0",
        "extent 1 4\ntake 1\nmeasure\ntake 1",
        "take 0\nmeasure\nrelease 0\ntake 1",
    ] {
        let trace = Trace::parse(text).unwrap();
        for order in [Search::Current, Search::Rotating] {
            assert!(trace.replay(order).is_err(), "accepted {text:?}");
        }
    }
}

#[test]
fn different_frames_are_valid_but_a_different_outcome_or_step_is_not() {
    let attempt = |step, frame| Attempt {
        step,
        frame,
        words: 1,
    };
    let first = [attempt(1, Some(5)), attempt(2, None)];
    let mut second = [attempt(1, Some(3)), attempt(2, None)];
    assert_eq!(differences(&first, &second).unwrap(), 1);
    assert_eq!(differences(&first, &first).unwrap(), 0);
    assert!(differences(&first, &second[..1]).is_err());
    second[1].step = 3;
    assert!(differences(&first, &second).is_err());
    second[1] = attempt(2, Some(1));
    assert!(differences(&first, &second).is_err());
}

fn fault(step: usize) -> replay::Disagreement {
    replay::Disagreement {
        order: Search::Rotating,
        phase: "measured",
        step,
        reason: "premature exhaustion",
    }
}

#[test]
fn reduction_keeps_the_search_phase_and_reason_even_if_the_step_changes() {
    let mut trace = Trace::parse(
        "extent 1 66\ntake 3\nrelease 3\ntake 2\nmeasure\ntake 8\ntake 4\ntake 6\ntake 9\ntake 5\nrelease 2\n",
    ).unwrap();
    let same = trace
        .shorten(|t| {
            let Some(index) = t.requests.iter().position(|r| *r == Take(9)) else {
                return Ok(None);
            };
            let mut failure = fault(index + 1);
            if !t.setup.contains(&Take(2)) {
                failure.phase = "setup";
            } else if !t.requests.contains(&Take(8)) {
                failure.order = Search::Current;
            } else if !t.requests.contains(&Take(6)) {
                failure.reason = "frame already held";
            }
            Ok(Some(failure))
        })
        .unwrap();
    assert_eq!(same.step, 3);
    assert_eq!(
        trace.text(),
        "extent 1 66\ntake 2\nmeasure\ntake 8\ntake 6\ntake 9\n"
    );
}

#[test]
fn reduction_removes_matching_releases_across_measure_without_losing_reuse() {
    let mut trace =
        Trace::parse("extent 1 3\ntake 8\ntake 9\nmeasure\nrelease 8\nrelease 9\ntake 9\n")
            .unwrap();
    trace
        .shorten(|t| {
            t.replay(Search::Current)?;
            Ok(
                (t.setup.contains(&Take(9)) && t.requests.contains(&Take(9)))
                    .then(|| fault(t.requests.len())),
            )
        })
        .unwrap();
    assert_eq!(
        trace.text(),
        "extent 1 3\ntake 9\nmeasure\nrelease 9\ntake 9\n"
    );
}

#[test]
fn exhaustion_leaves_the_handle_available_and_reduction_keeps_a_measured_take() {
    let mut trace =
        Trace::parse("extent 9 10\ntake 0\ntake 1\ntake 1\nrelease 0\nmeasure\ntake 1\n").unwrap();
    let fail = |t: &Trace| {
        Trace::parse(&t.text())?.replay(Search::Current)?;
        Ok((!t.setup.is_empty()).then_some(replay::Disagreement {
            phase: "setup",
            ..fault(1)
        }))
    };
    trace.shorten(fail).unwrap();
    assert_eq!(trace.text(), "extent 9 10\ntake 0\nmeasure\ntake 1\n");
    let again = trace.clone();
    trace.shorten(fail).unwrap();
    assert_eq!(trace, again);
}

#[test]
fn a_passing_replay_or_invalid_suffix_cannot_be_a_reduced_failure() {
    let mut pass = Trace::parse("extent 5 9\nmeasure\ntake 0\n").unwrap();
    let err = pass.shorten(reduce::disagreement).unwrap_err();
    assert!(err.to_string().contains("both searches passed"));
    for (request, expected) in [
        ("take 0", "already in use"),
        ("release 1", "unknown handle 1"),
    ] {
        let mut trace = Trace::parse(&format!("extent 5 9\nmeasure\ntake 0\n{request}")).unwrap();
        let err = trace.shorten(|_| Ok(Some(fault(1)))).unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
    }
}

#[test]
fn a_full_pool_needs_only_one_trial_per_size_of_unreleased_setup_prefix() {
    let mut trace = Trace {
        extents: vec![Extent { first: 1, end: 129 }],
        setup: (0..128).map(Take).collect(),
        requests: vec![Take(128)],
    };
    let calls = std::cell::Cell::new(0);
    trace
        .shorten(|t| {
            calls.set(calls.get() + 1);
            Ok((t.setup.len() == 128).then_some(replay::Disagreement {
                reason: "cleared on exhaustion",
                ..fault(1)
            }))
        })
        .unwrap();
    assert_eq!(trace.setup.len(), 128);
    // Original replay and widths 128, 64, ..., 1.
    assert_eq!(calls.get(), 9);
}
