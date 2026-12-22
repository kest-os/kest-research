//! Messages from the first program.
//!
//! The console is one of the services that this program keeps alive, so it
//! must never wait for the console itself. It puts messages in a queue. A
//! second thread, which does nothing else, takes them out and waits for as
//! long as it takes. Messages that do not fit are dropped.

use core::fmt::{self, Write};
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use kest::console::Console;
use kest::object::{Budget, Channel, Space, sleep};
use kest::{Error, FOREVER, Result, rights, thread};

const BYTES: usize = 4096;
static QUEUE: [AtomicU8; BYTES] = [const { AtomicU8::new(0) }; BYTES];
/// Bytes ever put in and taken out. Only one thread changes each.
static WRITTEN: AtomicUsize = AtomicUsize::new(0);
static PRINTED: AtomicUsize = AtomicUsize::new(0);

/// How long the last messages may take before the machine stops anyway.
const PATIENCE: u64 = 500_000_000;

pub struct Log {
    /// Wakes the thread that prints.
    wake: Channel,
    /// Only used to wait.
    timer: Channel,
}

/// What the printing thread owns, by handle value.
static CONSOLE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

extern "C" fn print(wake: u64) -> ! {
    let wake = Channel::from_raw(wake);
    let console = Console::new(Channel::from_raw(CONSOLE.load(Ordering::Relaxed)));
    loop {
        let start = PRINTED.load(Ordering::Relaxed);
        let waiting = WRITTEN.load(Ordering::Acquire) - start;
        if waiting == 0 {
            if wake.receive(FOREVER).is_err() {
                kest::end_thread();
            }
            continue;
        }
        let mut chunk = [0; kest::console::CHUNK];
        let count = waiting.min(chunk.len());
        for (index, byte) in chunk[..count].iter_mut().enumerate() {
            *byte = QUEUE[(start + index) % BYTES].load(Ordering::Relaxed);
        }
        match console.write(&chunk[..count]) {
            // Print it again on the driver that takes over.
            Err(Error::Lost) => {}
            _ => PRINTED.store(start + count, Ordering::Release),
        }
    }
}

impl Log {
    /// Start printing to `console`.
    pub fn new(space: &Space, budget: &Budget, console: Channel) -> Result<Self> {
        let wake = budget.channel()?;
        CONSOLE.store(console.into_raw(), Ordering::Relaxed);
        thread::spawn(
            space,
            budget,
            print,
            wake.duplicate(rights::RECEIVE)?.into_raw(),
        )?;
        Ok(Self {
            wake,
            timer: budget.channel()?,
        })
    }

    /// Queue one line.
    pub fn line(&self, arguments: fmt::Arguments<'_>) {
        let mut writer = Writer(WRITTEN.load(Ordering::Relaxed));
        let complete = writeln!(writer, "init: {arguments}").is_ok();
        // Publish whole lines only.
        if complete {
            WRITTEN.store(writer.0, Ordering::Release);
            let _ = self.wake.signal(1);
        }
    }

    /// Give the last messages a chance to appear.
    pub fn finish(&self) {
        let end = kest::now() + PATIENCE;
        while PRINTED.load(Ordering::Acquire) != WRITTEN.load(Ordering::Relaxed)
            && kest::now() < end
        {
            sleep(&self.timer, 1_000_000);
        }
    }
}

struct Writer(usize);

impl Write for Writer {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for byte in text.bytes() {
            if self.0 - PRINTED.load(Ordering::Acquire) == BYTES {
                return Err(fmt::Error);
            }
            QUEUE[self.0 % BYTES].store(byte, Ordering::Relaxed);
            self.0 += 1;
        }
        Ok(())
    }
}
