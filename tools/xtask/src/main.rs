//! Developer commands for Kest. Run `cargo xtask` for the list.
//!
//! Kernel builds and tests use the same runner locally and in CI.
#![forbid(unsafe_code)]

mod build;
mod bundle;
mod check;
mod download;
mod elf;
mod limine;
mod locate;
mod observe;
mod qemu;
mod rules;
mod scenario;
mod sha256;
mod stress;
mod test;

use build::Image;
use qemu::Cpu;
use std::env;
use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Command, ExitCode};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

const TARGET: &str = "x86_64-unknown-none";
/// Its programs need no shared libraries, so each is a single file.
const LINUX_TARGET: &str = "x86_64-unknown-linux-musl";
const HELP: &str = "\
Usage: cargo xtask <command>

  run [PROGRAM] [--kvm]   Boot Kest with this terminal as its console
                          PROGRAM runs instead of the shell
                          --kvm uses this machine's CPU instead of emulation
  build                   Build both images and the bundle in target/kest/
  check                   Check formatting, lints, documentation and repository rules
  test                    Run the complete suite
  test --against DIR      Also require all tests from a base checkout
  test check              ... only the static checks
  test host               ... only the tests that run on this machine
  test guest [FILTER]     ... only the QEMU scenarios, optionally filtered by name
  test repro              ... only the reproducible-build comparison
  stress                  Simulate for longer and prove that known mistakes are caught
  stress FILTER           ... only the mistakes whose file or description contains this
  locate LOG IMAGE        Find the source line for a saved fatal report in its matching image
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
        ["run"] => boot(None, Cpu::Emulated)?,
        ["run", "--kvm"] => boot(None, Cpu::Host)?,
        ["run", program] => boot(Some(program), Cpu::Emulated)?,
        ["run", program, "--kvm"] | ["run", "--kvm", program] => boot(Some(program), Cpu::Host)?,
        ["build"] => build::all()?,
        ["check"] => check::all()?,
        ["stress"] => stress::run()?,
        ["stress", filter] => stress::mistakes(filter)?,
        ["locate", log, image] => {
            println!("{}", locate::run(Path::new(log), Path::new(image))?)
        }
        ["test"] => test::run(None, None, None)?,
        ["test", "--against", path] => test::run(None, None, Some(Path::new(path)))?,
        ["test", stage] if test::STAGES.contains(&stage) => test::run(Some(stage), None, None)?,
        ["test", "guest", filter] => test::run(Some("guest"), Some(filter), None)?,
        ["debug"] => {
            let (kernel, bundle) = prepare(None)?;
            qemu::debug(&kernel, &bundle)?
        }
        _ => return Err(format!("unsupported arguments {arguments:?}\n\n{HELP}").into()),
    }
    Ok(())
}

/// The services that init starts on the machine of [`qemu::BY_HAND`].
const SERVICES: &str = "user/init/services.txt";

fn prepare(program: Option<&str>) -> Result<(std::path::PathBuf, Vec<u8>)> {
    let root = env::current_dir()?;
    let programs = build::everyday(build::all_programs(&root, &[])?, program);
    if let Some(name) = program
        && !programs.iter().any(|file| file.name == name)
    {
        let names: Vec<&str> = programs.iter().map(|file| &file.name[..]).collect();
        let tests = "and the tests, whose names start with `check`";
        return Err(format!(
            "no program `{name}`. There are {}, {tests}",
            names.join(", ")
        )
        .into());
    }
    let bundle = build::bundle(
        &programs,
        program,
        &fs::read_to_string(root.join(SERVICES))?,
    )?;
    Ok((build::image(&root, Image::Kernel, &[])?, bundle))
}

fn boot(program: Option<&str>, cpu: Cpu) -> Result<()> {
    let (kernel, bundle) = prepare(program)?;
    qemu::interact(&qemu::Guest {
        name: "run",
        kernel: &kernel,
        bundle: Some(&bundle),
        memory_mib: qemu::MEMORY_MIB,
        cpus: qemu::CPUS,
        fault: None,
        cpu,
        devices: &qemu::BY_HAND,
    })
}

/// Directories in a checkout that hold no sources of it. Coding agents keep
/// checkouts of their own below `.claude`.
fn is_separate(name: &std::ffi::OsStr) -> bool {
    ["target", ".git", ".claude"]
        .iter()
        .any(|other| name == *other)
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
