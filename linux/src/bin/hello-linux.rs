//! Greets whoever answers. An ordinary Linux program.
//!
//! With the argument `overflow` a thread uses up its stack instead. With
//! `slow` it waits a while without looking at the input, and with `eager` it
//! looks all the time and never waits. With `forgetful` it drops a line that
//! arrived before it reads.

use std::fs::OpenOptions;
use std::io::{BufRead, ErrorKind, IsTerminal, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::Duration;

unsafe extern "C" {
    fn poll(list: *mut u8, count: u64, milliseconds: i32) -> i32;
    fn tcgetattr(file: i32, attributes: *mut [u32; 16]) -> i32;
    fn tcsetattr(file: i32, when: i32, attributes: *const [u32; 16]) -> i32;
}

fn main() -> std::io::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("slow") {
        // Another thread reads meanwhile, so that something arrives.
        let reader = std::thread::spawn(|| std::io::stdin().lines().next());
        println!("Type something.");
        let start = std::time::Instant::now();
        // SAFETY: An empty list needs no memory.
        let ready = unsafe { poll(std::ptr::null_mut(), 0, 700) };
        let enough = start.elapsed().as_millis() >= 700;
        println!("ready: {ready}, waited long enough: {enough}");
        println!("typed: {:?}", reader.join().unwrap().unwrap()?);
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("forgetful") {
        const INPUT: u64 = 1 << 32;
        const DROP_INPUT: i32 = 2;
        let mut attributes = [0; 16];
        println!("Forget this.");
        // SAFETY: The list has one entry, and the attributes fit.
        let left = unsafe {
            let mut list = [INPUT, 0];
            assert_eq!(poll(list.as_mut_ptr().cast(), 1, -1), 1);
            assert_eq!(tcgetattr(0, &mut attributes), 0);
            assert_eq!(tcsetattr(0, DROP_INPUT, &attributes), 0);
            poll(list.as_mut_ptr().cast(), 1, 0)
        };
        println!("left: {left}");
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("eager") {
        return eager();
    }
    if std::env::args().nth(1).as_deref() == Some("overflow") {
        let thread = std::thread::Builder::new().name("deep".into());
        let result = thread.spawn(|| deep(1))?.join();
        println!("it came back: {result:?}");
    }
    let input = std::io::stdin();
    print!("Who is there? ");
    std::io::stdout().flush()?;
    let mut name = String::new();
    if input.lock().read_line(&mut name)? == 0 {
        println!("Nobody.");
    } else {
        println!("Hello {}, this is Linux.", name.trim());
    }
    println!("terminal: {}", input.is_terminal());
    Ok(())
}

fn eager() -> std::io::Result<()> {
    const DO_NOT_WAIT: i32 = 0x800;
    const READABLE: u64 = 1;
    let pause = || std::thread::sleep(Duration::from_millis(5));
    let mut options = OpenOptions::new();
    let mut terminal = options
        .read(true)
        .custom_flags(DO_NOT_WAIT)
        .open("/dev/tty")?;
    let mut bytes = [0; 64];
    println!("Read this.");
    let count = loop {
        match terminal.read(&mut bytes) {
            Err(error) if error.kind() == ErrorKind::WouldBlock => pause(),
            result => break result?,
        }
    };
    println!("read: {}", bytes[..count].escape_ascii());
    println!("Look for this.");
    let mut entry = (terminal.as_raw_fd() as u64 | READABLE << 32).to_le_bytes();
    // SAFETY: The list has one entry.
    while unsafe { poll(entry.as_mut_ptr(), 1, 0) } == 0 {
        pause();
    }
    let count = terminal.read(&mut bytes)?;
    println!("found: {}", bytes[..count].escape_ascii());
    Ok(())
}

#[expect(unconditional_recursion, reason = "that is the point")]
fn deep(depth: u64) -> u64 {
    let room = std::hint::black_box([depth; 64]);
    deep(depth + 1) + room[63]
}
