//! Developer commands for Kest. Run `cargo xtask` for the list.
//!
//! Kernel builds and tests use the same runner locally and in CI.
#![forbid(unsafe_code)]

mod build;
mod check;
mod frames;
mod guest;
mod limine;
mod observe;
mod qemu;
mod rules;
mod search;
mod sha256;
mod stress;
mod test;

use build::{Example, Image};
use guest::prompt::Command as Choice;
use std::env;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

const TARGET: &str = "x86_64-unknown-none";
const HELP: &str = "\
Usage: cargo xtask <command>

  check                   Check formatting, lints, documentation and repository rules
  build                   Build both images and both example programs in target/kest/
  run                     Boot the kernel in QEMU and show how it uses memory
  run example             Run the assembly example in QEMU and show its result
  run rust                Run the Rust example in QEMU and show its result
  run native FILE         Run a trusted KEX2 file with private working memory
  run program FILE        Run a trusted KEX1 file and verify its stop and frame release
  run project FILE OBJECT [--output] [--virtio]
                          Read a frozen object of up to 32 KiB through an isolated provider
  run prompt              Run two commands in a user-mode prompt (f faults, r returns 42)
  run prompt A B [C]      Choose supplied KEX1 programs by number in one boot
                          Add --input FILE after a program to grant it a read-only snapshot
                          Add --output to allow up to 64 bytes of output per launch
  run recovery            Stop a user loop, reclaim its frames and run the example in one boot
  run test-image [FAULT]  Boot the test image: run its checks, or trigger one fault
  locate LOG IMAGE        Find the source line for a saved fatal report in its matching image
  test                    Run the complete suite
  test --against DIR      Also require all tests from a base checkout
  test check              ... only the static checks
  test host               ... only the unit tests that run on this machine
  test guest [FILTER]     ... only the QEMU scenarios, optionally filtered by name
  test repro              ... only the reproducible-build comparison
  frames                  Compare frame searches on the host and save the requests
  frames bench            Time checked searches and compare image code sizes
  frames replay TRACE     Check both searches against one saved workload
  frames reduce TRACE     Print a shorter trace with the same ownership failure
  tinycc ARCHIVE          Compile and inspect tick on Kest, then link and test it on Linux
  search ARCHIVE          Compare native search with sbase-0.1.tar.gz on Linux and Kest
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
        ["frames"] => frames::run(None)?,
        ["frames", "bench"] => execute(build::optimized().args([
            "run",
            "--quiet",
            "--profile",
            build::PROFILE,
            "-p",
            "xtask",
            "--",
            "frames",
            "bench",
            "--optimized",
        ]))?,
        ["frames", "bench", "--optimized"] if !cfg!(debug_assertions) => frames::bench::run()?,
        ["frames", "replay", trace] => frames::run(Some(Path::new(trace)))?,
        ["frames", "reduce", trace] => frames::reduce(Path::new(trace))?,
        ["tinycc", archive] => guest::result::tinycc::run(Path::new(archive))?,
        ["search", archive] => search::run(Path::new(archive))?,
        ["build"] => build::all()?,
        ["locate", log, image] => {
            println!("{}", guest::locate::run(Path::new(log), Path::new(image))?)
        }
        ["run"] => kernel(Image::Kernel)?,
        ["run", "example"] => boot(Run::Example(Example::Assembly))?,
        ["run", "rust"] => boot(Run::Example(Example::Rust))?,
        ["run", "native", file] => {
            let (verified, logs) = run_scenario(guest::native::supplied(fs::File::open(file)?)?)?;
            println!("{} Logs: {}", verified.summaries[0], logs.display());
        }
        ["run", "program", file] => boot(Run::Program(Path::new(file)))?,
        ["run", "project", file, object, ref flags @ ..]
            if matches!(
                flags,
                [] | ["--output"]
                    | ["--virtio"]
                    | ["--output", "--virtio"]
                    | ["--virtio", "--output"]
            ) =>
        {
            let file = guest::read_program(fs::File::open(file)?)?;
            let object = guest::read_file(fs::File::open(object)?, guest::project::LIMIT)?;
            let case = guest::project::scenario(
                "run-project",
                &file,
                object,
                flags.contains(&"--output"),
                None,
                if flags.contains(&"--virtio") {
                    guest::project::Source::Virtio
                } else {
                    guest::project::Source::Serial
                },
            )?;
            let (verified, logs) = run_scenario(case)?;
            println!(
                "{}\nLogs: {}",
                verified.summaries.join("\n"),
                logs.display()
            );
        }
        ["run", "prompt", ref files @ ..] => prompt(files)?,
        ["run", "recovery"] => recovery()?,
        ["run", "test-image"] => kernel(Image::TestImage)?,
        ["run", "test-image", fault] => boot(Run::Fault(fault))?,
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

fn choices<'a>(paths: &[&'a str]) -> Result<Vec<Choice<&'a str>>> {
    let mut args = paths.iter().copied().peekable();
    let mut choices = Vec::new();
    while let Some(file) = args.next() {
        if file.starts_with("--") {
            return Err(format!("unexpected option {file}").into());
        }
        let mut input = None;
        let mut output = false;
        while let Some(option) = args.next_if(|arg| arg.starts_with("--")) {
            match option {
                "--input" if input.is_none() => {
                    input = Some(
                        args.next_if(|arg| !arg.starts_with("--"))
                            .ok_or("missing file after --input")?,
                    );
                }
                "--output" if !output => output = true,
                _ => return Err(format!("unexpected option {option}").into()),
            }
        }
        choices.push(Choice {
            file,
            input,
            output,
        });
    }
    if !matches!(choices.len(), 0 | 2 | 3) {
        return Err("supply two or three prompt commands".into());
    }
    Ok(choices)
}

#[test]
fn a_snapshot_must_follow_exactly_one_prompt_choice() {
    let choice = |file, input| Choice {
        file,
        input,
        output: false,
    };
    assert_eq!(
        choices(&["a", "--input", "x", "a", "b", "--input", "y"]).unwrap(),
        [
            choice("a", Some("x")),
            choice("a", None),
            choice("b", Some("y"))
        ]
    );
    assert_eq!(
        choices(&["a", "b"]).unwrap(),
        [choice("a", None), choice("b", None)]
    );
    assert!(choices(&[]).unwrap().is_empty());
    let granted = || Choice {
        file: "a",
        input: Some("x"),
        output: true,
    };
    assert_eq!(
        choices(&[
            "a", "--output", "--input", "x", "a", "a", "--input", "x", "--output"
        ])
        .unwrap(),
        [granted(), choice("a", None), granted()]
    );
    for bad in [
        &["a"][..],
        &["a", "b", "c", "d"],
        &["--input", "x", "a", "b"],
        &["a", "b", "--input"],
        &["a", "--input", "x", "--input", "y", "b"],
        &["a", "--input", "x"],
        &["--output", "a", "b"],
        &["a", "--output", "--output", "b"],
        &["a", "--input", "--output", "b"],
    ] {
        assert!(choices(bad).is_err(), "{bad:?}");
    }
}

fn child_output(bytes: &[u8]) -> String {
    format!("Child output \"{}\"", bytes.escape_ascii())
}

#[test]
fn child_bytes_stay_inside_one_quoted_line() {
    assert_eq!(
        child_output(b"Hi\r\nkest: halt\x1b[2J\0\xff\\\""),
        r#"Child output "Hi\r\nkest: halt\x1b[2J\x00\xff\\\"""#
    );
}

fn prompt(paths: &[&str]) -> Result<()> {
    use std::io::{self, Read, Write};
    use std::sync::mpsc;
    use std::time::Duration;

    let paths = choices(paths)?;
    let files = paths
        .iter()
        .map(|choice| {
            let file = guest::read_program(fs::File::open(choice.file)?)?;
            let input = choice
                .input
                .map(|name| guest::read_file(fs::File::open(name)?, guest::prompt::SESSION_BYTES))
                .transpose()?;
            Ok(Choice {
                file,
                input,
                output: choice.output,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let (name, image, bundle) = if files.is_empty() {
        (
            "program-prompt",
            Image::TestImage,
            fs::read("boot/bundle.txt")?,
        )
    } else {
        ("run-prompt", Image::Kernel, guest::prompt::bundle(&files)?)
    };
    let root = env::current_dir()?;
    let kernel = build::image(&root, image, &[])?;
    let layout = observe::Layout::read(&fs::read(&kernel)?)?;
    let logs = root.join(build::OUTPUT).join("guests").join(name);
    let limit = files.len().max(2);
    // Keep terminal input off the serial reader. An idle terminal
    // must not prevent the runner from observing the guest timeout.
    let (send, recv) = mpsc::sync_channel(0);
    std::thread::spawn(move || {
        let mut input = io::stdin().lock().bytes();
        for _ in 0..limit {
            let Some(Ok(byte)) = input.find(|c| !matches!(c, Ok(b'\r' | b'\n'))) else {
                break;
            };
            if send.send(byte).is_err() {
                break;
            }
        }
    });
    if paths.is_empty() {
        println!("Two commands. Type f to fault or r to return 42, then press Enter.");
    } else {
        for (index, choice) in paths.iter().enumerate() {
            let suffix = choice
                .input
                .map_or_else(String::new, |name| format!(" --input {name}"));
            let output = if choice.output { " --output" } else { "" };
            println!("  {}  {}{suffix}{output}", index + 1, choice.file);
        }
        println!("Choose {limit} commands by number, pressing Enter after each.");
    }
    let mut child = false;
    let mut pending = false;
    let mut available = None;
    let verified = guest::prompt::run(
        &qemu::Guest {
            name,
            loader: &limine::loader()?,
            kernel: &kernel,
            bundle: Some(&bundle),
            purpose: if files.is_empty() {
                qemu::Purpose::Data
            } else {
                qemu::Purpose::Session
            },
            clock: qemu::Clock::Host,
            memory_mib: qemu::MEMORY_MIB,
            disk: None,
            test: files
                .is_empty()
                .then_some(qemu::Test::Check("program-prompt")),
        },
        &layout,
        &files,
        None,
        |bytes| println!("{}", child_output(bytes)),
        |record| {
            if record.starts_with("prompt root=") {
                available = record
                    .split_once(" available=")
                    .and_then(|(_, n)| n.parse().ok());
            }
            if pending && (record.starts_with("prompt input ticks=") || record == "exit value=0") {
                println!("Unknown command. No child launched.");
                pending = false;
            }
            if record.starts_with("prompt input ticks=") {
                print!("kest> ");
                io::stdout().flush()?;
                let byte = recv.recv_timeout(Duration::from_secs(31)).ok();
                pending = byte.is_some();
                return Ok(byte);
            }
            if record.starts_with("child id=") {
                pending = false;
                child = true;
            }
            if let Some(reason) = record.strip_prefix("child refused reason=") {
                pending = false;
                println!("Launch refused ({reason}).");
            }
            if child {
                if let Some(vector) = record.strip_prefix("program fault vector=") {
                    println!("Child faulted on vector {vector}.");
                }
                if let Some(value) = record.strip_prefix("exit value=") {
                    println!("Child returned {value}.");
                }
                if record == "stopped reason=deadline" {
                    println!("Child reached its deadline.");
                }
                if record.starts_with("reclaimed frames=") {
                    let held = available
                        .and_then(|before| guest::prompt::remaining(before, record))
                        .ok_or("inconsistent child frame counts")?;
                    println!("{held} child frames remain charged.");
                    child = false;
                }
            }
            if record.starts_with("session stopped ") {
                println!("{record}");
            }
            Ok(None)
        },
    )
    .map_err(|failure| format!("{}. Logs: {}", failure.reason, logs.display()))?;
    println!("{}", verified.summaries[0]);
    Ok(())
}

/// Show records as they arrive and summaries only after the same checks as CI.
fn run_scenario(scenario: guest::Scenario) -> Result<(guest::Verified, PathBuf)> {
    let root = env::current_dir()?;
    let kernel = build::image(&root, scenario.image, &[])?;
    let logs = root.join(build::OUTPUT).join("guests").join(&scenario.name);
    let verified = scenario
        .run(
            &limine::loader()?,
            &kernel,
            &build::build_id(&kernel)?,
            &observe::Layout::read(&fs::read(&kernel)?)?,
            |record| println!("kest: {record}"),
        )
        .map_err(|failure| format!("{}. Logs: {}", failure.reason, logs.display()))?;

    Ok((verified, logs))
}

fn kernel(image: Image) -> Result<()> {
    let (boot, logs) = run_scenario(guest::boot("run", image, fs::read("boot/bundle.txt")?))?;
    println!("\n{}\n", boot.summaries.join("\n"));
    println!("The kernel halted. Logs: {}", logs.display());
    Ok(())
}

fn recovery() -> Result<()> {
    let root = env::current_dir()?;
    let example = fs::read(build::example(&root, Example::Assembly, &[])?)?;
    println!("Booting the test image in QEMU with a user loop and the example.\n");
    let (verified, logs) = run_scenario(guest::recovery(&example))?;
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
    Example(Example),
    Program(&'a Path),
    Fault(&'a str),
}

/// Boot one image and show the kernel's records as they arrive.
fn boot(mode: Run<'_>) -> Result<()> {
    let root = env::current_dir()?;
    let supplied = matches!(mode, Run::Program(_));
    let (image, bundle, fault) = match mode {
        Run::Example(kind) => (
            Image::Kernel,
            fs::read(build::example(&root, kind, &[])?)?,
            None,
        ),
        Run::Program(file) => (
            Image::Kernel,
            guest::read_program(fs::File::open(file)?)?,
            None,
        ),
        Run::Fault(name) => (Image::TestImage, fs::read("boot/bundle.txt")?, Some(name)),
    };
    let program = fault.is_none();
    let kernel = build::image(&root, image, &[])?;
    let guest = qemu::Guest {
        name: if supplied { guest::SUPPLIED } else { "run" },
        loader: &limine::loader()?,
        kernel: &kernel,
        bundle: Some(&bundle),
        purpose: if program {
            qemu::Purpose::Program
        } else {
            qemu::Purpose::Data
        },
        clock: if program {
            qemu::Clock::Instructions
        } else {
            qemu::Clock::Host
        },
        memory_mib: qemu::MEMORY_MIB,
        disk: None,
        test: fault.map(qemu::Test::Fault),
    };
    let mut observed = None;
    let outcome = qemu::boot(
        &guest,
        |record| println!("kest: {record}"),
        |monitor, dump, records| {
            if supplied {
                observed = Some(guest::inspect_supplied(&guest, monitor, dump, records)?);
            }
            Ok(())
        },
    )?;
    let logs = outcome.directory.display();
    match outcome.end {
        qemu::End::Halted => {
            if supplied {
                let summary = observed
                    .ok_or_else(|| "missing program observation".to_owned())
                    .and_then(|(stop, counts)| {
                        guest::confirm_supplied(&outcome.records, &bundle, stop, counts)
                    })
                    .map_err(guest::unverified)
                    .map_err(|reason| format!("{reason}. Logs: {logs}"))?;
                println!("\n{summary}");
            } else if program {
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
