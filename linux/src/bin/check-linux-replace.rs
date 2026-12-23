//! Compare an open document with the name that used to lead to it.

use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::process::Command;
use std::time::{Duration, Instant};

fn main() -> io::Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("read") => return read(),
        Some("change") => return change(),
        Some("verify") => return verify(),
        Some(_) => panic!("expected read, change or verify"),
        None => {}
    }
    let program = std::env::args().next().unwrap();
    let mut reader = Command::new(&program).arg("read").spawn()?;
    let mut writer = Command::new(&program).arg("change").spawn()?;
    assert!(writer.wait()?.success());
    assert!(reader.wait()?.success());
    verify()?;
    for path in ["ready", "changed", "document", "removed"] {
        fs::remove_file(path)?;
    }
    println!("check readers-keep-replaced-and-removed-files ok");
    println!("linux replace: passed=1 failed=0");
    Ok(())
}

fn wait(marker: &str) -> io::Result<()> {
    let start = Instant::now();
    while !fs::exists(marker)? {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "waiting for {marker}"
        );
    }
    Ok(())
}

fn read() -> io::Result<()> {
    fs::write("document", "old")?;
    fs::write("removed", "gone")?;
    let mut old = File::open("document")?;
    let mut copy = old.try_clone()?;
    let mut removed = File::open("removed")?;
    let mut another = File::open("removed")?;
    File::create("ready")?;
    wait("changed")?;

    assert_eq!(fs::read("document")?, b"replacement");
    assert_eq!(
        File::open("removed").unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    fs::write("removed", "other")?;
    File::open("removed")?.sync_all()?;
    check(&mut old, b"old version")?;
    check(&mut removed, b"gone")?;
    drop(old);
    drop(removed);
    check(&mut copy, b"old version")?;
    check(&mut another, b"gone")?;
    println!("open readers kept both files");
    Ok(())
}

fn check(file: &mut File, expected: &[u8]) -> io::Result<()> {
    file.rewind()?;
    let mut found = Vec::new();
    file.read_to_end(&mut found)?;
    assert_eq!(found, expected);
    assert_eq!(file.metadata()?.len(), expected.len() as u64);
    Ok(())
}

fn change() -> io::Result<()> {
    wait("ready")?;
    // An open-time copy would miss this write.
    File::options()
        .append(true)
        .open("document")?
        .write_all(b" version")?;
    fs::write("next", "replacement")?;
    fs::rename("next", "document")?;
    fs::remove_file("removed")?;
    File::create("changed")?.sync_all()
}

fn verify() -> io::Result<()> {
    assert_eq!(fs::read("document")?, b"replacement");
    assert_eq!(fs::read("removed")?, b"other");
    assert!(!fs::exists("next")?);
    println!("new readers found only the new files");
    Ok(())
}
