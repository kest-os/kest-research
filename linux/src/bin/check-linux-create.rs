//! Two programs try to create the same new file. The shell can launch
//! them separately, or this program can start both as children.

use std::fs::{self, File};
use std::io::{self, Write};
use std::process::Command;
use std::time::{Duration, Instant};

const NAMES: usize = 300;
const RESULTS: [&str; 2] = ["first", "second"];

fn main() -> io::Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("first") => return compete(0),
        Some("second") => {
            compete(1)?;
            return verify();
        }
        Some("verify") => return verify(),
        Some("restart") => return restart(),
        Some(_) => panic!("expected first, second, verify or restart"),
        None => {}
    }

    let program = std::env::args().next().unwrap();
    let mut first = Command::new(&program).arg(RESULTS[0]).spawn()?;
    let mut second = Command::new(&program).arg(RESULTS[1]).spawn()?;
    assert!(first.wait()?.success());
    assert!(second.wait()?.success());
    for i in 0..NAMES {
        fs::remove_file(format!("claim-{i}"))?;
    }
    for path in RESULTS {
        fs::remove_file(path)?;
    }
    println!("check one-creator-per-name ok");
    println!("linux create: passed=1 failed=0");
    Ok(())
}

fn wait(peer: &str, bytes: usize) -> io::Result<()> {
    let start = Instant::now();
    loop {
        match fs::metadata(peer) {
            Ok(progress) if progress.len() >= bytes as u64 => return Ok(()),
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => assert!(
                start.elapsed() < Duration::from_secs(10),
                "waiting for {peer} at {bytes}"
            ),
        }
    }
}

fn compete(me: usize) -> io::Result<()> {
    let mut results = File::create(RESULTS[me])?;
    for i in 0..NAMES {
        // Each pair of bytes records readiness and the result. Wait for
        // the other program before trying each fresh name.
        let name = format!("claim-{i}");
        results.write_all(b"?")?;
        wait(RESULTS[1 - me], 2 * i + 1)?;
        let result = match File::create_new(name) {
            Ok(mut file) => {
                file.write_all(RESULTS[me].as_bytes())?;
                b"+"
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => b"-",
            Err(error) => return Err(error),
        };
        results.write_all(result)?;
    }
    // The store syncs all files. Wait until the last result is in it.
    if me == 1 {
        wait(RESULTS[0], 2 * NAMES)?;
        results.sync_all()?;
    }
    Ok(())
}

// A refusal after a successful sync leaves no changes to lose.
fn restart() -> io::Result<()> {
    let file = File::create_new("taken")?;
    file.sync_all()?;
    let refusal = File::create_new("taken").unwrap_err();
    assert_eq!(refusal.kind(), io::ErrorKind::AlreadyExists);
    println!("name already taken");
    let error = loop {
        match file.metadata() {
            Ok(facts) => assert_eq!(facts.len(), 0),
            Err(error) => break error,
        }
    };
    assert_eq!(error.raw_os_error(), Some(5), "expected EIO");
    File::open("taken")?.sync_all()?;
    println!("no changes lost");
    Ok(())
}

fn verify() -> io::Result<()> {
    let first = fs::read(RESULTS[0])?;
    let second = fs::read(RESULTS[1])?;
    for results in [&first, &second] {
        assert_eq!(results.len(), 2 * NAMES);
    }
    for i in 0..NAMES {
        let at = 2 * i + 1;
        let winner = match (first[at], second[at]) {
            (b'+', b'-') => RESULTS[0],
            (b'-', b'+') => RESULTS[1],
            (a, b) => panic!(
                "claim-{i}: expected one creator, got {} and {}",
                a as char, b as char
            ),
        };
        assert_eq!(fs::read(format!("claim-{i}"))?, winner.as_bytes());
    }
    println!("one creator for every name");
    Ok(())
}
