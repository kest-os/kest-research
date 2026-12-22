//! Static checks: everything that can be decided without running the
//! kernel.

use crate::{LINUX_TARGET, Result, TARGET, cargo, execute, rules};
use std::fs;

/// A named check. It prints nothing unless it fails.
pub type Step = (&'static str, fn() -> Result<()>);

pub const STEPS: [Step; 9] = [
    ("no third-party crates", dependencies),
    ("formatting", formatting),
    ("lints for host crates", host_lints),
    ("lints for the kernel", || kernel_lints(false)),
    ("lints for the test image", || kernel_lints(true)),
    ("lints for user programs", user_lints),
    ("lints for Linux programs", linux_lints),
    ("documentation builds without warnings", documentation),
    ("repository rules", rules::check),
];

pub fn all() -> Result<()> {
    for (name, step) in STEPS {
        step().map_err(|error| format!("{name}: {error}"))?;
    }
    Ok(())
}

/// Every package in the lockfile must come from this repository. Kest has
/// no third-party crates, and adding the first one is a deliberate decision
/// that has to change this check.
fn dependencies() -> Result<()> {
    let lock = fs::read_to_string("Cargo.lock")?;
    let external: Vec<&str> = lock
        .lines()
        .filter(|line| line.starts_with("source = "))
        .collect();
    if !external.is_empty() {
        return Err(format!(
            "Cargo.lock names external sources:\n{}",
            external.join("\n")
        )
        .into());
    }
    Ok(())
}

fn formatting() -> Result<()> {
    execute(cargo().args(["fmt", "--all", "--check"]))
}

fn host_lints() -> Result<()> {
    execute(cargo().args(["clippy", "--quiet", "--all-targets", "--", "-Dwarnings"]))
}

fn user_lints() -> Result<()> {
    // Test targets would need the standard library.
    let mut clippy = cargo();
    clippy.args(["clippy", "--quiet", "--workspace", "--lib", "--bins"]);
    clippy.args(["--exclude", "kest-kernel"]);
    clippy.args([
        "--exclude",
        "xtask",
        "--exclude",
        "linux-programs",
        "--target",
        TARGET,
        "--profile",
        "user",
    ]);
    execute(clippy.args(["--target-dir", "target/user", "--", "-Dwarnings"]))
}

fn linux_lints() -> Result<()> {
    let mut clippy = cargo();
    clippy.args(["clippy", "--quiet", "--package", "linux-programs"]);
    clippy.args(["--target", LINUX_TARGET, "--profile", "linux"]);
    execute(clippy.args(["--target-dir", "target/user", "--", "-Dwarnings"]))
}

fn kernel_lints(test_image: bool) -> Result<()> {
    let mut clippy = cargo();
    clippy.args(["clippy", "--quiet", "--package", "kest-kernel"]);
    clippy.args(["--target", TARGET, "--profile", "kernel"]);
    if test_image {
        clippy.args(["--features", "selftest"]);
    }
    execute(clippy.args(["--", "-Dwarnings"]))
}

/// Build the documentation of every crate, private items included. A broken
/// reference between items is a warning, and a warning is an error.
fn documentation() -> Result<()> {
    let doc = || {
        let mut doc = cargo();
        doc.env("RUSTDOCFLAGS", "-Dwarnings").args([
            "doc",
            "--quiet",
            "--no-deps",
            "--document-private-items",
        ]);
        doc
    };
    execute(&mut doc())?;
    execute(doc().args(["--package", "kest-kernel", "--target", TARGET]))?;
    execute(
        doc()
            .args(["--package", "kest-kernel", "--target", TARGET])
            .args(["--features", "selftest"]),
    )
}
