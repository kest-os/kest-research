//! Keep the model independent of the bitmap and search order. A handle
//! names an owner. Its frame may differ between two valid runs.
use super::{Attempt, Extent, Release, Result, Search, Take, Trace};
use kest_kernel_core::frames::{Frame, Pool, Storage};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Debug)]
pub(super) struct Disagreement {
    pub order: Search,
    pub phase: &'static str,
    pub step: usize,
    pub reason: &'static str,
}

impl fmt::Display for Disagreement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} {} step {}: {}",
            self.order, self.phase, self.step, self.reason
        )
    }
}

impl std::error::Error for Disagreement {}

pub(super) fn claim(
    extents: &[Extent],
    free: &mut BTreeSet<u64>,
    frame: Option<u64>,
    cleared: Option<u64>,
) -> std::result::Result<(), &'static str> {
    match (frame, cleared) {
        (None, Some(_)) => Err("cleared on exhaustion"),
        (None, None) if !free.is_empty() => Err("premature exhaustion"),
        (None, None) => Ok(()),
        (Some(_), None) => Err("frame was not cleared"),
        (Some(n), Some(other)) if n != other => Err("cleared a different frame"),
        (Some(n), _) if free.remove(&n) => Ok(()),
        (Some(n), _) if extents.iter().any(|e| (e.first..e.end).contains(&n)) => {
            Err("frame already held")
        }
        _ => Err("frame outside the inventory"),
    }
}

impl Trace {
    pub(super) fn replay(&self, order: Search) -> Result<Vec<Attempt>> {
        self.replay_with(order, |_| ())
    }

    pub(super) fn replay_with(
        &self,
        order: Search,
        mut record: impl FnMut(Option<u64>),
    ) -> Result<Vec<Attempt>> {
        let mut storage = Storage::new();
        let mut pool = Pool::new(&mut storage, &self.extents)
            .map_err(|error| format!("invalid extents: {error:?}"))?;
        let mut free: BTreeSet<_> = self.extents.iter().flat_map(|e| e.first..e.end).collect();
        let mut held = BTreeMap::new();
        let mut attempts = Vec::new();
        for (phase, requests) in [("setup", &self.setup), ("measured", &self.requests)] {
            for (index, &request) in requests.iter().enumerate() {
                let step = index + 1;
                let mismatch = |reason| Disagreement {
                    order,
                    phase,
                    step,
                    reason,
                };
                match request {
                    Take(id) => {
                        if held.contains_key(&id) {
                            return Err(
                                format!("{phase} step {step}: handle {id} already in use").into()
                            );
                        }
                        let mut cleared = None;
                        let (result, words) = pool.allocate_counted(order, |n| cleared = Some(n));
                        let frame = result.as_ref().ok().map(Frame::number);
                        claim(&self.extents, &mut free, frame, cleared).map_err(mismatch)?;
                        record(frame);
                        if phase == "measured" {
                            attempts.push(Attempt { step, frame, words });
                        }
                        if let Ok(token) = result {
                            held.insert(id, token);
                        }
                    }
                    Release(id) => {
                        let frame = held
                            .remove(&id)
                            .ok_or_else(|| format!("{phase} step {step}: unknown handle {id}"))?;
                        if !free.insert(frame.number()) {
                            return Err(mismatch("returned a free frame").into());
                        }
                        pool.release(frame);
                    }
                }
                if pool.free() as usize != free.len() || pool.allocated() as usize != held.len() {
                    return Err(mismatch("ownership counts disagree").into());
                }
            }
        }
        for frame in held.into_values() {
            pool.release(frame);
        }
        if !pool.is_full() {
            return Err(Disagreement {
                order,
                phase: "measured",
                step: self.requests.len(),
                reason: "cleanup did not restore the pool",
            }
            .into());
        }
        Ok(attempts)
    }
}
