//! Each scenario boots Kest once and checks the result. System scenarios
//! live here. Each file in `user/*/scenarios` defines one component scenario
//! and gives it its name.
//!
//! ```text
//! # Lines beginning with a hash are comments.
//! main PROGRAM [ARGUMENTS]          Run this program in place of the shell
//! service NAME PROGRAM FUNCTION [ARGUMENTS]
//!                                   Add an entry to init's services file
//! device virtio-disk                Attach a device (see qemu.rs)
//! clock counted                     Advance time by instruction count on one CPU
//! expect TEXT                       Match output in the order listed
//! type TEXT                         Type at the next shell prompt
//! ahead TEXT                        Send with the previous line
//! answer PROMPT | TEXT              Type when the program prints PROMPT
//! code NUMBER                       Require this exit code
//! ```
//!
//! In a contract test, each `check NAME ok` line records a passing check.
//! Any other line beginning with `check ` fails the scenario.
//!
//! The runner includes whole components so tests can start their helpers.
//! A component that fails to build affects only scenarios that need it.

use crate::build::{self, Component, Image};
use crate::bundle::File;
use crate::observe;
use crate::qemu::{self, CPUS, Cpu, Device, End, Guest, MEMORY_MIB, Outcome, Step};
use std::fs;
use std::path::Path;

pub struct Scenario {
    pub name: String,
    pub image: Image,
    bundle: Bundle,
    memory_mib: u32,
    cpus: u32,
    fault: Option<String>,
    cpu: Cpu,
    devices: Vec<Device>,
    script: Vec<Step>,
    expect: Expect,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Bundle {
    /// Every program of the components that the scenario names.
    Programs {
        main: Option<String>,
        services: String,
    },
    /// A page that is not a bundle.
    Garbage,
    /// A valid header whose first program lies outside the file.
    Truncated,
    Missing,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Expect {
    /// These texts appear in this order, the machine stops with this code
    /// and every frame and object was given back.
    Stops { code: u64, texts: Vec<String> },
    /// `check` reports at least this many passing checks and no other.
    Checks(usize),
    /// The kernel refuses to boot.
    Reject(&'static str),
    /// The fault announced by the test image is what it reports.
    Fault,
}

fn scenario(name: &str, bundle: Bundle, expect: Expect) -> Scenario {
    Scenario {
        name: name.into(),
        image: Image::Kernel,
        bundle,
        memory_mib: MEMORY_MIB,
        cpus: CPUS,
        fault: None,
        cpu: Cpu::Emulated,
        devices: Vec::new(),
        script: Vec::new(),
        expect,
    }
}

fn running(main: Option<&str>) -> Bundle {
    Bundle::Programs {
        main: main.map(Into::into),
        services: String::new(),
    }
}

const PROMPT: &str = "kest> ";

/// Type a line at each prompt and expect these texts and this exit code.
fn shell(name: &str, lines: &[&str], texts: &[&str], code: u64) -> Scenario {
    let mut scenario = scenario(
        name,
        running(None),
        Expect::Stops {
            code,
            texts: texts.iter().map(|&text| text.into()).collect(),
        },
    );
    let typed = |line: &&str| (PROMPT.into(), format!("{line}\r"));
    scenario.script = lines.iter().map(typed).collect();
    scenario
}

/// Every boot that concerns the system as a whole.
pub fn all() -> Vec<Scenario> {
    // The shell must still launch a program after a fault, a hang and an exhausted budget.
    let mut recovery = shell(
        "recovery",
        &["crash", "spin", "greedy", "crash", "hello", "exit"],
        &[
            "crash: fault 14 at 0x",
            "address 0xdead0000\n",
            "spin: stopped\n",
            "greedy: allocated ",
            "crash: fault 14 at 0x",
            "Hello from user space.\n",
        ],
        0,
    );
    const SPINNING: &str = "spin: running\n";
    let interrupt = (SPINNING.into(), "\u{3}".into());
    recovery.script.insert(2, interrupt);
    // The console driver ends while a program runs. The next one still stops
    // the program, and a Ctrl-C at the prompt stops nothing.
    let mut restart = shell(
        "console-restart",
        &["spin", "\u{3}hello", "exit"],
        &["spin: stopped\n", "Hello from user space.\n"],
        0,
    );
    let steps = [
        (SPINNING.into(), "\u{1c}".into()),
        ("init: restarted the console\n".into(), "\u{3}".into()),
    ];
    restart.script.splice(1..1, steps);
    // Ctrl-C must spare background jobs. A job that faults while the user
    // types a command must leave the partial input intact.
    let mut background = shell(
        "background",
        &["spin &"],
        &[
            "job 1: spin\n",
            "Hello from user space.\n",
            "spin: stopped\n",
            "job 1: spin, ",
            "job 1: spin: stopped\n",
            "stop: no such job 1\n",
            "job 5: crash: fault 14 at 0x",
            "kest> exit 5\n",
        ],
        5,
    );
    for (text, typed) in [
        (SPINNING, "hello\rspin\r"),
        (SPINNING, "\u{3}"),
        ("spin: stopped\n", "jobs\r"),
        ("job 1: spin, ", "stop 1\r"),
        ("job 1: spin: stopped\n", "stop 1\rspin &\r"),
        (SPINNING, "crash &\rexi"),
        ("job 5: crash: fault 14", "t 5\r"),
    ] {
        background.script.push((text.into(), typed.into()));
    }
    let mut large = shell(
        "memory-above-4-gib",
        &["hello", "exit"],
        &["Hello from user space.\n"],
        0,
    );
    large.memory_mib = 5120;
    // The checks hold as well when threads can only take turns, and a machine
    // may have more CPUs than the kernel uses.
    let mut one = scenario("one-cpu", running(Some("check")), Expect::Checks(14));
    one.cpus = 1;
    let mut many = shell(
        "more-cpus-than-used",
        &["hello", "exit"],
        &["cpus=32\n", "Hello from user space.\n"],
        0,
    );
    many.cpus = 34;
    vec![
        shell(
            "boot",
            &["help", "exit"],
            &[
                "kest: memory frames=",
                " cpus=4\n",
                "Kest. Type",
                "Ctrl-C stops",
            ],
            0,
        ),
        shell(
            "programs",
            &["hello world", "lines < sample", "nosuch", "exit 7"],
            &["Hello, world.\n", SAMPLE_COUNTS, "nosuch: not found\n"],
            7,
        ),
        // Type ahead, faster than any program reads.
        shell(
            "typed-ahead",
            &["hello a\rhello b\rhello c\rexit 3"],
            &["Hello, a.\n", "Hello, b.\n", "Hello, c.\n"],
            3,
        ),
        recovery,
        restart,
        background,
        large,
        one,
        many,
        scenario("checks", running(Some("check")), Expect::Checks(14)),
        scenario(
            "bundle-missing",
            Bundle::Missing,
            Expect::Reject("missing-module"),
        ),
        scenario("bundle-garbage", Bundle::Garbage, Expect::Reject("bundle")),
        scenario(
            "bundle-truncated",
            Bundle::Truncated,
            Expect::Reject("bundle"),
        ),
    ]
}

/// Find scenarios beside each component, filtering by scenario name.
pub fn beside_programs(
    root: &Path,
    filter: &str,
) -> Result<Vec<Scenario>, Box<dyn std::error::Error + Send + Sync>> {
    let mut scenarios = Vec::new();
    for component in fs::read_dir(root.join("user"))? {
        let Ok(files) = fs::read_dir(component?.path().join("scenarios")) else {
            continue;
        };
        for file in files {
            let path = file?.path();
            let name = path.file_stem().and_then(|name| name.to_str());
            let name = name.unwrap_or_default();
            if !name.contains(filter) {
                continue;
            }
            let scenario = parse(name, &fs::read_to_string(&path)?)
                .map_err(|reason| format!("{}: {reason}", path.display()))?;
            scenarios.push(scenario);
        }
    }
    scenarios.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(scenarios)
}

fn parse(name: &str, text: &str) -> Result<Scenario, String> {
    if !qemu::is_name(name) {
        return Err("the file name must use lowercase letters, digits and hyphens".into());
    }
    let mut main = None;
    let mut services = String::new();
    let mut code = None;
    let mut cpu = Cpu::Emulated;
    let mut texts = Vec::new();
    let mut devices = Vec::new();
    let mut script: Vec<Step> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = |reason: &str| format!("line {}: {reason} in `{line}`", index + 1);
        let (key, value) = line.split_once(' ').ok_or_else(|| bad("missing value"))?;
        match key {
            "main" if main.is_none() => main = Some(value.to_owned()),
            "clock" if value == "counted" => cpu = Cpu::Counted,
            "service" => services += &format!("{value}\n"),
            "device" => devices
                .push(Device::parse(value).ok_or_else(|| bad("unknown device or disk option"))?),
            "expect" => texts.push(value.to_owned()),
            "type" => script.push((PROMPT.into(), format!("{value}\r"))),
            "ahead" => {
                let (_, typed) = script
                    .last_mut()
                    .ok_or_else(|| bad("`ahead` needs an earlier `type` or `answer`"))?;
                *typed += &format!("{value}\r");
            }
            "answer" => {
                let (question, text) = value
                    .split_once(" | ")
                    .ok_or_else(|| bad("expected `answer PROMPT | TEXT`"))?;
                script.push((question.into(), format!("{text}\r")));
            }
            "code" if code.is_none() => {
                code = Some(
                    value
                        .parse()
                        .map_err(|_| bad("expected a numeric exit code"))?,
                )
            }
            "main" | "code" => return Err(bad("duplicate directive")),
            "clock" => return Err(bad("expected `clock counted`")),
            _ => return Err(bad("unknown directive")),
        }
    }
    let code = code.ok_or("missing `code NUMBER`")?;
    if texts.is_empty() {
        return Err("missing `expect TEXT`".into());
    }
    if cpu == Cpu::Counted && !devices.is_empty() {
        return Err(
            "`clock counted` cannot be used with devices because their timing varies".into(),
        );
    }
    let mut scenario = scenario(
        name,
        Bundle::Programs { main, services },
        Expect::Stops { code, texts },
    );
    scenario.devices = devices;
    scenario.cpu = cpu;
    if cpu == Cpu::Counted {
        // QEMU runs CPUs in sequence with this clock, so extra CPUs only slow the boot.
        scenario.cpus = 1;
    }
    scenario.script = script;
    Ok(scenario)
}

/// The file `sample` and what `wc` says about it.
pub const SAMPLE: &str = "one two  three\n\tfour\n\nfive six\x0bseven\nno newline";
const SAMPLE_COUNTS: &str = "4 9 47\n";

/// The faults the test image knows, one boot each.
pub fn faults(names: &[&str]) -> Vec<Scenario> {
    names
        .iter()
        .map(|name| Scenario {
            image: Image::TestImage,
            fault: Some((*name).into()),
            ..scenario(&format!("fault-{name}"), running(None), Expect::Fault)
        })
        .collect()
}

pub struct Failure {
    pub reason: String,
    pub outcome: Option<Outcome>,
}

/// What a passing scenario is worth mentioning.
#[derive(Default)]
pub struct Verified {
    pub checks: Vec<String>,
    pub notes: Vec<String>,
}

impl Bundle {
    fn linux_check(&self) -> Option<&str> {
        let Self::Programs {
            main: Some(main), ..
        } = self
        else {
            return None;
        };
        let mut args = main
            .strip_prefix("linux ")?
            .split(' ')
            .filter(|arg| !arg.is_empty());
        let first = args.next()?;
        let program = if first == "-v" { args.next()? } else { first };
        program.starts_with("check-").then_some(program)
    }

    /// Words that can name a program.
    fn words(&self) -> String {
        let Self::Programs { main, services } = self else {
            return "init".into();
        };
        let main = main.as_deref().unwrap_or("shell");
        // The program after the name of a service drives this function.
        let drives = |line: &str| line.split(' ').nth(2).is_some_and(|word| word != "-");
        let pci = if services.lines().any(drives) {
            "pci"
        } else {
            ""
        };
        format!("init console {pci} {main} {services}")
    }

    fn pack(&self, programs: &[File]) -> crate::Result<Option<Vec<u8>>> {
        Ok(match self {
            Self::Programs { main, services } => {
                Some(build::bundle(programs, main.as_deref(), services)?)
            }
            Self::Garbage => Some(vec![0xa5; observe::PAGE]),
            Self::Truncated => {
                let mut bundle = build::bundle(programs, None, "")?;
                bundle.truncate(observe::PAGE);
                Some(bundle)
            }
            Self::Missing => None,
        })
    }
}

impl Scenario {
    /// The components that hold a program which this scenario names, whether
    /// it runs it, starts it as a service or types its name.
    pub fn components(&self, all: &[(Component, Vec<String>)]) -> Vec<Component> {
        let typed = self.script.iter().map(|(_, text)| &text[..]);
        let words = typed.fold(self.bundle.words(), |words, text| words + " " + text);
        let is_part = |c: char| c.is_ascii_alphanumeric() || c == '-';
        let words: Vec<&str> = words.split(|c| !is_part(c)).collect();
        let named = |names: &Vec<String>| names.iter().any(|name| words.contains(&&name[..]));
        all.iter()
            .filter(|(_, names)| named(names))
            .map(|(component, _)| component.clone())
            .collect()
    }

    pub fn run(
        &self,
        kernel: &Path,
        layout: &observe::Layout,
        build_id: &str,
        programs: &[File],
    ) -> Result<Verified, Failure> {
        let bundle = self.bundle.pack(programs).map_err(|error| Failure {
            reason: error.to_string(),
            outcome: None,
        })?;
        let guest = Guest {
            name: &self.name,
            kernel,
            bundle: bundle.as_deref(),
            memory_mib: self.memory_mib,
            cpus: self.cpus,
            fault: self.fault.as_deref(),
            cpu: self.cpu,
            devices: &self.devices,
        };
        // A rejected boot may still use the loader's tables, and the kernel
        // may not have reached the other CPUs.
        let inspect = !matches!(self.expect, Expect::Reject(_));
        let used = if inspect { observe::MOST_CPUS } else { 1 };
        let outcome = qemu::boot(&guest, &self.script, used, |monitor, cpus| {
            if inspect {
                let started = !matches!(self.expect, Expect::Fault);
                observe::kernel_mappings(layout, &self.name, monitor, cpus, started)?;
            }
            Ok(())
        })
        .map_err(|error| Failure {
            reason: error.to_string(),
            outcome: None,
        })?;
        let verdict = match &outcome.end {
            End::Halted if outcome.steps == self.script.len() => {
                self.verify(&outcome.text, build_id)
            }
            End::Halted => Err(format!(
                "halted after {} of {} steps",
                outcome.steps,
                self.script.len()
            )),
            End::Failed(reason) => Err(reason.clone()),
            End::Running(cpus) => Err(format!("did not halt: {cpus}")),
            End::TimedOut(cpus) => Err(format!("did not finish in time: {cpus}")),
            End::Exited => Err("the machine stopped on its own".to_owned()),
        };
        verdict.map_err(|reason| Failure {
            reason,
            outcome: Some(outcome),
        })
    }

    fn verify(&self, text: &str, build_id: &str) -> Result<Verified, String> {
        match &self.expect {
            Expect::Stops { code, texts } => {
                let mut rest = text;
                for expected in texts {
                    let at = rest
                        .find(&expected[..])
                        .ok_or_else(|| format!("missing `{}`", expected.trim_end()))?;
                    rest = &rest[at + expected.len()..];
                }
                stopped(text, *code)?;
                let mut verified = Verified::default();
                if let Some(program) = self.bundle.linux_check() {
                    verified.checks = linux_cases(program, text)?;
                } else if text.lines().any(|line| line.starts_with("check ")) {
                    verified = checks(text)?;
                }
                Ok(verified)
            }
            Expect::Checks(least) => {
                let verified = checks(text)?;
                if verified.checks.len() < *least {
                    return Err(format!(
                        "expected at least {least} checks, saw {}",
                        verified.checks.len()
                    ));
                }
                stopped(text, 0)?;
                Ok(verified)
            }
            Expect::Reject(reason) => {
                let expected = format!("kest: boot\nkest: reject {reason}\n");
                // A bundle is only read after memory has been reported.
                let mut lines = text
                    .lines()
                    .filter(|line| !line.starts_with("kest: memory "));
                if lines.by_ref().eq(expected.lines()) {
                    Ok(Verified::default())
                } else {
                    Err(format!("expected only `reject {reason}`"))
                }
            }
            Expect::Fault => {
                let name = self.fault.as_deref().unwrap_or_default();
                fault(text, name, build_id)?;
                Ok(Verified::default())
            }
        }
    }
}

/// The end of an orderly run: nothing is still held.
fn stopped(text: &str, code: u64) -> Result<(), String> {
    let expected = format!("\nkest: stop code={code} held frames=0 objects=0\nkest: halt\n");
    if text.ends_with(&expected) {
        Ok(())
    } else {
        Err(format!(
            "expected `{}`",
            expected.trim().replace('\n', "`, `")
        ))
    }
}

/// Both runs of a Linux check program must account for every case in its
/// summary. Different programs may use the same case name.
pub fn linux_cases(program: &str, text: &str) -> Result<Vec<String>, String> {
    let mut cases = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for check in text.lines().filter_map(|line| line.strip_prefix("check ")) {
        let Some(name) = check.strip_suffix(" ok") else {
            return Err(format!("{program}: {check}"));
        };
        if name.trim().is_empty() || !seen.insert(name) {
            return Err(format!("{program}: empty or repeated check in `{check}`"));
        }
        cases.push(format!("linux {program} {name}"));
    }
    let summaries = text.lines().filter_map(|line| {
        let (_, counts) = line.strip_prefix("linux")?.split_once(": passed=")?;
        Some(counts)
    });
    let expected = format!("{} failed=0", cases.len());
    if cases.is_empty() || !summaries.eq([expected.as_str()]) {
        return Err(format!("{program}: the summary does not match the checks"));
    }
    Ok(cases)
}

fn checks(text: &str) -> Result<Verified, String> {
    let mut verified = Verified::default();
    for line in text.lines() {
        if let Some(check) = line.strip_prefix("check ") {
            match check.strip_suffix(" ok") {
                Some(name) => verified.checks.push(name.into()),
                None => return Err(line.into()),
            }
        }
        if line.starts_with("measured ") {
            verified.notes.push(line.into());
        }
    }
    let summary = format!("checks passed={} failed=0", verified.checks.len());
    if text.lines().any(|line| line == summary) {
        Ok(verified)
    } else {
        Err("the summary does not match the checks".into())
    }
}

/// The report must match the announcement word for word.
fn fault(text: &str, name: &str, build_id: &str) -> Result<(), String> {
    let mut lines = text.lines().filter(|line| !line.is_empty());
    let announced = format!("kest: test fault {name} expects ");
    let reported = format!("kest: fatal build={build_id} phase=ready ");
    let (Some("kest: boot"), Some(announcement), Some(report), None) =
        (lines.next(), lines.next(), lines.next(), lines.next())
    else {
        return Err("expected an announcement and one report".into());
    };
    let expected = announcement
        .strip_prefix(&announced)
        .ok_or("the fault was not announced")?;
    let found = report.strip_prefix(&reported).ok_or("no fatal report")?;
    if expected == found {
        Ok(())
    } else {
        Err(format!("expected {expected}, reported {found}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scenario_needs_only_the_components_that_it_names() {
        let user = |name: &str| Component::User(name.into());
        let all: Vec<_> = [
            ("block", "ramdisk check-block"),
            ("console", "console talk"),
            ("demos", "hello ram"),
            ("init", "init"),
            ("pci", "pci"),
            ("shell", "shell"),
        ]
        .map(|(name, programs)| (user(name), programs.split(' ').map(Into::into).collect()))
        .into_iter()
        .chain([(Component::Linux, vec!["check-linux".into()])])
        .collect();
        let needs = |text: &str| parse("x", text).unwrap().components(&all);
        let base = ["console", "init"].map(user);
        let with = |more: &[&str]| {
            let mut names: Vec<_> = more
                .iter()
                .map(|name| user(name))
                .chain(base.clone())
                .collect();
            names.sort_by_key(|name| all.iter().position(|(other, _)| other == name));
            names
        };
        let end = "\nexpect x\ncode 0\n";
        let text = format!("# hello\nmain check-block 7\nservice block ramdisk - 9{end}");
        assert_eq!(needs(&text), with(&["block"]));
        let text = format!("main nothing\nservice block ramdisk 00:05.0{end}");
        assert_eq!(needs(&text), with(&["block", "pci"]));
        let text = format!("type \u{3}hello <x{end}");
        assert_eq!(needs(&text), with(&["demos", "shell"]));
        let linux = needs(&format!("main linux check-linux{end}"));
        assert_eq!(linux.last(), Some(&Component::Linux));
    }

    const GOOD: &str = "kest: boot\nhi\n\nkest: stop code=0 held frames=0 objects=0\nkest: halt\n";

    #[test]
    fn a_linux_scenario_keeps_each_case_with_its_program() {
        let scenario = parse(
            "example",
            "main linux check-example arg\nexpect linux: passed=2 failed=0\ncode 0",
        )
        .unwrap();
        let verify =
            |cases: &str| scenario.verify(&format!("{cases}linux: passed=2 failed=0\n{GOOD}"), "");
        let cases = "check one ok\ncheck another case ok\n";
        assert_eq!(
            running(Some("linux -v check-example")).linux_check(),
            Some("check-example")
        );
        assert_eq!(
            verify(cases).unwrap().checks,
            [
                "linux check-example one",
                "linux check-example another case"
            ]
        );
        for bad in [
            "check one ok\n",
            "check one ok\ncheck one ok\n",
            "check one ok\ncheck  ok\n",
            "check one ok\ncheck two failed\n",
            "check one ok\ncheck two ok\nlinux: passed=2 failed=0\n",
        ] {
            assert!(verify(bad).is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn a_leak_a_wrong_code_or_later_output_fails_the_run() {
        assert!(stopped(GOOD, 0).is_ok());
        assert!(stopped(GOOD, 1).is_err());
        assert!(stopped(&GOOD.replace("frames=0", "frames=1"), 0).is_err());
        assert!(stopped(&GOOD.replace("objects=0", "objects=2"), 0).is_err());
        assert!(stopped(&format!("{GOOD}more\n"), 0).is_err());
    }

    #[test]
    fn a_failed_or_missing_check_cannot_pass() {
        let text = "check a ok\ncheck b ok\nmeasured x\nchecks passed=2 failed=0\n";
        let verified = checks(text).ok().unwrap();
        assert_eq!(verified.checks, ["a", "b"]);
        assert_eq!(verified.notes, ["measured x"]);
        for bad in [
            text.replace("b ok", "b failed: x (0x1)"),
            text.replace("check b ok\n", ""),
            text.replace("failed=0", "failed=1"),
            text.replace("checks passed", "x"),
        ] {
            assert!(checks(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_fault_must_be_the_one_announced() {
        let text = "kest: boot\nkest: test fault x expects exception vector=6 rip=1\n\n\
                    kest: fatal build=ab phase=ready exception vector=6 rip=1\n";
        assert!(fault(text, "x", "ab").is_ok());
        assert!(fault(text, "y", "ab").is_err());
        assert!(fault(text, "x", "cd").is_err());
        assert!(fault(&text.replace("rip=1\n\n", "rip=2\n\n"), "x", "ab").is_err());
        assert!(fault(&format!("{text}{text}"), "x", "ab").is_err());
    }

    #[test]
    fn a_scenario_error_points_to_the_line_and_explains_the_fix() {
        for (line, reason) in [
            ("code three", "expected a numeric exit code"),
            ("answer who", "expected `answer PROMPT | TEXT`"),
            ("ahead next", "`ahead` needs an earlier `type` or `answer`"),
            ("device floppy", "unknown device or disk option"),
            ("typo x", "unknown directive"),
        ] {
            let text = format!("# scenario\n\n{line}\n");
            let error = parse("example", &text).err().unwrap();
            assert_eq!(error, format!("line 3: {reason} in `{line}`"));
        }
    }

    #[test]
    fn a_scenario_beside_a_program_is_read_line_by_line() {
        let text = "# why\nmain check\nservice block ram - 9 x\ndevice nvme-disk\n\n\
                    type hello\nanswer Who? | me\nahead bye\nexpect a b\nexpect c\ncode 3\n";
        let scenario = parse("some-name", text).ok().unwrap();
        let bundle = Bundle::Programs {
            main: Some("check".into()),
            services: "block ram - 9 x\n".into(),
        };
        assert_eq!(scenario.bundle, bundle);
        assert_eq!(scenario.devices, [Device::NvmeDisk(qemu::Disk::Fresh)]);
        let script = [
            (PROMPT.into(), "hello\r".into()),
            ("Who?".into(), "me\rbye\r".into()),
        ];
        assert_eq!(scenario.script, script);
        let expect = Expect::Stops {
            code: 3,
            texts: vec!["a b".into(), "c".into()],
        };
        assert_eq!(scenario.expect, expect);
        assert_eq!((scenario.cpu, scenario.cpus), (Cpu::Emulated, CPUS));
        let counted = parse("x", &text.replace("device nvme-disk", "clock counted"));
        let counted = counted.ok().unwrap();
        assert_eq!((counted.cpu, counted.cpus), (Cpu::Counted, 1));
        for (name, bad) in [
            ("Bad", text.to_owned()),
            ("x", text.replace("code 3\n", "")),
            ("x", text.replace("expect", "suspect")),
            ("x", text.replace("nvme-disk", "floppy")),
            ("x", text.replace("nvme-disk", "virtio-disk kept")),
            ("x", text.replace("nvme-disk", "virtio-random 4k")),
            ("x", text.replace("nvme-disk", "nvme-disk read-only")),
            ("x", text.replace(" | me", "")),
            ("x", format!("ahead hello\n{text}")),
            ("x", text.replace("code 3", "code three")),
            ("x", format!("{text}main other\n")),
            ("x", "code 0\n".into()),
            ("x", format!("clock counted\n{text}")),
            ("x", text.replace("device nvme-disk", "clock slow")),
        ] {
            assert!(parse(name, &bad).is_err(), "{name}: {bad}");
        }
    }

    #[test]
    fn scenarios_have_distinct_valid_names_and_the_sample_is_counted_right() {
        let names: Vec<String> = all().into_iter().map(|s| s.name).collect();
        let unique: std::collections::BTreeSet<_> = names.iter().collect();
        assert_eq!(unique.len(), names.len());
        assert!(names.iter().all(|name| qemu::is_name(name)));
        let lines = SAMPLE.matches('\n').count();
        let words = SAMPLE
            .split(|c: char| c.is_ascii_whitespace() || c == '\x0b')
            .filter(|word| !word.is_empty())
            .count();
        assert_eq!(format!("{lines} {words} {}\n", SAMPLE.len()), SAMPLE_COUNTS);
    }
}
