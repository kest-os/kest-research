//! Run the writers as children here and on Linux, or start them separately
//! from the Kest shell and check the log again after restarting the store.

use std::fs::{self, File, OpenOptions};
use std::io::{self, IoSlice, Seek, Write};
use std::process::Command;
use std::time::{Duration, Instant};

const RECORDS: u32 = 1000;
const LOG: &str = "append-log";
const WRITERS: [&str; 2] = ["first", "second"];

fn main() -> io::Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("first") => return write(0),
        Some("second") => {
            write(1)?;
            wait(WRITERS[0], RECORDS + 1)?;
            return verify();
        }
        Some("verify") => return verify(),
        Some("interrupt") => return interrupt(),
        Some(_) => panic!("expected first, second, verify or interrupt"),
        None => {}
    }

    let program = std::env::args().next().unwrap();
    let mut first = Command::new(&program).arg(WRITERS[0]).spawn()?;
    let mut second = Command::new(&program).arg(WRITERS[1]).spawn()?;
    assert!(first.wait()?.success());
    assert!(second.wait()?.success());
    for path in [LOG, WRITERS[0], WRITERS[1]] {
        fs::remove_file(path)?;
    }
    println!("check concurrent-appends ok");
    println!("linux append: passed=1 failed=0");
    Ok(())
}

// Neither writer can finish a batch until both have started that batch.
fn wait(peer: &str, step: u32) -> io::Result<()> {
    let start = Instant::now();
    loop {
        match fs::metadata(peer) {
            Ok(progress) if progress.len() >= u64::from(step) => return Ok(()),
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => assert!(
                start.elapsed() < Duration::from_secs(10),
                "waiting for {peer} at {step}"
            ),
        }
    }
}

fn write(writer: usize) -> io::Result<()> {
    let mut log = OpenOptions::new().append(true).create(true).open(LOG)?;
    let progress = File::create(WRITERS[writer])?;
    for i in 0..RECORDS {
        if i % 25 == 0 {
            progress.set_len(u64::from(i + 1))?;
            wait(WRITERS[1 - writer], i + 1)?;
        }
        let record = record(writer, i);
        let written = if i % 2 == 0 {
            log.write(&record)?
        } else {
            log.write_vectored(&[IoSlice::new(&record[..4]), IoSlice::new(&record[4..])])?
        };
        assert_eq!(written, record.len());
    }
    log.sync_all()?;
    progress.set_len(u64::from(RECORDS + 1))
}

fn record(writer: usize, i: u32) -> [u8; 8] {
    let id = i * 2 + writer as u32;
    (u64::from(id) | (u64::from(!id) << 32)).to_le_bytes()
}

fn verify() -> io::Result<()> {
    let log = fs::read(LOG)?;
    assert_eq!(
        log.len(),
        2 * RECORDS as usize * 8,
        "bytes after both syncs"
    );
    let mut next = [0; 2];
    for &bytes in log.as_chunks::<8>().0 {
        let writer = usize::from(bytes[0] & 1);
        assert_eq!(bytes, record(writer, next[writer]));
        next[writer] += 1;
    }
    assert_eq!(next, [RECORDS; 2]);
    println!("both writers' 2000 records appear exactly once");
    Ok(())
}

// On Kest one append can fill the transfer buffer. Stop the store with
// more appends pending and check that the old descriptor stays lost.
fn interrupt() -> io::Result<()> {
    const BUFFER: usize = 1 << 16;
    let mut log = OpenOptions::new().append(true).create(true).open(LOG)?;
    let bytes = vec![7; BUFFER + 1];
    assert_eq!(log.write(&bytes)?, BUFFER);
    let parts = [
        IoSlice::new(b"x"),
        IoSlice::new(&bytes),
        IoSlice::new(b"tail"),
    ];
    assert_eq!(log.write_vectored(&parts)?, BUFFER);
    assert_eq!(log.stream_position()?, 2 * BUFFER as u64);
    log.sync_all()?;
    let mut expected = vec![7; 2 * BUFFER];
    expected[BUFFER] = b'x';
    assert!(fs::read(LOG)? == expected);

    assert_eq!(log.write(b"pending")?, 7);
    println!("appends pending");
    loop {
        match log.write(b"more") {
            Ok(n) => assert_eq!(n, 4),
            Err(error) => {
                assert_eq!(error.raw_os_error(), Some(5), "expected EIO");
                break;
            }
        }
    }
    assert_eq!(log.write(b"lost").unwrap_err().raw_os_error(), Some(5));
    assert!(fs::read(LOG)? == expected);
    println!("only the synced prefix survived");
    Ok(())
}
