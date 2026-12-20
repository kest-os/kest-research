//! The test suite: four stages, each of which can run on its own.
//!
//! | Stage   | What it establishes                                          |
//! | ------- | ------------------------------------------------------------ |
//! | `check` | Formatting, lints, documentation and repository rules hold   |
//! | `host`  | The kernel's logic and this runner pass their unit tests     |
//! | `guest` | The images behave correctly on the reference machine         |
//! | `repro` | A second checkout builds byte-identical images               |
//!
//! Nothing is ever skipped. A missing tool or a timeout is a failure.

use crate::build::{self, Example, Image};
use crate::guest::{self, Failure, Scenario};
use crate::{Result, cargo, check, limine, observe::Layout, qemu, sha256};
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Instant;

pub const STAGES: [&str; 4] = ["check", "host", "guest", "repro"];

/// Run every stage, or the one named. `filter` narrows the guest stage to
/// scenarios whose name contains it.
pub fn run(stage: Option<&str>, filter: Option<&str>, base: Option<&Path>) -> Result<()> {
    let started = Instant::now();
    let selected = |name| stage.is_none_or(|stage| stage == name);
    if selected("check") {
        checks()?;
    }
    let root = env::current_dir()?;
    let mut tests = Names::new();
    if selected("host") {
        tests.extend(host(&root)?);
    }
    if selected("guest") {
        tests.extend(guests(filter)?);
    }
    if selected("repro") {
        reproducible()?;
    }
    if let Some(base) = base {
        heading("base", "compare tests with the base checkout");
        tests.extend(checks_run(&root)?);
        require_all(&baseline(base)?, &tests)?;
    }
    println!("\nPassed in {:.1}s.", started.elapsed().as_secs_f64());
    Ok(())
}

fn heading(stage: &str, detail: &str) {
    println!("\n{stage:<6} {detail}");
}

fn checks() -> Result<()> {
    heading(
        "check",
        "formatting, lints, documentation and repository rules",
    );
    for (name, step) in check::STEPS {
        step().map_err(|error| format!("{name}: {error}"))?;
        println!("  ok    {name}");
    }
    Ok(())
}

pub(super) type Names = BTreeSet<String>;

fn host(root: &Path) -> Result<Names> {
    heading("host", "unit tests on this machine");
    let mut names = Names::new();
    for package in ["kest-kernel-core", "xtask"] {
        let output = cargo()
            .current_dir(root)
            .args([
                "test",
                "--quiet",
                "--package",
                package,
                "--",
                "--format",
                "pretty",
            ])
            .output()?;
        let text = String::from_utf8(output.stdout)?;
        let Some(passed) = host_results(&text).filter(|_| output.status.success()) else {
            print!("{text}{}", String::from_utf8_lossy(&output.stderr));
            return Err(format!("{package} tests failed, missing or skipped").into());
        };
        println!("  ok    {package} ({} tests)", passed.len());
        names.extend(passed.iter().map(|name| format!("{package} {name}")));
    }
    Ok(names)
}

/// Account for each named result as well as every test binary's summary.
/// A successful cargo exit alone also permits ignored or filtered tests.
fn host_results(text: &str) -> Option<Names> {
    let mut names = Names::new();
    let mut count = 0usize;
    for line in text.lines() {
        if let Some(summary) = line.strip_prefix("test result: ok. ") {
            let (passed, _) =
                summary.split_once(" passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;")?;
            count = count.checked_add(passed.parse().ok()?)?;
        } else if let Some(test) = line.strip_prefix("test ") {
            let name = test.strip_suffix(" ... ok")?;
            let name = name.strip_suffix(" - should panic").unwrap_or(name);
            if name.is_empty() || !names.insert(name.to_owned()) {
                return None;
            }
        }
    }
    (count != 0 && count == names.len()).then_some(names)
}

/// The base checkout supplies its own runner and test image. Comparing
/// names catches a lost test even when an unrelated test takes its place.
fn baseline(base: &Path) -> Result<Names> {
    let mut names = host(base)?;
    names.extend(guest_results(base, "base")?);
    Ok(names)
}

pub(super) fn guest_results(root: &Path, label: &str) -> Result<Names> {
    let output = cargo()
        .current_dir(root)
        .args(["xtask", "test", "guest"])
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    if !output.status.success() {
        eprint!("{text}{}", String::from_utf8_lossy(&output.stderr));
        return Err(format!("{label} scenarios failed").into());
    }
    let mut scenarios = Names::new();
    for line in text
        .lines()
        .filter_map(|line| line.strip_prefix("  ok    "))
    {
        let name = line
            .split_whitespace()
            .next()
            .ok_or("missing scenario name")?;
        if !guest::is_name(name) || !scenarios.insert(format!("scenario {name}")) {
            return Err(format!("invalid {label} scenario `{name}`").into());
        }
    }
    if !scenarios.contains("scenario boot") || !scenarios.contains("scenario checks") {
        return Err(format!("missing {label} scenarios").into());
    }
    scenarios.extend(checks_run(root)?);
    Ok(scenarios)
}

fn checks_run(root: &Path) -> Result<Names> {
    let log = fs::read(root.join("target/kest/guests/checks/serial.log"))?;
    let checks: Names = String::from_utf8_lossy(&log)
        .lines()
        .filter_map(|line| {
            line.strip_prefix("kest: test check ")?
                .split_once(" ok")
                .map(|(name, _)| name)
        })
        .map(|name| format!("check {name}"))
        .collect();
    if checks.is_empty() {
        return Err("no check results".into());
    }
    Ok(checks)
}

fn require_all(required: &Names, passed: &Names) -> Result<()> {
    let missing: Vec<_> = required.difference(passed).cloned().collect();
    if !missing.is_empty() {
        return Err(format!(
            "missing tests from the base checkout:\n{}",
            missing.join("\n")
        )
        .into());
    }
    println!(
        "  ok    retained all {} tests, checks and scenarios",
        required.len()
    );
    Ok(())
}

/// What a batch of scenarios produced.
#[derive(Default)]
struct Tally {
    passed: usize,
    failed: usize,
    /// The fault names the test image listed.
    faults: Vec<String>,
}

fn guests(filter: Option<&str>) -> Result<Names> {
    heading("guest", &format!("scenarios on {}", qemu::version()?));
    let root = env::current_dir()?;
    // Everything the machines share is prepared once, before any starts.
    let loader = limine::loader()?;
    let kernel = build::image(&root, Image::Kernel, &[])?;
    let test_image = build::image(&root, Image::TestImage, &[])?;
    let kernel_id = build::build_id(&kernel)?;
    let test_image_id = build::build_id(&test_image)?;
    let kernel_layout = Layout::read(&fs::read(&kernel)?)?;
    let test_layout = Layout::read(&fs::read(&test_image)?)?;
    let boot = |scenario: &Scenario| match scenario.image {
        Image::Kernel => scenario.run(&loader, &kernel, &kernel_id, &kernel_layout, |_| ()),
        Image::TestImage => {
            scenario.run(&loader, &test_image, &test_image_id, &test_layout, |_| ())
        }
    };
    let bundle = fs::read("boot/bundle.txt")?;
    let matches = |scenario: &Scenario| filter.is_none_or(|filter| scenario.name.contains(filter));
    // The check run always happens: it is how the fault names are learned.
    let wanted = |scenario: &Scenario| scenario.name == "checks" || matches(scenario);

    let example = fs::read(build::example(&root, Example::Assembly, &[])?)?;
    let rust = fs::read(build::example(&root, Example::Rust, &[])?)?;
    let search = fs::read(build::search(&root, None, &[])?)?;
    let first: Vec<Scenario> = guest::scenarios(&bundle, &example, &rust)
        .into_iter()
        .chain(guest::search::CASES.map(|c| c.scenario("native", &search)))
        .filter(wanted)
        .collect();
    let mut tally = run_all(&first, boot);
    if tally.failed == 0 && tally.faults.is_empty() {
        return Err("the test image listed no faults".into());
    }
    let faults: Vec<Scenario> = guest::faults(&tally.faults, &bundle)
        .into_iter()
        .filter(wanted)
        .collect();
    let second = run_all(&faults, boot);
    tally.passed += second.passed;
    tally.failed += second.failed;

    if tally.failed != 0 {
        let total = tally.passed + tally.failed;
        return Err(format!("{} of {total} guest scenarios failed", tally.failed).into());
    }
    if !first.iter().chain(&faults).any(matches) {
        return Err(format!("no scenario matches `{}`", filter.unwrap_or_default()).into());
    }
    if faults.iter().any(|s| s.name == "fault-invalid-opcode") {
        let log = root.join("target/kest/guests/fault-invalid-opcode/serial.log");
        let source = "kernel/src/selftest/faults.rs";
        let line = fs::read_to_string(source)?
            .lines()
            .position(|line| line.trim() == r#"trigger!("ud2")"#)
            .ok_or("missing invalid opcode trigger")?
            + 1;
        let location = guest::locate::run(&log, &test_image)?;
        if location != format!("{source}:{line}") {
            return Err(format!("wrong invalid opcode location: {location}").into());
        }
        match guest::locate::run(&log, &kernel) {
            Err(error) if error.to_string().starts_with("build ID mismatch") => {}
            Err(error) => return Err(error),
            Ok(_) => return Err("located a fault in the wrong image".into()),
        }
    }
    Ok(first
        .iter()
        .chain(&faults)
        .map(|s| format!("scenario {}", s.name))
        .collect())
}

/// Boot the scenarios on a few machines at once.
fn run_all(
    scenarios: &[Scenario],
    boot: impl Fn(&Scenario) -> std::result::Result<guest::Verified, Failure> + Sync,
) -> Tally {
    let workers = thread::available_parallelism()
        .map_or(2, usize::from)
        .min(8);
    let next = AtomicUsize::new(0);
    let tally = Mutex::new(Tally::default());
    thread::scope(|scope| {
        for _ in 0..workers.min(scenarios.len()) {
            scope.spawn(|| {
                while let Some(scenario) = scenarios.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let started = Instant::now();
                    let result = boot(scenario);
                    let mut tally = tally.lock().unwrap();
                    match result {
                        Ok(verified) => {
                            let seconds = started.elapsed().as_secs_f64();
                            println!("  ok    {:<40} {seconds:>5.1}s", scenario.name);
                            tally.passed += 1;
                            tally.faults.extend(verified.faults);
                            for summary in verified.summaries {
                                println!("        {summary}");
                            }
                        }
                        Err(failure) => {
                            report(scenario, &failure);
                            tally.failed += 1;
                        }
                    }
                }
            });
        }
    });
    tally.into_inner().unwrap()
}

fn report(scenario: &Scenario, failure: &Failure) {
    println!("  FAIL  {}", scenario.name);
    println!("        {}", failure.reason);
    if let Some(outcome) = &failure.outcome {
        for record in &outcome.records {
            println!("        | kest: {record}");
        }
        // Anything the emulator itself complained about, such as a bad option.
        let emulator = fs::read_to_string(outcome.directory.join("qemu.log")).unwrap_or_default();
        for line in emulator.lines() {
            println!("        | qemu: {line}");
        }
        println!("        logs: {}", outcome.directory.display());
    }
}

/// Build again from a copy of the sources at a different path,
/// with a different locale and time zone, and compare every byte.
fn reproducible() -> Result<()> {
    heading("repro", "byte-identical builds from a second checkout");
    let root = env::current_dir()?;
    // Outside this checkout, so that the copy picks up none of its Cargo
    // configuration, and at a path that needs quoting.
    let scratch = env::temp_dir().join(format!("kest-rebuild-{}", std::process::id()));
    let copy = scratch.join("a second checkout");
    let compared = (|| {
        copy_sources(&root, &copy)?;
        let environment = [("TZ", "Pacific/Kiritimati"), ("LC_ALL", "C.UTF-8")];
        for kind in Image::ALL {
            let original = fs::read(build::image(&root, kind, &[])?)?;
            let rebuilt = fs::read(build::image(&copy, kind, &environment)?)?;
            compare(kind.file_name(), &original, &rebuilt)?;
            println!("{}", Layout::read(&original)?.footprint(kind.file_name()));
        }
        compare(
            "search.kex",
            &fs::read(build::search(&root, None, &[])?)?,
            &fs::read(build::search(&copy, None, &environment)?)?,
        )?;
        for kind in Example::ALL {
            let original = fs::read(build::example(&root, kind, &[])?)?;
            let rebuilt = fs::read(build::example(&copy, kind, &environment)?)?;
            compare(kind.file_name(), &original, &rebuilt)?;
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(scratch);
    compared
}

fn compare(name: &str, original: &[u8], rebuilt: &[u8]) -> Result<()> {
    if let Some(offset) = first_difference(original, rebuilt) {
        return Err(format!("{name} differs between the two builds at byte {offset}").into());
    }
    println!("  ok    {name:<24} {}", sha256::of_bytes(original));
    Ok(())
}

fn first_difference(left: &[u8], right: &[u8]) -> Option<usize> {
    let common = left.iter().zip(right).position(|(a, b)| a != b);
    common.or((left.len() != right.len()).then_some(left.len().min(right.len())))
}

/// Copy the workspace without build outputs or version control data.
pub(super) fn copy_sources(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == "target" || name == ".git" {
            continue;
        }
        let destination = to.join(&name);
        if entry.file_type()?.is_dir() {
            copy_sources(&entry.path(), &destination)?;
        } else {
            fs::copy(entry.path(), destination)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{first_difference, host_results, require_all};

    #[test]
    fn replacing_a_test_does_not_preserve_coverage() {
        let required = ["scenario boot".into(), "check frames".into()].into();
        let changed = ["scenario boot".into(), "check bundle".into()].into();
        assert!(require_all(&required, &required).is_ok());
        assert!(
            require_all(&required, &changed)
                .unwrap_err()
                .to_string()
                .contains("check frames")
        );
    }

    #[test]
    fn host_results_require_every_named_test_to_pass_once() {
        let summary = "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;";
        let run = format!("test a ... ok\ntest b - should panic ... ok\n{summary}");
        assert_eq!(host_results(&run).unwrap(), ["a".into(), "b".into()].into());
        for bad in [
            run.replace("0 ignored", "1 ignored"),
            run.replace("0 filtered", "1 filtered"),
            run.replace("2 passed", "3 passed"),
            run.replace("b - should panic", "a"),
            run.replace("... ok", "... ignored"),
            summary.to_string(),
            String::new(),
        ] {
            assert!(host_results(&bad).is_none(), "accepted {bad}");
        }
    }

    #[test]
    fn reports_the_first_differing_byte_or_the_shorter_length() {
        assert_eq!(first_difference(b"same", b"same"), None);
        assert_eq!(first_difference(b"", b""), None);
        assert_eq!(first_difference(b"abcd", b"abXd"), Some(2));
        assert_eq!(first_difference(b"abc", b"abcd"), Some(3));
        assert_eq!(first_difference(b"abcd", b""), Some(0));
    }
}
