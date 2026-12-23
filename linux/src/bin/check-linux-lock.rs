//! The same two programs run as children or in separate launches.

use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::process::Command;
use std::time::{Duration, Instant};

fn main() -> io::Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("hold") => return hold(),
        Some("try") => return compete(),
        Some("stay") => {
            let file = File::create("locked")?;
            file.lock()?;
            println!("holding the lock");
            loop {
                std::thread::park();
            }
        }
        Some("wait") => {
            let file = File::open("locked")?;
            busy(&file);
            println!("waiting for the lock");
            file.lock()?;
            return Ok(());
        }
        Some(_) => panic!("expected hold, try, stay or wait"),
        None => {}
    }
    let program = std::env::args().next().unwrap();
    let mut holder = Command::new(&program).arg("hold").spawn()?;
    let mut contender = Command::new(&program).arg("try").spawn()?;
    assert!(contender.wait()?.success());
    assert!(holder.wait()?.success());
    fs::remove_file("locked")?;
    println!("check only-one-exclusive-lock ok");
    println!("linux lock: passed=1 failed=0");
    Ok(())
}

// Both programs can append even while the lock is held. Each byte
// tells the other program it can take its next turn.
fn wait(bytes: u64) -> io::Result<()> {
    let start = Instant::now();
    loop {
        match fs::metadata("locked") {
            Ok(progress) if progress.len() == bytes => return Ok(()),
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => assert!(
                start.elapsed() < Duration::from_secs(10),
                "waiting for {bytes} bytes"
            ),
        }
    }
}

fn hold() -> io::Result<()> {
    let mut file = File::options()
        .create_new(true)
        .append(true)
        .open("locked")?;
    file.lock()?;
    let mut copy = file.try_clone()?;
    file.write_all(b"a")?;
    wait(2)?;
    drop(file);
    copy.write_all(b"b")?;
    wait(4)?;
    copy.unlock()?;
    copy.write_all(b"c")?;
    wait(6)?;
    copy.lock()?;
    copy.write_all(b"d")?;
    wait(8)?;
    drop(copy);
    // Stay alive until the other program proves the last close was enough.
    let mut signal = File::options().append(true).open("locked")?;
    signal.write_all(b"e")?;
    wait(10)
}

fn busy(file: &File) {
    assert!(
        matches!(file.try_lock(), Err(TryLockError::WouldBlock)),
        "expected a busy lock"
    );
    assert!(matches!(
        file.try_lock_shared(),
        Err(TryLockError::WouldBlock)
    ));
}

fn compete() -> io::Result<()> {
    wait(1)?;
    let mut file = File::options().append(true).open("locked")?;
    for turn in 0..5 {
        wait(2 * turn + 1)?;
        match turn {
            2 | 4 => {
                file.try_lock().expect("the holder released the lock");
                file.unlock()?;
            }
            _ => busy(&file),
        }
        file.write_all(b"+")?;
    }
    println!("exclusive lock passed between programs");
    Ok(())
}
