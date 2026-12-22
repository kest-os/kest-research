//! Simulate the kernel for longer than the suite does, and prove that known
//! mistakes would be caught.
//!
//! Each mistake is made in a private copy under `target`, one at a time. The
//! host tests of the copy must then fail for a stated reason. A test suite
//! that passes on a broken kernel says nothing about a working one.

use crate::{Result, cargo, execute, test};
use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

/// Private copies that are built and tested at the same time.
const WORKERS: usize = 4;

/// One deliberate mistake.
struct Mistake {
    what: &'static str,
    file: &'static str,
    from: &'static str,
    to: &'static str,
}

const MISTAKES: &[Mistake] = &[
    Mistake {
        what: "leave a removed mapping in a CPU's memory",
        file: "spaces.rs",
        from: "        self.quiesce();\n        let root = self.slots.space(space).root;",
        to: "        let root = self.slots.space(space).root;",
    },
    Mistake {
        what: "free page tables that a CPU still uses",
        file: "spaces.rs",
        from: "        self.quiesce();\n        let mut freed = 0;",
        to: "        let mut freed = 0;",
    },
    Mistake {
        what: "reuse a context while another CPU saves registers there",
        file: "schedule.rs",
        from: "if cpu != self.cpu {",
        to: "if false {",
    },
    Mistake {
        what: "hand out a frame with its old contents",
        file: "budgets.rs",
        from: "        self.hardware.clear(frame);\n        frame",
        to: "        frame",
    },
    Mistake {
        what: "accept a handle that belongs to another space",
        file: "handles.rs",
        from: "if handle.space == space && self.handle_value(index) == value",
        to: "if self.handle_value(index) == value",
    },
    Mistake {
        what: "accept a handle whose slot was used again",
        file: "handles.rs",
        from: "if handle.space == space && self.handle_value(index) == value",
        to: "if handle.space == space",
    },
    Mistake {
        what: "let a budget exceed its frames",
        file: "budgets.rs",
        from: "if frames > budget.frame_limit - budget.frames\n            || objects",
        to: "if objects",
    },
    Mistake {
        what: "forget to refund an object",
        file: "budgets.rs",
        from: "            self.refund(budget, 0, 1);\n            self.retire(budget);",
        to: "            self.retire(budget);",
    },
    Mistake {
        what: "let any program answer a call",
        file: "channels.rs",
        from: "if thread.state == State::Awaiting(space))",
        to: "if matches!(thread.state, State::Awaiting(_)))",
    },
    Mistake {
        what: "accept an old reply token",
        file: "channels.rs",
        from: "                && slots::pack(caller, slot.sequence) == token",
        to: "",
    },
    Mistake {
        what: "return to an address that faults in the kernel",
        file: "channels.rs",
        from: "if words[0] == 0 || !returns {",
        to: "if words[0] == 0 {",
    },
    Mistake {
        what: "say that a taken call was never delivered",
        file: "channels.rs",
        from: "self.complete(index, Err(Error::Lost));",
        to: "self.complete(index, Err(Error::Gone));",
    },
    Mistake {
        what: "drop signals that arrive together",
        file: "channels.rs",
        from: ".signals |= bits;",
        to: ".signals = bits;",
    },
    Mistake {
        what: "leave an interrupt line open before its driver is ready",
        file: "channels.rs",
        from: "self.hardware.enable_line(line, false);",
        to: "",
    },
    Mistake {
        what: "map writable code",
        file: "spaces.rs",
        from: "|| execute && (write || device)",
        to: "|| execute && device",
    },
    Mistake {
        what: "let one program change code that another one runs",
        file: "spaces.rs",
        from: "if write && executable > 0 || execute && writable > 0 {",
        to: "if false {",
    },
    Mistake {
        what: "copy into code that another program runs",
        file: "spaces.rs",
        from: "if target.executable > 0 {",
        to: "if false {",
    },
    Mistake {
        what: "copy past the end of an object",
        file: "spaces.rs",
        from: "            || !inside(source, from_offset)\n",
        to: "",
    },
    Mistake {
        what: "let a CPU sleep while threads wait",
        file: "schedule.rs",
        from: "        } else if self.ring.first != NONE {\n            self.share();\n        }\n",
        to: "        }\n",
    },
    Mistake {
        what: "forget the thread that waits for this CPU",
        file: "schedule.rs",
        from: "deadline = deadline.min(self.cpus[cpu].patience);",
        to: "",
    },
    Mistake {
        what: "map past the end of an object",
        file: "spaces.rs",
        from: "|| offset.checked_add(pages).is_none_or(|end| end > available)",
        to: "",
    },
    Mistake {
        what: "map into the kernel's half",
        file: "spaces.rs",
        from: "|| address.checked_add(bytes).is_none_or(|end| end > USER_END)",
        to: "",
    },
    Mistake {
        what: "add a right while duplicating a handle",
        file: "calls.rs",
        from: "                    || b & !handle.rights != 0\n",
        to: "",
    },
    Mistake {
        what: "change the badge on a handle",
        file: "calls.rs",
        from: "                    || changes_badge\n",
        to: "",
    },
    Mistake {
        what: "skip the check for a needed right",
        file: "calls.rs",
        from: "if handle.rights & needed != needed {",
        to: "if false {",
    },
    Mistake {
        what: "give a driver RAM as a device",
        file: "calls.rs",
        from: "|| !self.hardware.is_device(first, c)",
        to: "",
    },
    Mistake {
        what: "act on the call of a foreign program",
        file: "calls.rs",
        from: "if self.slots.space(self.slots.thread(index).space).foreign {",
        to: "if false {",
    },
    Mistake {
        what: "show the registers of a thread that made a call",
        file: "channels.rs",
        from: "        if self.slots.thread(thread).outgoing.stopped() {\n            Ok(thread)",
        to: "        if true {\n            Ok(thread)",
    },
    Mistake {
        what: "let a supervisor set flags that belong to the kernel",
        file: "registers.rs",
        from: "FLAGS => value & FREE_FLAGS | INITIAL_FLAGS,",
        to: "FLAGS => value,",
    },
    Mistake {
        what: "load vector control bits that the CPU refuses",
        file: "registers.rs",
        from: "value & valid & 0xffff | known << 32",
        to: "value & 0xffff | known << 32",
    },
    Mistake {
        what: "write registers past the end of a memory object",
        file: "registers.rs",
        from: "end > self.slots.memory(memory).pages * PAGE_SIZE",
        to: "offset > self.slots.memory(memory).pages * PAGE_SIZE",
    },
    Mistake {
        what: "wake a sleeper before its deadline",
        file: "schedule.rs",
        from: "        self.first_deadline() <= now",
        to: "        self.first_deadline() <= now + 1",
    },
    Mistake {
        what: "let two programs that talk keep the CPU",
        file: "schedule.rs",
        from: "                if !state.lent {\n                    self.begin_turn(budget, now);",
        to: "                if state.lent {\n                    self.cpus[cpu].turn_end = now + TURN;",
    },
    Mistake {
        what: "start an interrupted turn from its beginning",
        file: "schedule.rs",
        from: "        cpu.turn_end = now + left;",
        to: "        cpu.turn_end = now + TURN;",
    },
    Mistake {
        what: "let an interrupt give a budget more than its turn",
        file: "schedule.rs",
        from: "self.enqueue(index, self.time_left(budget) > 0);",
        to: "self.enqueue(index, true);",
    },
    Mistake {
        what: "give every interrupted thread a new turn",
        file: "schedule.rs",
        from: "            budget.left = budget.left.min(left);",
        to: "",
    },
    Mistake {
        what: "take the rest of a turn from a budget's other threads",
        file: "schedule.rs",
        from: "if budget.left > 0 && budget.runnable.first != NONE {",
        to: "if false {",
    },
    Mistake {
        what: "let a client spend the turn of its server",
        file: "schedule.rs",
        from: ".lent = self.slots.resolve(turn) != Some(own);",
        to: ".lent = true;",
    },
    Mistake {
        what: "favour a budget with many threads",
        file: "schedule.rs",
        from: "            self.slots.unlink(&mut ring, Role::Queue, budget);\n            self.slots.push_back(&mut ring, Role::Queue, budget);",
        to: "",
    },
    Mistake {
        what: "favour a budget whose threads wake each other",
        file: "schedule.rs",
        from: "    fn begin_turn(&mut self, budget: Index, now: u64) {\n        self.go_last(budget);",
        to: "    fn begin_turn(&mut self, budget: Index, now: u64) {",
    },
    Mistake {
        what: "run a thread on two CPUs",
        file: "schedule.rs",
        from: "                self.dequeue(index);\n                if !state.lent {",
        to: "                if !state.lent {",
    },
    Mistake {
        what: "keep a program alive because it knows itself",
        file: "handles.rs",
        from: "Node::Space(_) => holder != object,",
        to: "Node::Space(_) => true,",
    },
];

pub fn run() -> Result<()> {
    let seed = env::var("KEST_SEED").map_or(Ok(1), |text| text.parse::<u64>())?;
    println!("Replay with KEST_SEED={seed} cargo xtask stress");
    test::run(None, None, None)?;

    println!("\nsimulate  from seed {seed}");
    let simulate = |directory: &Path| {
        let mut command = cargo();
        command
            .current_dir(directory)
            .args(["test", "--quiet", "--package", "kest-kernel-core"]);
        command
    };
    let root = env::current_dir()?;
    let mut longer = simulate(&root);
    longer.arg("random").env("KEST_SEED", seed.to_string());
    execute(longer.env("KEST_EVENTS", "250000"))?;

    println!("\nmistakes  each must fail the host tests");
    let scratch = root
        .join("target/kest")
        .join(format!("stress-{}", std::process::id()));
    let next = AtomicUsize::new(0);
    let missed = Mutex::new(Vec::new());
    thread::scope(|scope| -> Result<()> {
        let workers: Vec<_> = (0..WORKERS)
            .map(|worker| {
                let (scratch, root) = (&scratch, &root);
                let (next, missed) = (&next, &missed);
                scope.spawn(move || -> Result<()> {
                    let copy = scratch.join(worker.to_string());
                    fs::create_dir_all(&copy)?;
                    test::copy_sources(root, &copy)?;
                    while let Some(mistake) = MISTAKES.get(next.fetch_add(1, Ordering::Relaxed)) {
                        match mistake.caught(&copy, simulate(&copy))? {
                            Some(test) => println!("  caught  {:<54} {test}", mistake.what),
                            None => {
                                println!("  MISSED  {}", mistake.what);
                                missed.lock().unwrap().push(mistake.what);
                            }
                        }
                    }
                    Ok(())
                })
            })
            .collect();
        workers
            .into_iter()
            .try_for_each(|worker| worker.join().expect("a worker does not panic"))
    })?;
    fs::remove_dir_all(scratch)?;
    let missed = missed.into_inner().unwrap();
    if missed.is_empty() {
        Ok(())
    } else {
        Err(format!("nothing noticed these mistakes: {}", missed.join(", ")).into())
    }
}

impl Mistake {
    /// Make this mistake in a private copy, run its tests and undo it.
    /// Returns the test that failed, or `None` if all of them passed.
    fn caught(&self, copy: &Path, mut tests: Command) -> Result<Option<String>> {
        let path = copy.join("kernel/core/src/kernel").join(self.file);
        let source = fs::read_to_string(&path)?;
        let changed = mutate(&source, self.from, self.to)
            .ok_or_else(|| format!("expected one place to {}", self.what))?;
        fs::write(&path, changed)?;
        let output = tests.output()?;
        fs::write(&path, source)?;
        let text = String::from_utf8_lossy(&output.stdout);
        let reason = text.lines().find(|line| line.contains(" panicked at "));
        match (output.status.success(), reason) {
            (true, _) => Ok(None),
            (false, Some(reason)) => {
                let test = reason.split('\'').nth(1).unwrap_or(reason);
                Ok(Some(test.into()))
            }
            // A copy that does not compile or that crashes proves nothing.
            (false, None) => Err(format!(
                "could not {}: {}",
                self.what,
                String::from_utf8_lossy(&output.stderr)
            )
            .into()),
        }
    }
}

/// Replace the one place that matches `from`. Indentation may differ.
fn mutate(source: &str, from: &str, to: &str) -> Option<String> {
    let mut lines = from.split_inclusive('\n');
    let first = lines.next()?;
    let mut sites = source.match_indices(first).filter_map(|(start, _)| {
        let mut rest = &source[start + first.len()..];
        for line in lines.clone() {
            let indent = [' ', '\t'];
            rest = rest
                .trim_start_matches(indent)
                .strip_prefix(line.trim_start_matches(indent))?;
        }
        Some(start..source.len() - rest.len())
    });
    let site = sites.next()?;
    if sites.next().is_some() || from == to || &source[site.clone()] == to {
        return None;
    }
    let mut changed = source.to_owned();
    changed.replace_range(site, to);
    Some(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mistake_ignores_indentation_but_needs_exactly_one_place() {
        let (from, to) = ("a();\n    b();", "b();");
        assert_eq!(
            mutate("  a();\n\tb();\n  c();\n", from, to).unwrap(),
            "  b();\n  c();\n"
        );
        assert!(mutate("a();\n  b();\na();\n  b();", from, to).is_none());
        assert!(mutate("a();\n  c();", from, to).is_none());
        assert!(mutate(from, from, from).is_none());
    }

    #[test]
    fn every_mistake_still_has_its_place_in_the_kernel() {
        let kernel = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../kernel/core/src/kernel");
        for mistake in MISTAKES {
            let source = fs::read_to_string(kernel.join(mistake.file)).unwrap();
            assert!(
                mutate(&source, mistake.from, mistake.to).is_some(),
                "cannot {}",
                mistake.what
            );
        }
    }
}
