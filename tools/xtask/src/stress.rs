//! Run longer simulations and check that tests catch known mistakes.
//!
//! Apply each mistake to a private copy under `target`. The expected test
//! must fail for the specified reason. An unrelated failure proves nothing.
//!
//! Kernel mistakes live here. Each file in `user/*/mistakes` describes one
//! change to a component. The file name identifies the mistake.
//!
//! ```text
//! # Lines beginning with a hash are comments.
//! promise CONTRACT: PROMISE   Exact promise the change should break
//! scenario NAME               Unique part of the scenario name
//! file PATH                   Path from the repository root
//! - TEXT                      Text to replace, which must occur exactly once
//! + TEXT                      Replacement (omit this line to delete)
//! ```
//!
//! For a host test, replace `promise` and `scenario` with `test NAME` using
//! the full test name. Consecutive `-` or `+` lines form a block. Only its
//! first line can start mid-line. Indentation on later lines is ignored.

use crate::{Result, cargo, execute, test};
use std::env;
use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

/// Private copies that are built and tested at the same time.
const WORKERS: usize = 4;

/// One deliberate mistake.
#[derive(Clone, Copy)]
struct Mistake<'a> {
    what: &'a str,
    file: &'a str,
    from: &'a str,
    to: &'a str,
}

/// Where the files of [`MISTAKES`] are.
const KERNEL: &str = "kernel/core/src/kernel";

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
        what: "forget the time of a budget that ended",
        file: "budgets.rs",
        from: "                self.slots.budget_mut(parent).cpu_time += cpu_time;\n",
        to: "",
    },
    Mistake {
        what: "forget the time of a thread that another CPU ends",
        file: "schedule.rs",
        from: "                self.charge_time(cpu);\n",
        to: "",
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
        what: "let signals hold up a caller",
        file: "channels.rs",
        from: "signals != 0 && !(signalled && callers.first != NONE);",
        to: "signals != 0;",
    },
    Mistake {
        what: "let callers hold up a signal",
        file: "channels.rs",
        from: "signals != 0 && !(signalled && callers.first != NONE);",
        to: "signals != 0 && callers.first == NONE;",
    },
    Mistake {
        what: "leave an interrupt line open before its driver is ready",
        file: "channels.rs",
        from: "self.hardware.enable_line(line, false);",
        to: "",
    },
    Mistake {
        what: "clear a large object while every other CPU waits",
        file: "spaces.rs",
        from: "        let end = pages.min(ready + STEP);",
        to: "        let end = pages;",
    },
    Mistake {
        what: "clear two steps before others get the kernel",
        file: "spaces.rs",
        from: "        self.slots.thread_mut(thread).making = self.slots.reference(memory);",
        to: "        self.slots.thread_mut(thread).making = self.slots.reference(memory);\n        self.grow(memory);",
    },
    Mistake {
        what: "leave memory behind that nobody finished",
        file: "schedule.rs",
        from: "        if let Some(memory) = self.slots.resolve(making) {",
        to: "        if false && let Some(memory) = self.slots.resolve(making) {",
    },
    Mistake {
        what: "return memory before it is complete",
        file: "spaces.rs",
        from: "            Some(memory) if self.grow(memory) => return true,",
        to: "            Some(memory) if self.grow(memory) && false => return true,",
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
        what: "let a CPU sleep while another makes memory",
        file: "schedule.rs",
        from: "        } else if self.ring.first != NONE {\n            self.share();",
        to: "        } else if self.ring.first != NONE && !self.is_making(chosen) {\n            self.share();",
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
        what: "let a program end what it only borrowed",
        file: "calls.rs",
        from: "if handle.rights & rights::DESTROY == 0 {",
        to: "if false {",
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
        from: "                if !state.lent {\n                    self.begin_turn(budget, SLICE, now);",
        to: "                if state.lent {\n                    self.cpus[cpu].slice_end = now + SLICE;",
    },
    Mistake {
        what: "start an interrupted turn from its beginning",
        file: "schedule.rs",
        from: "        cpu.turn_end = now + left;",
        to: "        cpu.turn_end = now + SLICE;",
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
        what: "give a budget without a share turns of its own",
        file: "calls.rs",
        from: "                if d > 0 {\n                    self.slots.budget_mut(parent).given += d;",
        to: "                if d == 0 {\n                    self.slots.budget_mut(object).share = 1;\n                    self.slots.budget_mut(object).runs_on = object;\n                }\n                if d > 0 {\n                    self.slots.budget_mut(parent).given += d;",
    },
    Mistake {
        what: "let a budget give away its whole share",
        file: "calls.rs",
        from: "if d > 0 && d >= share - given {",
        to: "if d > 0 && d > share - given {",
    },
    Mistake {
        what: "forget to return a share",
        file: "schedule.rs",
        from: "        budget.given -= share;\n",
        to: "",
    },
    Mistake {
        what: "let a thread keep a turn from the others on it",
        file: "schedule.rs",
        from: "        cpu.slice_end = now + left.min(slice);",
        to: "        cpu.slice_end = now + left;",
    },
    Mistake {
        what: "begin a new slice after an interrupt",
        file: "schedule.rs",
        from: "(turn, slice_end - now);",
        to: "(turn, SLICE);",
    },
    Mistake {
        what: "let a thread keep its place without a turn",
        file: "schedule.rs",
        from: "                && (turn == budget || self.time_left(turn) > 0)\n",
        to: "",
    },
    Mistake {
        what: "take a long turn from the server that it was lent to",
        file: "schedule.rs",
        from: "self.is_on_turn(lender));",
        to: "lender == budget && self.is_on_turn(lender));",
    },
    Mistake {
        what: "let one server keep a turn from the others on it",
        file: "schedule.rs",
        from: "while next != NONE && self.goes_on_with(next, lender) {",
        to: "while next == lender {",
    },
    Mistake {
        what: "let a client take turns from its server",
        file: "schedule.rs",
        from: "            if self.time_left(budget) == 0 {\n                self.go_last(budget);\n            }\n",
        to: "            self.go_last(budget);\n",
    },
    Mistake {
        what: "forget the time that a budget had once it ends",
        file: "schedule.rs",
        from: "        (budget.lap, budget.left) = (lap, left);\n    }\n\n    /// Whether a budget has begun",
        to: "        let _ = (lap, left);\n    }\n\n    /// Whether a budget has begun",
    },
    Mistake {
        what: "go on with a turn after its budget has ended",
        file: "schedule.rs",
        from: "                self.slots.resolve(turn)\n            };",
        to: "                self.slots.resolve(turn).or(Some(budget))\n            };",
    },
    Mistake {
        what: "favour a budget whose threads wake each other",
        file: "schedule.rs",
        from: "    fn begin_turn(&mut self, budget: Index, slice: u64, now: u64) {\n        self.go_last(budget);",
        to: "    fn begin_turn(&mut self, budget: Index, slice: u64, now: u64) {",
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

/// A mistake in a provider and the promise that it breaks.
#[derive(Debug, Default)]
struct Broken {
    what: String,
    /// From the root of the repository.
    file: String,
    from: String,
    to: String,
    scenario: String,
    promise: String,
    /// The host test that must fail, instead of a promise in a scenario.
    test: String,
}

/// The mistakes that components bring along, one in each file.
fn beside_providers(root: &Path) -> Result<Vec<Broken>> {
    let mut all = Vec::new();
    for component in fs::read_dir(root.join("user"))? {
        let Ok(files) = fs::read_dir(component?.path().join("mistakes")) else {
            continue;
        };
        for file in files {
            let path = file?.path();
            let name = path.file_stem().and_then(|name| name.to_str());
            let broken = parse(name.unwrap_or_default(), &fs::read_to_string(&path)?);
            all.push(broken.map_err(|reason| format!("{}: {reason}", path.display()))?);
        }
    }
    all.sort_by(|a, b| a.what.cmp(&b.what));
    Ok(all)
}

fn parse(name: &str, text: &str) -> std::result::Result<Broken, String> {
    let mut broken = Broken {
        what: name.replace('-', " "),
        ..Broken::default()
    };
    let mut lines = [Vec::new(), Vec::new()];
    for (index, line) in text.lines().enumerate() {
        if line.starts_with('#') {
            continue;
        }
        let bad = |reason: &str| format!("line {}: {reason} in `{line}`", index + 1);
        let (key, value) = line.split_once(' ').ok_or_else(|| bad("missing value"))?;
        let once = match key {
            "promise" => &mut broken.promise,
            "scenario" => &mut broken.scenario,
            "test" => &mut broken.test,
            "file" => &mut broken.file,
            "-" | "+" => {
                lines[usize::from(key == "+")].push(value);
                continue;
            }
            _ => return Err(bad("unknown directive")),
        };
        if !once.is_empty() {
            return Err(bad("duplicate directive"));
        }
        *once = value.into();
    }
    [broken.from, broken.to] = lines.map(|lines| lines.join("\n"));
    let Broken {
        file,
        from,
        scenario,
        promise,
        test,
        ..
    } = &broken;
    let proof = match test.is_empty() {
        true => !scenario.is_empty() && !promise.is_empty(),
        false => scenario.is_empty() && promise.is_empty(),
    };
    if !proof || file.is_empty() || from.is_empty() {
        return Err("specify `file` and a line to replace with `-`. Choose either `test` or both `scenario` and `promise`".into());
    }
    Ok(broken)
}

pub fn run() -> Result<()> {
    let seed = env::var("KEST_SEED").map_or(Ok(1), |text| text.parse::<u64>())?;
    println!("Replay with KEST_SEED={seed} cargo xtask stress");
    test::run(None, None, None)?;

    println!("\nsimulate  from seed {seed}");
    let mut longer = simulate(&env::current_dir()?);
    longer.arg("random").env("KEST_SEED", seed.to_string());
    execute(longer.env("KEST_EVENTS", "250000"))?;
    println!();
    mistakes("")
}

/// The host tests of the kernel in a checkout.
fn simulate(directory: &Path) -> Command {
    let mut command = cargo();
    command
        .current_dir(directory)
        .args(["test", "--quiet", "--package", "kest-kernel-core"]);
    command
}

/// Make each mistake whose file or description contains `filter`.
pub fn mistakes(filter: &str) -> Result<()> {
    println!("mistakes  each change must fail its expected test");
    let root = env::current_dir()?;
    let scratch = root
        .join("target/kest")
        .join(format!("stress-{}", std::process::id()));
    let next = AtomicUsize::new(0);
    let missed = Mutex::new(Vec::new());
    let providers = beside_providers(&root)?;
    let kernel = MISTAKES.iter().map(|&mistake| (mistake, None));
    let all: Vec<_> = kernel
        .chain(
            providers
                .iter()
                .map(|broken| (broken.mistake(), Some(broken))),
        )
        .filter(|(mistake, _)| mistake.what.contains(filter) || mistake.file.contains(filter))
        .collect();
    if all.is_empty() {
        return Err(format!("no mistake matches `{filter}`").into());
    }
    thread::scope(|scope| -> Result<()> {
        let workers: Vec<_> = (0..WORKERS)
            .map(|worker| {
                let (scratch, root) = (&scratch, &root);
                let (next, missed, all) = (&next, &missed, &all);
                scope.spawn(move || -> Result<()> {
                    let copy = scratch.join(worker.to_string());
                    fs::create_dir_all(&copy)?;
                    test::copy_sources(root, &copy)?;
                    while let Some((mistake, broken)) =
                        all.get(next.fetch_add(1, Ordering::Relaxed))
                    {
                        let caught = match broken {
                            Some(broken) => mistake.make(&copy, || broken.caught(&copy))?,
                            None => {
                                let kernel = copy.join(KERNEL);
                                mistake.make(&kernel, || mistake.caught(simulate(&copy)))?
                            }
                        };
                        match caught {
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
            .try_for_each(|worker| worker.join().expect("stress test worker panicked"))
    })?;
    fs::remove_dir_all(scratch)?;
    let missed = missed.into_inner().unwrap();
    if missed.is_empty() {
        Ok(())
    } else {
        Err(format!("nothing noticed these mistakes: {}", missed.join(", ")).into())
    }
}

impl Mistake<'_> {
    /// Make this mistake in a copy of its file, run a test and undo it.
    fn make<T>(&self, directory: &Path, test: impl FnOnce() -> Result<T>) -> Result<T> {
        let path = directory.join(self.file);
        let source = fs::read_to_string(&path)?;
        let changed = mutate(&source, self.from, self.to)
            .ok_or_else(|| format!("expected one place to {}", self.what))?;
        fs::write(&path, changed)?;
        let result = test();
        fs::write(&path, source)?;
        result
    }

    /// The host test that failed, or `None` if all of them passed.
    fn caught(&self, mut tests: Command) -> Result<Option<String>> {
        let output = tests.output()?;
        let text = String::from_utf8_lossy(&output.stdout);
        let reason = text.lines().find(|line| line.contains(" panicked at "));
        match (output.status.success(), reason) {
            (true, _) => Ok(None),
            (false, Some(reason)) => {
                let test = reason.split('\'').nth(1).unwrap_or(reason);
                Ok(Some(test.into()))
            }
            // A copy that does not compile or that crashes proves nothing.
            (false, None) => Err(self.failed(&output)),
        }
    }

    fn failed(&self, output: &Output) -> Box<dyn Error + Send + Sync> {
        let [out, err] = [&output.stdout, &output.stderr].map(|text| String::from_utf8_lossy(text));
        format!("could not {}: {out}{err}", self.what).into()
    }
}

impl Broken {
    fn mistake(&self) -> Mistake<'_> {
        Mistake {
            what: &self.what,
            file: &self.file,
            from: &self.from,
            to: &self.to,
        }
    }

    /// The promise that did not hold or the test that failed, or `None` if the
    /// component passed. It must be the expected one.
    fn caught(&self, copy: &Path) -> Result<Option<String>> {
        if !self.test.is_empty() {
            let (component, _) = self.file.split_once("/src/").unwrap_or_default();
            let mut test = cargo();
            test.current_dir(copy).args(["test", "--quiet", "--lib"]);
            test.args(["--manifest-path", &format!("{component}/Cargo.toml")]);
            test.args([&self.test, "--", "--exact"]);
            return self.mistake().caught(test);
        }
        let mut test = cargo();
        test.current_dir(copy)
            .args(["xtask", "test", "guest", &self.scenario]);
        let output = test.output()?;
        let text = String::from_utf8_lossy(&output.stdout);
        if output.status.success() {
            Ok(None)
        } else if text.lines().any(|line| fails(line, &self.promise)) {
            Ok(Some(self.promise.clone()))
        } else {
            Err(self.mistake().failed(&output))
        }
    }
}

/// Whether a line in the log of a scenario says that a promise did not hold.
fn fails(line: &str, promise: &str) -> bool {
    line.split_once("check ")
        .and_then(|(_, check)| check.strip_prefix(promise))
        .is_some_and(|rest| rest.starts_with(": ") || rest.starts_with(" failed: "))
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
    fn only_the_named_promise_counts() {
        for line in ["| check a b: why (seed 1)", "| check a b failed: why"] {
            assert!(fails(line, "a b"));
        }
        for line in [
            "| check a b ok",
            "| check a b c: why",
            "| check a b c failed: a b: x",
        ] {
            assert!(!fails(line, "a b"), "{line}");
        }
    }

    fn all_have_their_place<'a>(directory: &str, mistakes: impl Iterator<Item = &'a Mistake<'a>>) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for mistake in mistakes {
            let path = root.join(directory).join(mistake.file);
            let source = fs::read_to_string(path).unwrap();
            assert!(
                mutate(&source, mistake.from, mistake.to).is_some(),
                "cannot {}",
                mistake.what
            );
        }
    }

    #[test]
    fn every_mistake_still_has_its_place_in_the_kernel() {
        all_have_their_place(KERNEL, MISTAKES.iter());
    }

    #[test]
    fn every_mistake_still_has_its_place_in_a_provider() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let providers = beside_providers(&root).unwrap();
        assert!(!providers.is_empty());
        let mistakes: Vec<_> = providers.iter().map(Broken::mistake).collect();
        all_have_their_place("", mistakes.iter());
    }

    #[test]
    fn a_mistake_error_identifies_the_offending_line() {
        for (line, reason) in [
            ("scene s", "unknown directive"),
            ("file other.rs", "duplicate directive"),
            ("test", "missing value"),
        ] {
            let text = format!("# example\nfile f.rs\n{line}");
            assert_eq!(
                parse("example", &text).err().unwrap(),
                format!("line 3: {reason} in `{line}`")
            );
        }
    }

    #[test]
    fn a_file_describes_one_mistake() {
        let text = "# why\npromise a: b c\nscenario s\nfile f.rs\n- x();\n- y();\n+ z();\n";
        let broken = parse("forget-x", text).unwrap();
        assert_eq!(
            [
                &broken.what,
                &broken.promise,
                &broken.scenario,
                &broken.file
            ],
            ["forget x", "a: b c", "s", "f.rs"]
        );
        assert_eq!([&broken.from, &broken.to], ["x();\ny();", "z();"]);
        assert_eq!(parse("x", &text.replace("+ z();\n", "")).unwrap().to, "");
        let tested = text.replace("promise a: b c\nscenario s", "test a::b");
        assert_eq!(parse("x", &tested).unwrap().test, "a::b");
        for bad in [
            text.replace("promise a: b c\n", ""),
            text.replace("- x();\n- y();\n", ""),
            text.replace("file f.rs", "file f.rs\nfile g.rs"),
            text.replace("scenario", "scene"),
            text.replace("+ z();", "z"),
            format!("{text}test a::b\n"),
            text.replace("promise a: b c", "test a::b"),
        ] {
            assert!(parse("x", &bad).is_err(), "{bad}");
        }
    }
}
