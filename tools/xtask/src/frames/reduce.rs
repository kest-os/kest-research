//! Delete requests only when replay still fails the same ownership check.
use super::{Release, Request, Result, Search, Take, Trace, replay::Disagreement};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;

pub fn reduce(path: &Path) -> Result<()> {
    let mut trace = Trace::parse(&std::fs::read_to_string(path)?)?;
    let before = trace.len();
    let failure = trace.shorten(disagreement)?;
    eprintln!("{before} requests -> {} requests. {failure}", trace.len());
    io::stdout().write_all(trace.text().as_bytes())?;
    Ok(())
}

pub(super) fn disagreement(trace: &Trace) -> Result<Option<Disagreement>> {
    for order in [Search::Current, Search::Rotating] {
        if let Err(error) = trace.replay(order) {
            return Ok(Some(*error.downcast::<Disagreement>()?));
        }
    }
    Ok(None)
}

impl Trace {
    fn len(&self) -> usize {
        self.setup.len() + self.requests.len()
    }

    // Replay stops at the first disagreement. Check the entire sequence,
    // including the suffix, using capacity alone to predict exhaustion.
    fn origins(&self, capacity: usize) -> Result<(Vec<usize>, usize)> {
        let mut prefix = self.setup.len().min(capacity);
        let mut live = BTreeMap::new();
        let mut origins = Vec::with_capacity(self.len());
        for (i, &request) in self.setup.iter().chain(&self.requests).enumerate() {
            origins.push(match request {
                Take(id) => {
                    if live.contains_key(&id) {
                        return Err(format!("handle {id} already in use").into());
                    }
                    if live.len() < capacity {
                        live.insert(id, i);
                    }
                    i
                }
                Release(id) => {
                    let take = live
                        .remove(&id)
                        .ok_or_else(|| format!("unknown handle {id}"))?;
                    prefix = prefix.min(take);
                    take
                }
            });
        }
        Ok((origins, prefix))
    }

    pub(super) fn shorten(
        &mut self,
        check: impl Fn(&Trace) -> Result<Option<Disagreement>>,
    ) -> Result<Disagreement> {
        let mut failure = check(self)?.ok_or("both searches passed")?;
        // A disagreement implies that the pool already validated the extents.
        let capacity = self
            .extents
            .iter()
            .map(|e| (e.end - e.first) as usize)
            .sum();
        let (mut origins, mut prefix) = self.origins(capacity)?;
        let mut width = self.len().next_power_of_two() / 2;
        while width > 0 {
            let before = self.len();
            // Start at the end so each earlier range keeps its indices.
            for start in (0..before).step_by(width).rev() {
                let removed = start..start + width;
                let mut trial = self.clone();
                let mut index = 0;
                // Removing a take must also remove its matching release,
                // even across the measurement boundary or a reused handle.
                let mut keep = |_: &Request| {
                    let i = index;
                    index += 1;
                    !removed.contains(&i) && !removed.contains(&origins[i])
                };
                trial.setup.retain(&mut keep);
                trial.requests.retain(keep);
                if !trial.has_attempt() {
                    continue;
                }
                if let Ok(next) = trial.origins(capacity)
                    && let Some(other) = check(&trial)?
                    && other.order == failure.order
                    && other.phase == failure.phase
                    && other.reason == failure.reason
                {
                    *self = trial;
                    (origins, prefix) = next;
                    failure = other;
                } else if removed.end <= prefix {
                    // These initial takes all succeeded and are never released.
                    // A different cut of the same width only renames handles.
                    break;
                }
            }
            // A later deletion can make an earlier one possible.
            if width > 1 || self.len() == before {
                width /= 2;
            }
        }
        Ok(failure)
    }
}
