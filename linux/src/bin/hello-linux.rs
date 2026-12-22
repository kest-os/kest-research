//! Greets whoever answers. An ordinary Linux program.
//!
//! With the argument `overflow` a thread uses up its stack instead. With
//! `slow` it waits a while without looking at the input.

use std::io::{BufRead, IsTerminal, Write};

unsafe extern "C" {
    fn poll(list: *mut u8, count: u64, milliseconds: i32) -> i32;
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

#[expect(unconditional_recursion, reason = "that is the point")]
fn deep(depth: u64) -> u64 {
    let room = std::hint::black_box([depth; 64]);
    deep(depth + 1) + room[63]
}
