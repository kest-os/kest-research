//! Starts more programs than there is room for. An ordinary Linux program.
//!
//! One uses up all memory. At the end some are left behind, and one of them
//! never makes a system call.

use std::io;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command};
use std::time::Duration;

/// More than Kest has room for.
const MANY: usize = 100;

fn start(role: &str) -> io::Result<Child> {
    let name = std::env::args().next().unwrap_or_default();
    Command::new(name).arg(role).spawn()
}

fn main() -> io::Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("sleep") => loop {
            std::thread::sleep(Duration::from_secs(100));
        },
        Some("spin") => loop {
            std::hint::spin_loop();
        },
        Some("eat") => {
            let mut eaten = Vec::new();
            loop {
                eaten.push(vec![1_u8; 1 << 20]);
            }
        }
        _ => {}
    }
    // Kest has less room for these than Linux. Being refused costs nothing.
    let long = "x".repeat(100_000);
    let mut error = None;
    for _ in 0..MANY {
        let mut command = Command::new(std::env::args().next().unwrap_or_default());
        error = Some(command.arg(&long).env("LONG", &long).exec().kind());
    }
    println!("too long: {error:?}");
    let mut children = Vec::new();
    let refused = loop {
        match start("sleep") {
            Ok(child) if children.len() < MANY => children.push(child),
            Ok(_) => break None,
            Err(error) => break Some(error.kind()),
        }
    };
    println!("started many: {}", children.len() > 20);
    println!("then: {refused:?}");
    for child in &mut children {
        child.kill()?;
        child.wait()?;
        // There is room for exactly one more.
        *child = start("sleep")?;
    }
    println!("and again: {:?}", start("sleep").err().map(|e| e.kind()));
    for mut child in children {
        child.kill()?;
        child.wait()?;
    }
    println!("ate everything: {:?}", start("eat")?.wait()?.signal());
    for role in ["sleep", "spin", "spin"] {
        start(role)?;
    }
    println!("left three behind");
    Ok(())
}
