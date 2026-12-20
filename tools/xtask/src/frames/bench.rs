//! Run the same host requests with the word counter removed. Keep the
//! observed results so each timed batch can be checked after the clock stops.
use super::{Attempt, Release, Request, Result, Search, Take, Trace, differences, workloads};
use crate::{
    build::{self, Image},
    observe::{Layout, PAGE},
    stress, test,
};
use kest_kernel_core::frames::{Frame, Pool, Storage};
use std::fmt::Write;
use std::{env, fs, hint::black_box, path::Path, time::Instant};

const SAMPLES: usize = 9;
const SEARCHES: [Search; 2] = [Search::Current, Search::Rotating];
type Outcome = (Option<u64>, Option<u64>);

struct Plan {
    setup: Vec<Outcome>,
    measured: Vec<Outcome>,
    slots: usize,
    copies: usize,
    repeats: usize,
}

fn plan(trace: &Trace, order: Search) -> Result<(Plan, Vec<Attempt>)> {
    let mut setup = Vec::new();
    let attempts = trace.replay_with(order, |n| setup.push((n, n)))?;
    let measured = setup.split_off(setup.len() - attempts.len());
    // Workloads use dense handle numbers. Only built-in traces reach here.
    let slots = trace
        .setup
        .iter()
        .chain(&trace.requests)
        .map(|&r| match r {
            Take(id) | Release(id) => id + 1,
        })
        .max()
        .unwrap();
    // Amortize the clock over a batch. Only unsuccessful takes leave both
    // the hint and all ownership unchanged and can reuse a single pool.
    const TARGET: usize = 4096;
    let batches = TARGET.div_ceil(attempts.len());
    let unchanged =
        attempts.len() == trace.requests.len() && attempts.iter().all(|a| a.frame.is_none());
    let (copies, repeats) = if unchanged {
        (1, batches)
    } else {
        (batches.min(16), 1)
    };
    Ok((
        Plan {
            setup,
            measured: measured.repeat(repeats),
            slots,
            copies,
            repeats,
        },
        attempts,
    ))
}

struct Trial<'a> {
    pool: Pool<'a>,
    held: Vec<Option<Frame>>,
    seen: Vec<Outcome>,
}

impl Trial<'_> {
    fn play<const ROTATE: bool>(&mut self, requests: &[Request]) -> Result<()> {
        for &request in requests {
            match request {
                Take(id) => {
                    let mut cleared = None;
                    let clear = |n| cleared = Some(n);
                    let frame = if ROTATE {
                        self.pool.allocate_rotating(clear)
                    } else {
                        self.pool.allocate(clear)
                    }
                    .ok();
                    self.seen.push((frame.as_ref().map(Frame::number), cleared));
                    self.held[id] = frame;
                }
                Release(id) => {
                    let frame = self.held[id]
                        .take()
                        .ok_or("uncounted allocation failed before release")?;
                    self.pool.release(frame);
                }
            }
        }
        Ok(())
    }
}

fn check(observed: &[Outcome], expected: &[Outcome]) -> Result<()> {
    if observed != expected {
        return Err("uncounted allocation or clearing differed from checked replay".into());
    }
    Ok(())
}

fn sample(trace: &Trace, plan: &Plan, order: Search) -> Result<u128> {
    // Select the same fixed order as the image before starting the clock.
    let play = match order {
        Search::Current => Trial::play::<false>,
        Search::Rotating => Trial::play::<true>,
    };
    let mut storage: Vec<_> = (0..plan.copies).map(|_| Storage::new()).collect();
    let mut trials = Vec::with_capacity(plan.copies);
    for store in &mut storage {
        let mut trial = Trial {
            pool: Pool::new(store, &trace.extents)
                .map_err(|e| format!("invalid extents: {e:?}"))?,
            held: (0..plan.slots).map(|_| None).collect(),
            seen: Vec::with_capacity(plan.setup.len().max(plan.measured.len())),
        };
        play(&mut trial, &trace.setup)?;
        check(&trial.seen, &plan.setup)?;
        trial.seen.clear();
        trials.push(trial);
    }
    let start = Instant::now();
    for trial in &mut trials {
        for _ in 0..plan.repeats {
            play(trial, black_box(&trace.requests))?;
        }
    }
    let elapsed = start.elapsed().as_nanos();
    for mut trial in trials {
        check(&trial.seen, &plan.measured)?;
        for frame in trial.held.into_iter().flatten() {
            trial.pool.release(frame);
        }
        if !trial.pool.is_full() {
            return Err("timed batch did not restore the pool".into());
        }
    }
    Ok(elapsed)
}

fn median(mut samples: [u128; SAMPLES]) -> u128 {
    samples.sort_unstable();
    samples[SAMPLES / 2]
}

fn order(round: usize) -> [usize; 2] {
    if round.is_multiple_of(2) {
        [0, 1]
    } else {
        [1, 0]
    }
}

fn measure(name: &str, trace: &Trace, report: &mut String) -> Result<()> {
    let (current, a) = plan(trace, Search::Current)?;
    let (rotating, b) = plan(trace, Search::Rotating)?;
    differences(&a, &b)?;
    let plans = [current, rotating];
    let mut samples = [[0; SAMPLES]; 2];
    for round in 0..=SAMPLES {
        for i in order(round) {
            let elapsed = sample(trace, &plans[i], SEARCHES[i])?;
            if round > 0 {
                samples[i][round - 1] = elapsed;
            }
        }
    }
    for (i, search) in SEARCHES.into_iter().enumerate() {
        let attempts = plans[i].copies * plans[i].measured.len();
        row(report, name, search, attempts, samples[i])?;
    }
    Ok(())
}

fn row(
    report: &mut String,
    name: &str,
    search: Search,
    attempts: usize,
    samples: [u128; SAMPLES],
) -> Result<()> {
    let search = format!("{search:?}");
    let ns = |n: u128| n as f64 / attempts as f64;
    write!(
        report,
        "{name:<14}{search:<10} {attempts:>8} {:>9.2} ",
        ns(median(samples))
    )?;
    for elapsed in samples {
        write!(report, " {:>8.2}", ns(elapsed))?;
    }
    writeln!(report)?;
    Ok(())
}

fn images(copy: &Path, order: Search, report: &mut String) -> Result<test::Names> {
    let order = format!("{order:?}");
    eprintln!("Checking {order} in QEMU...");
    let names = test::guest_results(copy, &order)?;
    for image in Image::ALL {
        let name = image.file_name();
        let bytes = fs::read(copy.join(build::OUTPUT).join(name))?;
        let size = Layout::read(&bytes)?.code_bytes();
        writeln!(
            report,
            "{order:<10} {name:<16} {size:>8} {:>12}",
            size.div_ceil(PAGE as u64)
        )?;
    }
    Ok(names)
}

fn same_coverage(a: &test::Names, b: &test::Names) -> Result<()> {
    if a != b {
        return Err(format!(
            "different QEMU scenarios or checks: {:?}",
            a.symmetric_difference(b).collect::<Vec<_>>()
        )
        .into());
    }
    Ok(())
}

pub fn run() -> Result<()> {
    let root = env::current_dir()?;
    let copy = root
        .join(build::OUTPUT)
        .join(format!("bench-{}", std::process::id()));
    fs::create_dir_all(root.join(build::OUTPUT))?;
    fs::create_dir(&copy)?;
    let mut report = String::from("Search     Image            Code bytes  4 KiB pages\n");
    let checked: Result<()> = (|| {
        let current = copy.join("current");
        let rotating = copy.join("rotating");
        test::copy_sources(&root, &current)?;
        test::copy_sources(&current, &rotating)?;
        stress::rotate(&rotating)?;
        let a = images(&current, Search::Current, &mut report)?;
        let b = images(&rotating, Search::Rotating, &mut report)?;
        same_coverage(&a, &b)
    })();
    if let Err(error) = checked {
        return Err(format!("{error} (copy retained in {})", copy.display()).into());
    }
    fs::remove_dir_all(copy)?;
    writeln!(
        report,
        "\nHost ns per allocation attempt, including releases in the measured requests"
    )?;
    writeln!(
        report,
        "Workload      Search     Attempts    Median   Samples in run order"
    )?;
    for (name, trace) in workloads() {
        measure(name, &trace, &mut report).map_err(|e| format!("{name}: {e}"))?;
    }
    print!("{report}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_count_measured_attempts_and_preserve_each_search_order() {
        let trace =
            Trace::parse("extent 1 130\ntake 2\nmeasure\ntake 0\nrelease 2\ntake 1\n").unwrap();
        for (order, expected) in [(Search::Current, [2, 1]), (Search::Rotating, [65, 129])] {
            let (p, a) = plan(&trace, order).unwrap();
            assert_eq!(p.slots, 3);
            assert_eq!(p.setup, [(Some(1), Some(1))]);
            assert_eq!(p.measured, expected.map(|n| (Some(n), Some(n))));
            assert_eq!(a.iter().map(|a| a.step).collect::<Vec<_>>(), [1, 3]);
            assert_eq!(p.repeats, 1);
            assert!(sample(&trace, &p, order).is_ok());
        }
    }

    #[test]
    fn timing_disallows_missing_extra_or_incorrect_results_and_clears() {
        let expected = [(Some(5), Some(5)), (None, None)];
        assert!(check(&expected, &expected).is_ok());
        for bad in [
            vec![expected[0]],
            vec![expected[0], expected[1], expected[1]],
            vec![(Some(2), Some(2)), expected[1]],
            vec![(Some(5), Some(6)), expected[1]],
            vec![expected[0], (None, Some(3))],
            vec![expected[0], (Some(5), Some(5))],
        ] {
            assert!(check(&bad, &expected).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_unchanged_exhausted_traces_repeat_on_one_pool() {
        for (name, trace) in workloads() {
            for which in [Search::Current, Search::Rotating] {
                let (p, a) = plan(&trace, which).unwrap();
                assert_eq!(
                    p.repeats > 1,
                    matches!(name, "empty" | "exhausted"),
                    "{name}"
                );
                assert_eq!(p.measured.len(), a.len() * p.repeats);
                assert!(p.copies > 0 && p.copies <= 16);
            }
        }
    }

    #[test]
    fn timing_alternates_the_first_search_and_uses_the_middle_sample() {
        assert_eq!(order(0), [0, 1]);
        assert_eq!(order(1), [1, 0]);
        assert_eq!(order(2), [0, 1]);
        assert_eq!(median([1200, 100, 104, 101, 105, 103, 107, 102, 106]), 104);
    }

    #[test]
    fn an_uncounted_failure_cannot_release_an_absent_token() {
        let mut store = Storage::new();
        let mut trial = Trial {
            pool: Pool::new(&mut store, &[]).unwrap(),
            held: vec![None],
            seen: Vec::new(),
        };
        assert!(trial.play::<false>(&[Take(0), Release(0)]).is_err());
    }

    #[test]
    fn matching_totals_cannot_hide_a_missing_scenario_or_check() {
        let names = |scenario: &str, check: &str| {
            test::Names::from([format!("scenario {scenario}"), format!("check {check}")])
        };
        let a = names("boot", "frames");
        assert!(same_coverage(&a, &a).is_ok());
        for b in [names("other", "frames"), names("boot", "different")] {
            assert!(same_coverage(&a, &b).is_err());
        }
    }

    #[test]
    fn each_sample_uses_all_measured_attempts_and_stays_in_run_order() {
        let mut text = String::new();
        row(
            &mut text,
            "trace",
            Search::Current,
            4,
            [400, 24, 10, 20, 16, 30, 4, 56, 12],
        )
        .unwrap();
        assert_eq!(
            text.split_whitespace().collect::<Vec<_>>(),
            [
                "trace", "Current", "4", "5.00", "100.00", "6.00", "2.50", "5.00", "4.00", "7.50",
                "1.00", "14.00", "3.00"
            ]
        );
    }
}
