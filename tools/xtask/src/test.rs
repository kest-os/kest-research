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

use crate::build::{self, Image};
use crate::guest::{self, Failure, Scenario};
use crate::{Result, cargo, check, limine, qemu, sha256};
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
pub fn run(stage: Option<&str>, filter: Option<&str>) -> Result<()> {
    let started = Instant::now();
    let selected = |name| stage.is_none_or(|stage| stage == name);
    if selected("check") {
        checks()?;
    }
    if selected("host") {
        host()?;
    }
    if selected("guest") {
        guests(filter)?;
    }
    if selected("repro") {
        reproducible()?;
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

fn host() -> Result<()> {
    heading("host", "unit tests on this machine");
    for package in ["kest-kernel-core", "xtask"] {
        let output = cargo()
            .args(["test", "--quiet", "--package", package])
            .output()?;
        let text = String::from_utf8_lossy(&output.stdout);
        // One summary line per test binary: "test result: ok. 74 passed; ...".
        let passed: u32 = text
            .lines()
            .filter_map(|line| line.strip_prefix("test result: ok. "))
            .filter_map(|rest| rest.split(' ').next()?.parse::<u32>().ok())
            .sum();
        if !output.status.success() || passed == 0 {
            print!("{text}{}", String::from_utf8_lossy(&output.stderr));
            return Err(format!("{package} tests failed").into());
        }
        println!("  ok    {package} ({passed} tests)");
    }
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

fn guests(filter: Option<&str>) -> Result<()> {
    heading("guest", &format!("scenarios on {}", qemu::version()?));
    let root = env::current_dir()?;
    // Everything the machines share is prepared once, before any starts.
    let loader = limine::loader()?;
    let kernel = build::image(&root, Image::Kernel, &[])?;
    let test_image = build::image(&root, Image::TestImage, &[])?;
    let kernel_id = build::build_id(&kernel)?;
    let test_image_id = build::build_id(&test_image)?;
    let boot = |scenario: &Scenario| match scenario.image {
        Image::Kernel => scenario.run(&loader, &kernel, &kernel_id),
        Image::TestImage => scenario.run(&loader, &test_image, &test_image_id),
    };
    let bundle = fs::read("boot/bundle.txt")?;
    let matches = |scenario: &Scenario| filter.is_none_or(|filter| scenario.name.contains(filter));
    // The check run always happens: it is how the fault names are learned.
    let wanted = |scenario: &Scenario| scenario.name == "checks" || matches(scenario);

    let first: Vec<Scenario> = guest::scenarios(&bundle)
        .into_iter()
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
    Ok(())
}

/// Boot the scenarios on a few machines at once.
fn run_all(
    scenarios: &[Scenario],
    boot: impl Fn(&Scenario) -> std::result::Result<Vec<String>, Failure> + Sync,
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
                        Ok(faults) => {
                            let seconds = started.elapsed().as_secs_f64();
                            println!("  ok    {:<40} {seconds:>5.1}s", scenario.name);
                            tally.passed += 1;
                            tally.faults.extend(faults);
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

/// Build both images again from a copy of the sources at a different path,
/// with a different locale and time zone, and compare every byte.
fn reproducible() -> Result<()> {
    heading("repro", "byte-identical images from a second checkout");
    let root = env::current_dir()?;
    // Outside this checkout, so that the copy picks up none of its Cargo
    // configuration, and at a path that needs quoting.
    let scratch = env::temp_dir().join(format!("kest-rebuild-{}", std::process::id()));
    let copy = scratch.join("a second checkout");
    let compared = (|| {
        copy_sources(&root, &copy)?;
        for kind in Image::ALL {
            let original = fs::read(build::image(&root, kind, &[])?)?;
            let rebuilt = fs::read(build::image(
                &copy,
                kind,
                &[("TZ", "Pacific/Kiritimati"), ("LC_ALL", "C.UTF-8")],
            )?)?;
            if let Some(offset) = first_difference(&original, &rebuilt) {
                return Err(format!(
                    "{} differs between the two builds at byte {offset}",
                    kind.file_name()
                )
                .into());
            }
            println!(
                "  ok    {:<24} {}",
                kind.file_name(),
                sha256::of_bytes(&original)
            );
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(scratch);
    compared
}

fn first_difference(left: &[u8], right: &[u8]) -> Option<usize> {
    let common = left.iter().zip(right).position(|(a, b)| a != b);
    common.or((left.len() != right.len()).then_some(left.len().min(right.len())))
}

/// Copy the workspace without build outputs or version control data.
fn copy_sources(from: &Path, to: &Path) -> Result<()> {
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
    use super::first_difference;

    #[test]
    fn reports_the_first_differing_byte_or_the_shorter_length() {
        assert_eq!(first_difference(b"same", b"same"), None);
        assert_eq!(first_difference(b"", b""), None);
        assert_eq!(first_difference(b"abcd", b"abXd"), Some(2));
        assert_eq!(first_difference(b"abc", b"abcd"), Some(3));
        assert_eq!(first_difference(b"abcd", b""), Some(0));
    }
}
