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

unsafe extern "C" {
    fn fork() -> i32;
    fn _exit(code: i32) -> !;
    fn mprotect(at: *mut u8, bytes: usize, access: i32) -> i32;
}

const PAGE: usize = 4096;

/// Memory of which every second page can only be read. The system has to
/// remember each page on its own.
fn scattered() -> &'static mut [u8] {
    const READ: i32 = 1;
    const PAGES: usize = 600;
    let memory = vec![1; (PAGES + 1) * PAGE].leak();
    let first = memory.as_ptr().align_offset(PAGE);
    let memory = &mut memory[first..][..PAGES * PAGE];
    for page in memory.chunks_mut(PAGE).skip(1).step_by(2) {
        // SAFETY: Nobody writes to these pages, and the memory is never
        // given back.
        let result = unsafe { mprotect(page.as_mut_ptr(), PAGE, READ) };
        assert_eq!(result, 0);
    }
    memory
}

/// Copies this program, and the copies copy themselves, until there is no
/// room. Returns how many attempts were refused at the last.
fn copy_all(memory: &mut [u8]) -> i32 {
    // SAFETY: There is only one thread. A copy never returns to the caller.
    match unsafe { fork() } {
        0 => {
            // Now there is one more of these.
            for page in memory.chunks_mut(2 * PAGE) {
                page[0] = 2;
            }
            let code = copy_all(memory);
            // SAFETY: Nothing has to be cleaned up.
            unsafe { _exit(code) }
        }
        -1 => {
            // SAFETY: As above.
            (0..MANY).filter(|_| unsafe { fork() } == -1).count() as i32
        }
        _ => wait_for_any(),
    }
}

/// Returns the code of a copy.
fn wait_for_any() -> i32 {
    unsafe extern "C" {
        fn wait(status: *mut i32) -> i32;
    }
    let mut status = 0;
    // SAFETY: It points to a number.
    unsafe { wait(&mut status) };
    status >> 8
}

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
    println!("refused copies: {}", copy_all(&mut vec![0; 1 << 20]));
    // A refused copy leaves nothing behind that would add up.
    let memory = scattered();
    let refused = [(); 8].map(|()| copy_all(memory));
    println!("refused large ones: {refused:?}");
    println!("ate everything: {:?}", start("eat")?.wait()?.signal());
    for role in ["sleep", "spin", "spin"] {
        start(role)?;
    }
    println!("left three behind");
    Ok(())
}
