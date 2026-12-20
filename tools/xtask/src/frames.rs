//! Replay logical requests against the frame pool on the host.
use crate::{Result, build};
use kest_kernel_core::frames::{Pool, Storage};
use kest_kernel_core::inventory::{Extent, MAX_EXTENTS, PAGE_SIZE, RAM_BYTES};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs;
use std::path::Path;

/// The handle identifies an allocation, independent of the frame it gets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Request {
    Take(usize),
    Release(usize),
}
use Request::{Release, Take};

struct Trace {
    extents: Vec<Extent>,
    setup: Vec<Request>,
    requests: Vec<Request>,
}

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

    fn replay(&self) -> Result<Vec<Attempt>> {
        let mut storage = Storage::new();
        let mut pool = Pool::new(&mut storage, &self.extents)
            .map_err(|error| format!("invalid extents: {error:?}"))?;
        let mut held = BTreeMap::new();
        let mut attempts = Vec::new();
        for (index, request) in self.setup.iter().chain(&self.requests).enumerate() {
            match *request {
                Take(id) => {
                    if held.contains_key(&id) {
                        return Err(format!("handle {id} already in use").into());
                    }
                    let (result, words) = pool.allocate_counted(|_| ());
                    if index >= self.setup.len() {
                        attempts.push(Attempt {
                            step: index - self.setup.len() + 1,
                            frame: result.as_ref().ok().map(|f| f.number()),
                            words,
                        });
                    }
                    if let Ok(frame) = result {
                        held.insert(id, frame);
                    }
                }
                Release(id) => {
                    let frame = held
                        .remove(&id)
                        .ok_or_else(|| format!("unknown handle {id}"))?;
                    pool.release(frame);
                }
            }
        }
        for frame in held.into_values() {
            pool.release(frame);
        }
        if !pool.is_full() {
            return Err("replay did not restore the pool".into());
        }
        Ok(attempts)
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

pub fn run() -> Result<()> {
    let dir = Path::new(build::OUTPUT).join("frames");
    fs::create_dir_all(&dir)?;
    println!("Bitmap words read per allocation attempt (setup excluded)");
    println!("Workload       Attempts   Failed    Total     Mean      Max     Step");
    for (name, trace) in workloads() {
        let attempts = trace.replay()?;
        let (summary, rows) = report(&attempts)?;
        fs::write(dir.join(format!("{name}.trace")), trace.text())?;
        fs::write(dir.join(format!("{name}.tsv")), rows)?;
        println!("{name:<14}{summary}");
    }
    println!("Requests and per-attempt results in {}", dir.display());
    Ok(())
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
