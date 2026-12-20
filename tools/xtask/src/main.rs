//! Developer commands for Kest. Run `cargo xtask` for the list.
//!
//! Kernel builds and tests use the same runner locally and in CI.
#![forbid(unsafe_code)]

mod build;
mod check;
mod guest;
mod limine;
mod observe;
mod qemu;
mod rules;
mod sha256;
mod stress;
mod test;

use build::{Example, Image};
use std::env;
use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Command, ExitCode};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

const TARGET: &str = "x86_64-unknown-none";
const HELP: &str = "\
Usage: cargo xtask <command>

  check                   Check formatting, lints, documentation and repository rules
  build                   Build both images and both example programs in target/kest/
  run                     Boot the kernel in QEMU and print what it reports
  run example             Run the assembly example in QEMU and show its result
  run rust                Run the Rust example in QEMU and show its result
  run recovery            Stop a user loop, reclaim its frames and run the example in one boot
  run test-image [FAULT]  Boot the test image: run its checks, or trigger one fault
  test                    Run the complete suite
  test --against DIR      Also require all tests from a base checkout
  test check              ... only the static checks
  test host               ... only the unit tests that run on this machine
  test guest [FILTER]     ... only the QEMU scenarios, optionally filtered by name
  test repro              ... only the reproducible-build comparison
  stress                  Repeat the suite with varied bundles and deliberate regressions
  debug                   Boot the kernel paused and wait for GDB";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xtask: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    env::set_current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))?;
    let arguments: Vec<String> = env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match arguments[..] {
        [] | ["help" | "-h" | "--help"] => println!("{HELP}"),
        ["check"] => check::all()?,
        ["stress"] => stress::run()?,
        ["build"] => build::all()?,
        ["run"] => boot(Run::Kernel)?,
        ["run", "example"] => boot(Run::Example(Example::Assembly))?,
        ["run", "rust"] => boot(Run::Example(Example::Rust))?,
        ["run", "recovery"] => recovery()?,
        ["run", "test-image"] => boot(Run::TestImage(None))?,
        ["run", "test-image", fault] => boot(Run::TestImage(Some(fault)))?,
        ["test"] => test::run(None, None, None)?,
        ["test", "--against", path] => test::run(None, None, Some(Path::new(path)))?,
        ["test", stage] if test::STAGES.contains(&stage) => test::run(Some(stage), None, None)?,
        ["test", "guest", filter] => test::run(Some("guest"), Some(filter), None)?,
        ["debug"] => {
            let kernel = build::image(&env::current_dir()?, Image::Kernel, &[])?;
            qemu::debug(&limine::loader()?, &kernel)?
        }
        _ => return Err(format!("unsupported arguments {arguments:?}\n\n{HELP}").into()),
    }
    Ok(())
}

/// Use the same QEMU evidence and verdict as the recovery scenario in CI.
fn recovery() -> Result<()> {
    let root = env::current_dir()?;
    let example = fs::read(build::example(&root, Example::Assembly, &[])?)?;
    let kernel = build::image(&root, Image::TestImage, &[])?;
    let scenario = guest::recovery(&example);
    let logs = root.join(build::OUTPUT).join("guests").join(&scenario.name);
    println!("Booting the test image in QEMU with a user loop and the example.\n");
    let verified = scenario
        .run(
            &limine::loader()?,
            &kernel,
            &build::build_id(&kernel)?,
            &observe::Layout::read(&fs::read(&kernel)?)?,
            |record| println!("kest: {record}"),
        )
        .map_err(|failure| format!("{}. Logs: {}", failure.reason, logs.display()))?;

    let [stopped, returned] = verified.summaries.as_slice() else {
        return Err("expected both recovery summaries".into());
    };
    println!("\n1. Loop    | {stopped}");
    println!("2. Example | {returned}");
    println!(
        "Verified both launches in one boot. Logs: {}",
        logs.display()
    );
    Ok(())
}

enum Run<'a> {
    Kernel,
    Example(Example),
    TestImage(Option<&'a str>),
}

/// Boot one image and show the kernel's records as they arrive.
fn boot(mode: Run<'_>) -> Result<()> {
    let root = env::current_dir()?;
    let (image, bundle, program, fault) = match mode {
        Run::Kernel => (Image::Kernel, fs::read("boot/bundle.txt")?, false, None),
        Run::Example(kind) => (
            Image::Kernel,
            fs::read(build::example(&root, kind, &[])?)?,
            true,
            None,
        ),
        Run::TestImage(fault) => (Image::TestImage, fs::read("boot/bundle.txt")?, false, fault),
    };
    let kernel = build::image(&root, image, &[])?;
    let guest = qemu::Guest {
        name: "run",
        loader: &limine::loader()?,
        kernel: &kernel,
        bundle: Some(&bundle),
        program,
        memory_mib: qemu::MEMORY_MIB,
        test: fault.map(qemu::Test::Fault),
    };
    let outcome = qemu::boot(
        &guest,
        |record| println!("kest: {record}"),
        |_, _, _| Ok(()),
    )?;
    let logs = outcome.directory.display();
    match outcome.end {
        qemu::End::Halted => {
            if program {
                let run = guest::confirm_example(&outcome.records, &bundle, qemu::MEMORY_MIB)
                    .map_err(guest::unverified)
                    .map_err(|reason| format!("{reason}. Logs: {logs}"))?;
                let kib = run.reclaimed * (observe::PAGE as u64 / 1024);
                println!(
                    "\nExample returned {}. Kest reclaimed {} private frames ({kib} KiB). 0 held, {} frames free.",
                    run.exit, run.reclaimed, run.available
                );
                println!("The kernel halted. Logs: {logs}");
                return Ok(());
            }
            if let Some(name) = fault {
                guest::confirm_fault(&outcome.records, &bundle, name, &build::build_id(&kernel)?)
                    .map_err(|reason| format!("{reason}. Logs: {logs}"))?;
            }
            println!("\nThe kernel halted. Logs: {logs}");
            Ok(())
        }
        end => {
            let reason = match end {
                qemu::End::Failed(reason) => reason,
                _ => format!("the machine did not halt cleanly ({end:?})"),
            };
            let reason = if program {
                guest::unverified(reason)
            } else {
                reason
            };
            Err(format!("{reason}. Logs: {logs}").into())
        }
    }
}

fn cargo() -> Command {
    let mut cargo = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cargo.arg("--frozen");
    cargo
}

fn execute(command: &mut Command) -> Result<()> {
    let status = command
        .status()
        .map_err(|error| format!("cannot run {:?}: {error}", command.get_program()))?;
    if !status.success() {
        return Err(format!("{:?} ended with {status}", command.get_program()).into());
    }
    Ok(())
}
