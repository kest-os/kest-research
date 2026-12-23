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
/// Link Linux programs statically so each fits in a single bundle entry.
const LINUX_TARGET: &str = "x86_64-unknown-linux-musl";
const HELP: &str = "\
Usage: cargo xtask COMMAND

Build and run
  build                   Build both images and the bundle in target/kest/
  run [PROGRAM] [--kvm]   Boot into the shell or PROGRAM in this terminal
                          Add --kvm to run on the host CPU
  debug                   Pause at boot and wait for GDB
  locate LOG IMAGE        Find the source line for a fatal report

Test
  test                    Run all four stages below
  test check              Check formatting, lints, docs and repository rules
  test host               Run tests on the host
  test guest [FILTER]     Boot QEMU scenarios whose names contain FILTER
  test repro              Check that a second build gives identical files
  test --against DIR      Run all stages and check for tests lost since DIR
  check                   Run the static checks only

Stress
  stress                  Check longer runs and test known mistakes
  stress FILTER           Only try mistakes matching FILTER";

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
        ["test", ..] => return Err(format!(
            "invalid command `{}`. Use `test`, `test --against DIR` or `test` with a stage (check, host, guest or repro)",
            arguments.join(" ")
        ).into()),
        _ => {
            return Err(format!(
                "invalid command `{}`. Run `cargo xtask` for help",
                arguments.join(" ")
            )
            .into());
        }
    }
    Ok(())
}

/// Services for the devices in [`qemu::BY_HAND`].
const SERVICES: &str = "user/init/services.txt";

fn prepare(program: Option<&str>) -> Result<(std::path::PathBuf, Vec<u8>)> {
    let root = env::current_dir()?;
    let programs = build::everyday(build::all_programs(&root, &[])?, program);
    if let Some(name) = program
        && !programs.iter().any(|file| file.name == name)
    {
        let names: Vec<&str> = programs.iter().map(|file| &file.name[..]).collect();
        return Err(format!(
            "unknown program `{name}`. Available programs: {}. Tests start with `check`.",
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
