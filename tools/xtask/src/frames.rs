//! Replay logical requests against the frame pool on the host.
use crate::{Result, build};
use kest_kernel_core::frames::Search;
use kest_kernel_core::inventory::{Extent, MAX_EXTENTS, PAGE_SIZE, RAM_BYTES};
use std::fmt::Write;
use std::fs;
use std::path::Path;

pub(super) mod bench;
mod reduce;
mod replay;

pub use reduce::reduce;

/// The handle identifies an allocation, independent of the frame it gets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Request {
    Take(usize),
    Release(usize),
}
use Request::{Release, Take};

#[derive(Clone, Debug, Eq, PartialEq)]
struct Trace {
    extents: Vec<Extent>,
    setup: Vec<Request>,
    requests: Vec<Request>,
}

#[derive(Debug, Eq, PartialEq)]
struct Attempt {
    step: usize,
    frame: Option<u64>,
    words: usize,
}

impl Trace {
    fn text(&self) -> String {
        let mut text = String::new();
        for run in &self.extents {
            writeln!(text, "extent {} {}", run.first, run.end).unwrap();
        }
        for (prefix, requests) in [("", &self.setup), ("measure\n", &self.requests)] {
            text.push_str(prefix);
            for request in requests {
                match request {
                    Take(id) => writeln!(text, "take {id}"),
                    Release(id) => writeln!(text, "release {id}"),
                }
                .unwrap();
            }
        }
        text
    }

    fn parse(text: &str) -> Result<Self> {
        let mut extents = Vec::new();
        let mut setup = Vec::new();
        let mut requests = Vec::new();
        let mut measuring = false;
        for (index, line) in text.lines().enumerate() {
            let invalid = || format!("invalid frame trace at line {}", index + 1);
            let words: Vec<_> = line.split(' ').collect();
            match words.as_slice() {
                ["extent", first, end] if !measuring && setup.is_empty() => {
                    extents.push(Extent {
                        first: first.parse().map_err(|_| invalid())?,
                        end: end.parse().map_err(|_| invalid())?,
                    });
                }
                ["measure"] if !measuring => measuring = true,
                [op @ ("take" | "release"), handle] => {
                    let id = handle.parse().map_err(|_| invalid())?;
                    let list = if measuring { &mut requests } else { &mut setup };
                    list.push(if *op == "take" { Take(id) } else { Release(id) });
                }
                _ => return Err(invalid().into()),
            }
        }
        let trace = Self {
            extents,
            setup,
            requests,
        };
        if !trace.has_attempt() {
            return Err("expected an allocation after measure".into());
        }
        Ok(trace)
    }

    fn has_attempt(&self) -> bool {
        self.requests.iter().any(|r| matches!(r, Take(_)))
    }
}

fn workloads() -> Vec<(&'static str, Trace)> {
    const N: usize = 4096;
    let fill = |n| (0..n).map(Take).collect();
    let case = |held, requests| Trace {
        extents: vec![Extent {
            first: 1,
            end: N as u64 + 1,
        }],
        setup: fill(held),
        requests,
    };
    // Reuse six handles above the eight permanent boot claims.
    let churn = (0..256)
        .flat_map(|_| (8..14).map(Take).chain((8..14).rev().map(Release)))
        .collect();
    // Leave three isolated holes in every fourth word.
    let holes = (0..N).step_by(256).flat_map(|i| [i, i + 31, i + 63]);
    let mut fragmented = case(N, holes.clone().map(Take).collect());
    fragmented.setup.extend(holes.map(Release));
    // One hole at a time. Step by a stride coprime to the number of frames.
    const STRIDE: usize = 1531;
    let nearly_full = (0..64)
        .flat_map(|i| {
            let id = (N - 1 + i * STRIDE) % N;
            [Release(id), Take(id)]
        })
        .collect();

    // Maximum padding: all but the last extent hold a single frame.
    // The last frame occupies a word of its own, just before the wrap.
    let end = RAM_BYTES / PAGE_SIZE;
    let extents = (0..MAX_EXTENTS)
        .map(|i| {
            let first = 2 * i as u64 + 1;
            Extent {
                first,
                end: if i + 1 == MAX_EXTENTS { end } else { first + 1 },
            }
        })
        .collect();
    let held = end as usize - MAX_EXTENTS;
    let worst = Trace {
        extents,
        setup: fill(held),
        requests: vec![Release(held - 1), Take(held - 1), Take(held)],
    };
    vec![
        (
            "empty",
            Trace {
                extents: vec![],
                setup: vec![],
                requests: vec![Take(0)],
            },
        ),
        ("fresh", case(0, fill(N))),
        ("churn", case(8, churn)),
        ("fragmented", fragmented),
        ("nearly-full", case(N, nearly_full)),
        ("exhausted", case(N, vec![Take(N); 64])),
        ("worst", worst),
    ]
}

pub fn run(saved: Option<&Path>) -> Result<()> {
    println!("Bitmap words read per allocation attempt (setup excluded)");
    println!(
        "Workload      Search       Attempts   Failed    Total     Mean      Max     Step  Different"
    );
    if let Some(path) = saved {
        let trace = Trace::parse(&fs::read_to_string(path)?)?;
        return compare("saved", &trace, None);
    }
    let dir = Path::new(build::OUTPUT).join("frames");
    fs::create_dir_all(&dir)?;
    for (name, trace) in workloads() {
        // Keep even a failing input, independent of either search's choices.
        let path = dir.join(format!("{name}.trace"));
        fs::write(&path, trace.text())?;
        compare(name, &trace, Some(&dir))
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    println!("Requests and per-attempt results in {}", dir.display());
    Ok(())
}

fn compare(name: &str, trace: &Trace, dir: Option<&Path>) -> Result<()> {
    let current = trace.replay(Search::Current)?;
    let rotating = trace.replay(Search::Rotating)?;
    let changed = differences(&current, &rotating)?;
    let (a, rows) = report(&current)?;
    let (b, other) = report(&rotating)?;
    if let Some(dir) = dir {
        fs::write(dir.join(format!("{name}.tsv")), rows)?;
        fs::write(dir.join(format!("{name}.rotating.tsv")), other)?;
    }
    println!("{name:<14}current     {a}");
    println!("{name:<14}rotating    {b}{changed:>11}");
    Ok(())
}

fn differences(a: &[Attempt], b: &[Attempt]) -> Result<usize> {
    if a.len() != b.len() {
        return Err("different numbers of allocation attempts".into());
    }
    let mut changed = 0;
    for (left, right) in a.iter().zip(b) {
        if left.step != right.step || left.frame.is_some() != right.frame.is_some() {
            return Err(format!("different steps or exhaustion at step {}", left.step).into());
        }
        changed += usize::from(left.frame != right.frame);
    }
    Ok(changed)
}

fn report(attempts: &[Attempt]) -> Result<(String, String)> {
    let worst = attempts
        .iter()
        .rev()
        .max_by_key(|a| a.words)
        .ok_or("no allocation attempts")?;
    let count = attempts.len();
    let failed = attempts.iter().filter(|a| a.frame.is_none()).count();
    let total = attempts.iter().map(|a| a.words).sum::<usize>();
    let mean = total as f64 / count as f64;
    let summary = format!(
        "{count:>9}{failed:>9}{total:>9}{mean:>9.2}{:>9}{:>9}",
        worst.words, worst.step
    );
    let mut rows = String::from("step\tframe\twords\n");
    for attempt in attempts {
        let frame = attempt
            .frame
            .map_or_else(|| "exhausted".into(), |n| n.to_string());
        writeln!(rows, "{}\t{frame}\t{}", attempt.step, attempt.words)?;
    }
    Ok((summary, rows))
}

#[cfg(test)]
mod tests;
