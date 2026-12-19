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

use build::Image;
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
  build                   Build both images and the example program in target/kest/
  run                     Boot the kernel in QEMU and print what it reports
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
        ["run"] => boot(Image::Kernel, None)?,
        ["run", "test-image"] => boot(Image::TestImage, None)?,
        ["run", "test-image", fault] => boot(Image::TestImage, Some(fault))?,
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

/// Boot one image and show the kernel's records as they arrive.
fn boot(image: Image, fault: Option<&str>) -> Result<()> {
    let kernel = build::image(&env::current_dir()?, image, &[])?;
    let bundle = fs::read("boot/bundle.txt")?;
    let guest = qemu::Guest {
        name: "run",
        loader: &limine::loader()?,
        kernel: &kernel,
        bundle: Some(&bundle),
        program: false,
        memory_mib: qemu::MEMORY_MIB,
        fault,
    };
    let outcome = qemu::boot(
        &guest,
        |record| println!("kest: {record}"),
        |_, _, _| Ok(()),
    )?;
    let logs = outcome.directory.display();
    match outcome.end {
        qemu::End::Halted => {
            if let Some(name) = fault {
                guest::confirm_fault(&outcome.records, &bundle, name, &build::build_id(&kernel)?)
                    .map_err(|reason| format!("{reason}. Logs: {logs}"))?;
            }
            println!("\nThe kernel halted. Logs: {logs}");
            Ok(())
        }
        end => Err(format!("the machine did not halt cleanly ({end:?}). Logs: {logs}").into()),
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
