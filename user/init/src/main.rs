//! The first program.
//!
//! It receives the whole machine from the kernel and passes on only what
//! each program needs: the console driver gets the serial port, everything
//! else gets a console to talk to. It restarts the driver if it ends. When
//! the main program ends, it stops the machine with that program's code.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, Ordering};
use kest::bundle::{self, INIT_BUNDLE};
use kest::console::{NAME, set_output};
use kest::launch::Launch;
use kest::object::{Budget, Channel, Machine, Memory, Message, Space};
use kest::{FOREVER, PAGE, Result, println, rights};

kest::entry!(start);

/// The first serial port and its interrupt line.
const SERIAL_PORT: u16 = 0x3f8;
const SERIAL_PORTS: u32 = 8;
const SERIAL_LINE: u32 = 4;

// Badges of supervised programs.
const CONSOLE: u64 = 1;
const MAIN: u64 = 2;

const CONSOLE_FRAMES: u64 = 128;
const CONSOLE_OBJECTS: u64 = 64;
/// What this program keeps for itself and for restarting services.
const RESERVED_FRAMES: u64 = 512;
const RESERVED_OBJECTS: u64 = 512;
/// A driver that keeps failing will not get better.
const RESTARTS: u32 = 8;

/// Names the program to run instead of the shell.
const MAIN_FILE: &str = "main";
const SHELL: &str = "shell";

/// Codes for a machine that stops because this program cannot go on.
const NO_MAIN_PROGRAM: u64 = 200;
const NO_CONSOLE: u64 = 201;
const MAIN_FAULTED: u64 = 202;

struct System {
    space: Space,
    budget: Budget,
    machine: Machine,
    supervisor: Channel,
    /// Kept open so that callers survive a restart of the driver.
    console: Channel,
    files: &'static [u8],
}

extern "C" fn start(space: u64, budget: u64, machine: u64, bundle: u64, pages: u64) -> ! {
    static STARTED: AtomicBool = AtomicBool::new(false);
    assert!(!STARTED.swap(true, Ordering::Relaxed));
    let budget = Budget::from_raw(budget);
    let machine = Machine::from_raw(machine);
    let (Ok(supervisor), Ok(console)) = (budget.channel(), budget.channel()) else {
        machine.shutdown(NO_CONSOLE)
    };
    // SAFETY: The kernel maps the whole bundle here, read-only, for as long
    // as this program runs. Nobody can write to it.
    let files = unsafe {
        let start = core::ptr::with_exposed_provenance(INIT_BUNDLE as usize);
        core::slice::from_raw_parts(start, (pages * PAGE) as usize)
    };
    let system = System {
        space: Space::from_raw(space),
        budget,
        machine,
        supervisor,
        console,
        files,
    };
    let code = system.run(&Memory::from_raw(bundle));
    system.machine.shutdown(code)
}

impl System {
    fn file(&self, name: &str) -> Option<&'static [u8]> {
        bundle::files(self.files)
            .find(|file| file.name == name)
            .map(|file| file.bytes)
    }

    fn run(&self, bundle: &Memory) -> u64 {
        let Ok(mut driver) = self.start_console() else {
            return NO_CONSOLE;
        };
        if let Ok(client) = self.console.client(CONSOLE) {
            set_output(client);
        }
        let main = self
            .file(MAIN_FILE)
            .and_then(|name| core::str::from_utf8(name).ok())
            .map_or(SHELL, str::trim);
        if let Err(error) = self.start_main(main, bundle) {
            println!("init: cannot start {main}: {error:?}");
            return NO_MAIN_PROGRAM;
        }
        let mut restarts = 0;
        loop {
            match self.supervisor.receive(FOREVER) {
                Ok(Message::Exit { badge: MAIN, code }) => return code,
                Ok(Message::Fault {
                    badge: MAIN,
                    vector,
                    address,
                    instruction,
                    ..
                }) => {
                    println!(
                        "init: {main} faulted: vector {vector} at {instruction:#x}, address {address:#x}"
                    );
                    return MAIN_FAULTED;
                }
                Ok(
                    Message::Exit { badge: CONSOLE, .. } | Message::Fault { badge: CONSOLE, .. },
                ) => {
                    restarts += 1;
                    let _ = driver.destroy();
                    match self.start_console() {
                        Ok(next) if restarts <= RESTARTS => driver = next,
                        _ => return NO_CONSOLE,
                    }
                    println!("init: restarted the console");
                }
                _ => {}
            }
        }
    }

    /// Start the serial driver with the port, its interrupt and the
    /// receiving end of the console channel.
    fn start_console(&self) -> Result<Budget> {
        let budget = self.budget.create(CONSOLE_FRAMES, CONSOLE_OBJECTS)?;
        let file = self.file("console").ok_or(kest::Error::Gone)?;
        let listen = rights::RECEIVE | rights::SIGNAL;
        let ports = self.machine.ports(SERIAL_PORT, SERIAL_PORTS)?;
        let interrupt = self.machine.interrupt(SERIAL_LINE, &self.console, 1)?;
        let supervisor = self.supervisor.client(CONSOLE)?;
        let launch = Launch {
            space: &self.space,
            budget: &budget,
            supervisor: Some(&supervisor),
            arguments: b"",
        };
        launch.start(
            file,
            [
                ("listen", self.console.duplicate(listen)?.into_raw()),
                ("ports", ports.into_raw()),
                ("irq", interrupt.into_raw()),
            ],
        )?;
        Ok(budget)
    }

    /// Start the main program with everything that is left.
    fn start_main(&self, name: &str, bundle: &Memory) -> Result<()> {
        let file = self.file(name).ok_or(kest::Error::Gone)?;
        let usage = self.budget.usage()?;
        let frames = (usage.frame_limit - usage.frames).saturating_sub(RESERVED_FRAMES);
        let objects = (usage.object_limit - usage.objects).saturating_sub(RESERVED_OBJECTS);
        let budget = self.budget.create(frames, objects)?;
        let supervisor = self.supervisor.client(MAIN)?;
        let launch = Launch {
            space: &self.space,
            budget: &budget,
            supervisor: Some(&supervisor),
            arguments: b"",
        };
        launch.start(
            file,
            [
                (NAME, self.console.client(MAIN)?.into_raw()),
                ("bundle", bundle.duplicate(rights::READ)?.into_raw()),
            ],
        )?;
        // The program lives on without a name for its budget.
        budget.into_raw();
        Ok(())
    }
}
