//! The test suite: four stages, each of which can run on its own.
//!
//! | Stage   | What it establishes                                          |
//! | ------- | ------------------------------------------------------------ |
//! | `check` | Formatting, lints, documentation and repository rules hold   |
//! | `host`  | The simulated kernel and all other host tests pass           |
//! | `guest` | The images behave correctly on the reference machine         |
//! | `repro` | A second checkout builds byte-identical files                |
//!
//! Nothing is ever skipped. A missing tool or a timeout is a failure.

use crate::build::{self, Component, Image};
use crate::scenario::{self, Failure, Scenario, Verified};
use crate::{Result, cargo, check, limine, locate, observe::Layout, qemu, sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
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
    let mut costs = Costs::new();
    if selected("host") {
        tests.extend(host(&root)?);
    }
    if selected("guest") {
        let guest = guests(filter)?;
        if selected("host") {
            same_linux_checks(&tests, &guest.names)?;
        }
        tests.extend(guest.names);
        costs = guest.costs;
    }
    if selected("repro") {
        reproducible()?;
    }
    if let Some(base) = base {
        heading("base", "compare tests and costs with the base checkout");
        let (base_tests, base_costs) = baseline(base)?;
        require_all(&base_tests, &tests)?;
        for change in changed_costs(&base_costs, &costs) {
            println!("  cost  {change}");
        }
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

type Names = BTreeSet<String>;
/// What each piece of measured work cost.
type Costs = BTreeMap<String, u64>;

fn same_linux_checks(host: &Names, guest: &Names) -> Result<()> {
    for name in host.symmetric_difference(guest) {
        if let Some(case) = name.strip_prefix("check linux ") {
            let missing = if host.contains(name) { "Kest" } else { "Linux" };
            return Err(format!("{case} did not run on {missing}").into());
        }
    }
    Ok(())
}

fn host(root: &Path) -> Result<Names> {
    heading("host", "unit tests on this machine");
    let mut names = Names::new();
    for package in &packages(root)? {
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
    names.extend(linux_checks(root)?);
    Ok(names)
}

/// Run the checks among the Linux programs here first. What they expect of
/// Kest must be true of Linux.
fn linux_checks(root: &Path) -> Result<Names> {
    let directory = env::temp_dir().join(format!("kest-linux-{}", std::process::id()));
    fs::create_dir_all(&directory)?;
    let mut names = Names::new();
    let result = (|| {
        let programs = build::linux_programs(root, &[])?;
        for program in build::foreign_programs(root)? {
            install(
                &build::linux_output(root).join(program.name),
                &program.bytes,
            )?;
        }
        for program in programs {
            if !program.name.starts_with("check-") {
                continue;
            }
            let file = build::linux_output(root).join(&program.name);
            let output = Command::new(file).current_dir(&directory).output()?;
            if !output.status.success() {
                print!("{}", String::from_utf8_lossy(&output.stdout));
                return Err(format!("{} failed on this machine", program.name).into());
            }
            let cases = scenario::linux_cases(&program.name, std::str::from_utf8(&output.stdout)?)?;
            println!(
                "  ok    {} on this machine ({} checks)",
                program.name,
                cases.len()
            );
            names.extend(cases.into_iter().map(|case| format!("check {case}")));
            names.insert(format!("linux {}", program.name));
        }
        Ok(names)
    })();
    fs::remove_dir_all(directory)?;
    result
}

/// Put a program beside the others, so that they can start it.
fn install(file: &Path, bytes: &[u8]) -> Result<()> {
    if fs::read(file).is_ok_and(|installed| installed == bytes) {
        return Ok(());
    }
    fs::write(file, bytes)?;
    Ok(fs::set_permissions(file, Permissions::from_mode(0o755))?)
}

/// The crates with tests for this machine. A user crate has some if it has a
/// library, so that a new component brings its tests along by itself.
pub fn packages(root: &Path) -> Result<Vec<String>> {
    let mut packages: Vec<String> = ["kest-abi", "kest-kernel-core", "xtask"]
        .map(Into::into)
        .into();
    for entry in fs::read_dir(root.join("user"))? {
        let path = entry?.path();
        if path.join("src/lib.rs").is_file() {
            let name = path.file_name().and_then(|name| name.to_str());
            let name = name.ok_or("crate names must be UTF-8")?;
            packages.push(match name {
                "kest" => name.into(),
                _ => format!("kest-{name}"),
            });
        }
    }
    packages.sort();
    Ok(packages)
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

/// The base checkout supplies its own tests, images and, for the guest
/// stage, runner. Comparing names catches a lost test even when an unrelated test takes its place.
fn baseline(base: &Path) -> Result<(Names, Costs)> {
    let mut names = host(base)?;
    let (scenarios, costs) = guest_results(base)?;
    names.extend(scenarios);
    Ok((names, costs))
}

fn guest_results(base: &Path) -> Result<(Names, Costs)> {
    let output = cargo()
        .current_dir(base)
        .args(["xtask", "test", "guest"])
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    if !output.status.success() {
        eprint!("{text}{}", String::from_utf8_lossy(&output.stderr));
        return Err("base scenarios failed".into());
    }
    let mut names = Names::new();
    for line in text
        .lines()
        .filter_map(|line| line.strip_prefix("  ok    "))
    {
        let name = line
            .split_whitespace()
            .next()
            .ok_or("missing scenario name")?;
        if !qemu::is_name(name) || !names.insert(format!("scenario {name}")) {
            return Err(format!("invalid base scenario `{name}`").into());
        }
    }
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("        check ") {
            names.insert(format!("check {name}"));
        }
    }
    if !names.contains("scenario boot") || !names.iter().any(|name| name.starts_with("check ")) {
        return Err("missing base scenarios".into());
    }
    Ok((names, text.lines().filter_map(cost).collect()))
}

/// Read a line such as `measured files: reading: 12 of 20`.
fn cost(line: &str) -> Option<(String, u64)> {
    let (work, cost) = line.trim().strip_prefix("measured ")?.rsplit_once(": ")?;
    let (cost, _limit) = cost.split_once(" of ")?;
    Some((work.into(), cost.parse().ok()?))
}

/// Show what costs at least a thousandth more or less. What is too much is up
/// to the limits in the tests.
fn changed_costs(base: &Costs, now: &Costs) -> Vec<String> {
    let changed = now.iter().filter_map(|(work, now)| {
        let before = base.get(work)?;
        let percent = (*now as f64 / *before as f64 - 1.0) * 100.0;
        (percent.abs() >= 0.1).then(|| format!("{work}: {before} -> {now} ({percent:+.1}%)"))
    });
    changed.collect()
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
    names: Names,
    costs: Costs,
    failed: usize,
}

fn guests(filter: Option<&str>) -> Result<Tally> {
    heading("guest", &format!("scenarios on {}", qemu::version()?));
    let root = env::current_dir()?;
    let table = fs::read_to_string("kernel/src/selftest/faults.rs")?;
    let faults = fault_names(&table);
    if faults.is_empty() {
        return Err("the test image has no faults".into());
    }
    let scenarios: Vec<Scenario> = scenario::all()
        .into_iter()
        .chain(scenario::beside_programs(
            &root,
            filter.unwrap_or_default(),
        )?)
        .chain(scenario::faults(&faults))
        .filter(|scenario| filter.is_none_or(|filter| scenario.name.contains(filter)))
        .collect();
    if scenarios.is_empty() {
        return Err(format!("no scenario matches `{}`", filter.unwrap_or_default()).into());
    }
    // Everything the machines share is prepared once, before any starts.
    limine::loader()?;
    let prepare = |kind| -> Result<_> {
        let path = build::image(&root, kind, &[])?;
        let layout = Layout::read(&fs::read(&path)?)?;
        let build_id = build::build_id(&path)?;
        Ok((path, layout, build_id))
    };
    let kernel = prepare(Image::Kernel)?;
    let faulty = scenarios.iter().any(|s| s.image == Image::TestImage);
    let test_image = faulty.then(|| prepare(Image::TestImage)).transpose()?;
    let components = build::components(&root)?;
    let needs: Vec<_> = scenarios
        .iter()
        .flat_map(|scenario| scenario.components(&components))
        .collect();
    let mut programs = build::programs(&root, &needs, &[])?;
    if needs.contains(&Component::Linux) {
        programs.push((Component::Linux, build::foreign_programs(&root)?));
    }
    let tally = run_all(&scenarios, |scenario| {
        let (path, layout, build_id) = match scenario.image {
            Image::Kernel => &kernel,
            Image::TestImage => test_image.as_ref().expect("a scenario needs it"),
        };
        let needs = scenario.components(&components);
        let programs: Vec<_> = programs
            .iter()
            .filter(|(component, _)| needs.contains(component))
            .flat_map(|(_, files)| files.iter().cloned())
            .collect();
        scenario.run(path, layout, build_id, &programs)
    });
    if tally.failed != 0 {
        let total = scenarios.len();
        return Err(format!("{} of {total} guest scenarios failed", tally.failed).into());
    }
    if let Some(test_image) = test_image
        && tally.names.contains("scenario fault-invalid-opcode")
    {
        locates_a_fault(&root, &test_image.0, &kernel.0)?;
    }
    Ok(tally)
}

/// The first string of every entry in the table of faults. The table is Rust
/// source, so ignore whatever lies deeper than an entry's own parentheses.
fn fault_names(source: &str) -> Vec<&str> {
    let table = source
        .split_once("FAULTS: &[(&str, Fault)] = &[")
        .and_then(|(_, rest)| rest.split_once("\n];"))
        .map_or("", |(table, _)| table);
    let mut names = Vec::new();
    let mut depth = 0;
    for (at, character) in table.char_indices() {
        match character {
            '(' => {
                let entry = table[at + 1..].trim_start().strip_prefix('"');
                if depth == 0
                    && let Some((name, _)) = entry.and_then(|entry| entry.split_once('"'))
                {
                    names.push(name);
                }
                depth += 1;
            }
            ')' => depth -= 1,
            _ => {}
        }
    }
    names
}

/// A saved report must lead back to the instruction that caused it, and
/// only in the image that wrote it.
fn locates_a_fault(root: &Path, image: &Path, other: &Path) -> Result<()> {
    let log = root.join("target/kest/guests/fault-invalid-opcode/serial.log");
    let source = "kernel/src/selftest/faults.rs";
    let line = fs::read_to_string(source)?
        .lines()
        .position(|line| line.trim() == r#"trigger!("ud2")"#)
        .ok_or("missing invalid opcode trigger")?
        + 1;
    let location = locate::run(&log, image)?;
    if location != format!("{source}:{line}") {
        return Err(format!("wrong invalid opcode location: {location}").into());
    }
    match locate::run(&log, other) {
        Err(error) if error.to_string().starts_with("build ID mismatch") => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err("located a fault in the wrong image".into()),
    }
}

/// Boot the scenarios on a few machines at once.
fn run_all(
    scenarios: &[Scenario],
    boot: impl Fn(&Scenario) -> std::result::Result<Verified, Failure> + Sync,
) -> Tally {
    // Guest CPUs wait for each other in a loop. That takes far longer once
    // the host stops the one they wait for because it runs too many.
    let workers = thread::available_parallelism()
        .map_or(1, |cpus| cpus.get() / 2)
        .clamp(1, 8);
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
                            tally.names.insert(format!("scenario {}", scenario.name));
                            for check in verified.checks {
                                println!("        check {check}");
                                tally.names.insert(format!("check {check}"));
                            }
                            for note in verified.notes {
                                println!("        {note}");
                                tally.costs.extend(cost(&note));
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
        for line in outcome.text.lines() {
            println!("        | {line}");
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
        let original = build::all_programs(&root, &[])?;
        let rebuilt = build::all_programs(&copy, &environment)?;
        let bytes = |programs: &build::Built| -> Vec<u8> {
            let files = programs.iter().flat_map(|(_, files)| files);
            files
                .flat_map(|file| [file.name.as_bytes(), &file.bytes].concat())
                .collect()
        };
        compare("every program", &bytes(&original), &bytes(&rebuilt))?;
        let bundle = |programs| build::bundle(&build::everyday(programs, None), None, "");
        compare("bundle.bin", &bundle(original)?, &bundle(rebuilt)?)?;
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
pub fn copy_sources(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if crate::is_separate(&name) {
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
    use super::*;

    #[test]
    fn linux_and_kest_must_run_the_same_cases() {
        let host = ["linux check-a".into(), "check linux check-a reads".into()].into();
        let guest = ["scenario boot".into(), "check linux check-a reads".into()].into();
        assert!(same_linux_checks(&host, &guest).is_ok());
        let changed = ["check linux check-b reads".into()].into();
        assert!(same_linux_checks(&host, &changed).is_err());
        assert!(same_linux_checks(&host, &Default::default()).is_err());
        assert!(same_linux_checks(&Default::default(), &guest).is_err());
    }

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
    fn a_changed_cost_is_shown() {
        let line = "        measured files: a: b: 150 of 200";
        assert_eq!(cost(line), Some(("files: a: b".into(), 150)));
        assert_eq!(cost("measured yield=1 ns, call and answer=2 ns"), None);
        let costs = |a, b| [("a".into(), a), ("b".into(), b)].into();
        let new = [("c".into(), 1)].into();
        assert_eq!(
            changed_costs(&costs(100, 10_000), &costs(150, 10_001)),
            ["a: 100 -> 150 (+50.0%)"]
        );
        assert!(changed_costs(&costs(1, 2), &new).is_empty());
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
    fn fault_names_come_from_the_table_only() {
        let source = r#"
pub(super) const OTHER: &[(&str, u8)] = &[("no", 1)];
pub(super) const FAULTS: &[(&str, Fault)] = &[
    ("panic", Fault::Panic),
    (
        "guard-below",
        Fault::Read(|| edge("not this")),
    ),
];
const LAST: (&str, u8) = ("nor this", 2);"#;
        assert_eq!(fault_names(source), ["panic", "guard-below"]);
        assert!(fault_names("").is_empty());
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
