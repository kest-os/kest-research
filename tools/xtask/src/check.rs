//! Static checks: everything that can be decided without running the
//! kernel.

use crate::{Result, TARGET, cargo, execute, rules};
use std::fs;

/// A named check. It prints nothing unless it fails.
pub type Step = (&'static str, fn() -> Result<()>);

pub const STEPS: [Step; 10] = [
    ("no third-party crates", dependencies),
    ("formatting", formatting),
    ("lints for host crates", host_lints),
    ("lints for the kernel", || kernel_lints(false)),
    ("lints for the test image", || kernel_lints(true)),
    ("documentation builds without warnings", documentation),
    ("links resolve", rules::links),
    ("test code stays in the test image", rules::test_gates),
    ("no dates or plan labels", rules::no_dates_or_plan_labels),
    ("one name per concept", rules::vocabulary),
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
    execute(cargo().args([
        "clippy",
        "--quiet",
        "--package",
        "kest-kernel-core",
        "--package",
        "xtask",
        "--all-targets",
        "--",
        "-Dwarnings",
    ]))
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
    execute(doc().args(["--package", "kest-kernel-core", "--package", "xtask"]))?;
    execute(doc().args(["--package", "kest-kernel", "--target", TARGET]))?;
    execute(
        doc()
            .args(["--package", "kest-kernel", "--target", TARGET])
            .args(["--features", "selftest"]),
    )
}
