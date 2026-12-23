//! Exercise the Linux server's process and memory limits. Leave some
//! children running, including two busy loops, to check that the server
//! can still stop them when their parent exits.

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

/// Alternate permissions so adjacent pages cannot share a region.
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

/// Fork recursively until the server refuses a child. Count repeated
/// failures at that depth.
fn copy_all(memory: &mut [u8]) -> i32 {
    // SAFETY: There is only one thread. A copy never returns to the caller.
    match unsafe { fork() } {
        0 => {
            // Write to each writable page so the child needs a private copy.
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
    // Repeated failed launches must leave room to start a smaller program.
    let long = "x".repeat(100_000);
    let mut error = None;
    for _ in 0..MANY {
        let mut command = Command::new(std::env::args().next().unwrap_or_default());
        error = Some(command.arg(&long).env("LONG", &long).exec().kind());
    }
    println!("oversized argument list: {error:?}");
    let mut children = Vec::new();
    let refused = loop {
        match start("sleep") {
            Ok(child) if children.len() < MANY => children.push(child),
            Ok(_) => break None,
            Err(error) => break Some(error.kind()),
        }
    };
    println!("started over 20 children: {}", children.len() > 20);
    println!("next spawn: {refused:?}");
    for child in &mut children {
        child.kill()?;
        child.wait()?;
        // There is room for exactly one more.
        *child = start("sleep")?;
    }
    println!(
        "spawn after replacing each child: {:?}",
        start("sleep").err().map(|e| e.kind())
    );
    for mut child in children {
        child.kill()?;
        child.wait()?;
    }
    println!("failed forks: {}", copy_all(&mut vec![0; 1 << 20]));
    // Repeating the same test exposes resources left behind by a failed fork.
    let memory = scattered();
    let refused = [(); 8].map(|()| copy_all(memory));
    println!("failed forks with fragmented memory: {refused:?}");
    println!(
        "signal after exhausting memory: {:?}",
        start("eat")?.wait()?.signal()
    );
    for role in ["sleep", "spin", "spin"] {
        start(role)?;
    }
    println!("exiting with three children still running");
    Ok(())
}
