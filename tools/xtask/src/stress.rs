//! Simulate the kernel for longer than the suite does, and prove that known
//! mistakes would be caught.
//!
//! Each mistake is made in a private copy under `target`, one at a time. The
//! tests of the copy must then fail for a stated reason. For the kernel those
//! are its host tests, and for a provider the test of its contract. A test
//! that passes on something broken says nothing about what works.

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
struct Mistake {
    what: &'static str,
    file: &'static str,
    from: &'static str,
    to: &'static str,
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
        what: "let a thread keep its place without a turn",
        file: "schedule.rs",
        from: "            if turn == budget || self.time_left(turn) > 0 {",
        to: "            if true {",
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

/// A mistake in a provider and the promise that it breaks.
struct Broken {
    mistake: Mistake,
    scenario: &'static str,
    promise: &'static str,
}

/// Their files are named from the root of the repository.
const BROKEN: &[Broken] = &[
    Broken {
        mistake: Mistake {
            what: "never flush the disk",
            file: "user/files/src/bin/treefs.rs",
            from: "        done(self.block.flush())",
            to: "        Ok(())",
        },
        scenario: "files-treefs-virtio",
        promise: "files: a store that stops keeps the last sync",
    },
    Broken {
        mistake: Mistake {
            what: "name a new state before it is on the disk",
            file: "user/files/src/treefs.rs",
            from: "        self.disk.flush()?;\n        let root = Root {",
            to: "        let root = Root {",
        },
        scenario: "files-treefs-virtio",
        promise: "files: an interrupted sync leaves one whole state",
    },
    Broken {
        mistake: Mistake {
            what: "take over a disk that holds something else",
            file: "user/files/src/treefs.rs",
            from: "None if !volume.is_blank()? => return",
            to: "None if !volume.is_blank()? && false => return",
        },
        scenario: "files-treefs-virtio",
        promise: "files: a disk that holds something else is left alone",
    },
    Broken {
        mistake: Mistake {
            what: "use the number of a file again",
            file: "user/files/src/treefs.rs",
            from: "        self.numbered += 1;",
            to: "        self.numbered = 1;",
        },
        scenario: "files-treefs-virtio",
        promise: "files: a listing names every file once",
    },
    Broken {
        mistake: Mistake {
            what: "fill a disk so full that a sync does not fit",
            file: "user/files/src/treefs.rs",
            from: "self.room(needed, FOR_SYNC + FOR_SHRINKING)",
            to: "self.room(needed, 0)",
        },
        scenario: "files-treefs-virtio",
        promise: "files: a full store loses nothing",
    },
    Broken {
        mistake: Mistake {
            what: "show old bytes behind the end of a file",
            file: "user/files/src/treefs.rs",
            from: "                bytes.fill(0);\n",
            to: "",
        },
        scenario: "files-treefs-virtio",
        promise: "files: a file holds what was written last",
    },
    Broken {
        mistake: Mistake {
            what: "report half of a disk",
            file: "user/blocks/src/bin/ramdisk.rs",
            from: "            sectors: self.sectors,",
            to: "            sectors: self.sectors / 2,",
        },
        scenario: "block-ramdisk",
        promise: "block: the description fits the disk",
    },
    Broken {
        mistake: Mistake {
            what: "store the wrong part of a client's memory",
            file: "user/blocks/src/bin/ramdisk.rs",
            from: "memory.get(transfer.offset, &self.contents, at, bytes)",
            to: "memory.get(0, &self.contents, at, bytes)",
        },
        scenario: "block-ramdisk",
        promise: "block: a read returns the last write and nothing else",
    },
    Broken {
        mistake: Mistake {
            what: "fold the second half of a disk onto the first",
            file: "user/kest/src/block.rs",
            from: "    Ok(Transfer {\n        sector,",
            to: "    Ok(Transfer {\n        sector: sector % (disk.sectors / 2),",
        },
        scenario: "block-ramdisk",
        promise: "block: a read returns the last write and nothing else",
    },
    Broken {
        mistake: Mistake {
            what: "accept a sector behind the last",
            file: "user/kest/src/block.rs",
            from: "if last > disk.sectors {",
            to: "if last > disk.sectors + 1 {",
        },
        scenario: "block-ramdisk",
        promise: "block: a request that breaks a rule changes nothing",
    },
    Broken {
        mistake: Mistake {
            what: "write to a read-only disk",
            file: "user/kest/src/block.rs",
            from: "if request == WRITE && disk.read_only {",
            to: "if false {",
        },
        scenario: "block-virtio-read-only",
        promise: "block: a read-only disk is never written",
    },
    Broken {
        mistake: Mistake {
            what: "claim that a disk kept what it did not",
            file: "user/blocks/src/bin/virtio-block.rs",
            from: "        self.request(MAKE_STABLE, 0, 0)",
            to: "        let _ = self.request(MAKE_STABLE, 0, 0);\n        Ok(())",
        },
        scenario: "block-virtio-flush",
        promise: "block: a flush that fails is not hidden",
    },
    Broken {
        mistake: Mistake {
            what: "give a new client the place of another",
            file: "user/kest/src/clients.rs",
            from: ".or_else(free).ok_or(Refusal::Full)?;",
            to: ".or_else(free).unwrap_or(0);",
        },
        scenario: "block-ramdisk",
        promise: "block: there is room for 32 clients",
    },
    Broken {
        mistake: Mistake {
            what: "mix up the memory of two clients",
            file: "user/kest/src/clients.rs",
            from: "if *owner == badge);",
            to: "if *owner == badge || true);",
        },
        scenario: "block-ramdisk",
        promise: "block: a read returns the last write and nothing else",
    },
    Broken {
        mistake: Mistake {
            what: "let threads outlive the program that they ran",
            file: "user/linux/src/process.rs",
            from: "        self.end_threads(Some(index));\n",
            to: "",
        },
        scenario: "linux-processes",
        promise: "a program replaces itself",
    },
];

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
    println!("mistakes  the tests must notice each");
    let root = env::current_dir()?;
    let scratch = root
        .join("target/kest")
        .join(format!("stress-{}", std::process::id()));
    let next = AtomicUsize::new(0);
    let missed = Mutex::new(Vec::new());
    let kernel = MISTAKES.iter().map(|mistake| (mistake, None));
    let providers = BROKEN.iter().map(|broken| (&broken.mistake, Some(broken)));
    let all: Vec<_> = kernel
        .chain(providers)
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
    /// The promise that did not hold, or `None` if the provider passed. It
    /// must be the expected one.
    fn caught(&self, copy: &Path) -> Result<Option<String>> {
        let mut test = cargo();
        test.current_dir(copy)
            .args(["xtask", "test", "guest", self.scenario]);
        let output = test.output()?;
        let text = String::from_utf8_lossy(&output.stdout);
        if output.status.success() {
            Ok(None)
        } else if text.lines().any(|line| fails(line, self.promise)) {
            Ok(Some(self.promise.into()))
        } else {
            Err(self.mistake.failed(&output))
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

    fn all_have_their_place<'a>(directory: &str, mistakes: impl Iterator<Item = &'a Mistake>) {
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
        all_have_their_place("", BROKEN.iter().map(|broken| &broken.mistake));
    }
}
