//! Starts programs by name.
//!
//! Each program runs in a budget of its own, at most half of what is left,
//! and receives only a console and whatever the command line gives it. Ctrl-C
//! destroys the budget, which stops the program no matter what it is doing
//! and returns every frame.
#![no_std]
#![no_main]

use core::fmt::{self, Write};
use core::sync::atomic::{AtomicU64, Ordering};
use kest::bundle;
use kest::console::{CHUNK, Console, NAME, READER};
use kest::launch::Launch;
use kest::map::Mapping;
use kest::object::{Budget, Channel, Memory, Message, Space};
use kest::startup::Own;
use kest::{Error, FOREVER, PAGE, Result, print, println, rights, startup, system, thread};

kest::main!(main);

/// The most handles that one command can pass on.
const GRANTS: usize = 8;
const LINE: usize = 256;
/// The bit that says someone pressed Ctrl-C.
const INTERRUPTED: u64 = 1;

const HELP: &str = "\
Type the name of a program to run it, with `< FILE` to give it a file.
Ctrl-C stops a running program.

  with NAME,NAME PROGRAM
          run a program that may also use what this shell has under these
          names, such as `bundle` or a service
  ls      list the programs and files in the bundle
  free    show what this shell may still use
  restart SERVICE
          end a service and have another one take over
  help    show this text
  exit    stop the machine

Ctrl-\\ ends the console driver itself. Another one takes over.";

struct Shell {
    space: Own<Space>,
    budget: Own<Budget>,
    console: Console,
    events: Channel,
    files: &'static [u8],
    /// Input that has arrived but not been used.
    typed: [u8; CHUNK],
    unread: core::ops::Range<usize>,
    /// The badge for the next program. No two programs have the same, so the
    /// services and this shell can tell all of them apart.
    next: u64,
}

fn main() -> u64 {
    let console = Channel::from_raw(startup::require(NAME));
    let budget = startup::budget();
    let Ok(events) = budget.channel() else {
        return 1;
    };
    let space = startup::space();
    let bundle = Memory::from_raw(startup::require(startup::BUNDLE));
    // SAFETY: This name is only ever given to the bundle.
    let Ok(files) = (unsafe { kest::map::immutable(&space, bundle) }) else {
        return 1;
    };
    let mut shell = Shell {
        space,
        budget,
        console: Console::new(console),
        events,
        files,
        typed: [0; CHUNK],
        unread: 0..0,
        next: system::FIRST_BADGE,
    };
    if shell.listen_for_interrupts().is_err() {
        return 1;
    }
    println!("Kest. Type `help` for help.");
    let mut line = [0; LINE];
    loop {
        let Some(length) = shell.read_line(&mut line) else {
            return 1;
        };
        let text = core::str::from_utf8(&line[..length]).unwrap_or("");
        let (command, input) = match text.split_once('<') {
            Some((command, input)) => (command.trim(), Some(input.trim())),
            None => (text.trim(), None),
        };
        let (name, arguments) = command.split_once(' ').unwrap_or((command, ""));
        match name {
            "" => {}
            "help" => println!("{HELP}"),
            "exit" => return arguments.trim().parse().unwrap_or(0),
            "restart" => {
                let system = startup::channel(system::NAME);
                let service = arguments.trim();
                match system::restart(&system, service) {
                    Ok(()) => println!("{service}: restarted"),
                    Err(error) => println!("restart: {error:?}"),
                }
            }
            "ls" => {
                for file in bundle::files(shell.files) {
                    println!("{:>8}  {}", file.bytes.len(), file.name);
                }
            }
            "free" => match shell.budget.usage() {
                Ok(usage) => println!(
                    "{} of {} frames, {} of {} objects",
                    usage.frame_limit - usage.frames,
                    usage.frame_limit,
                    usage.object_limit - usage.objects,
                    usage.object_limit
                ),
                Err(error) => println!("{error:?}"),
            },
            _ => {
                let (grants, name, arguments) = match name {
                    "with" => {
                        let (grants, rest) = arguments.split_once(' ').unwrap_or((arguments, ""));
                        let (name, arguments) = rest.split_once(' ').unwrap_or((rest, ""));
                        (grants, name, arguments)
                    }
                    _ => ("", name, arguments),
                };
                if let Err(error) = shell.run(name, arguments.trim(), input, grants) {
                    match error {
                        Error::Gone => println!("{name}: not found"),
                        _ => println!("{name}: cannot start: {error:?}"),
                    }
                }
            }
        }
    }
}

/// What the second thread needs, by handle value.
static CONSOLE: AtomicU64 = AtomicU64::new(0);

/// Turn every Ctrl-C into a signal, so that the first thread can wait for it
/// and for a program at the same time.
extern "C" fn forward_interrupts(events: u64) -> ! {
    let events = Channel::from_raw(events);
    let console = Console::new(Channel::from_raw(CONSOLE.load(Ordering::Relaxed)));
    loop {
        match console.interrupt() {
            Ok(()) if events.signal(INTERRUPTED).is_ok() => {}
            // The driver was replaced or needs room. Ask again.
            Err(Error::Lost | Error::Limit) => {}
            _ => kest::end_thread(),
        }
    }
}

impl Shell {
    fn listen_for_interrupts(&self) -> Result<()> {
        let console = self.console.channel().duplicate(rights::CALL)?;
        CONSOLE.store(console.into_raw(), Ordering::Relaxed);
        let events = self.events.duplicate(rights::SIGNAL)?.into_raw();
        thread::spawn(&self.space, &self.budget, forward_interrupts, events)?;
        Ok(())
    }

    fn file(&self, name: &str) -> Result<&'static [u8]> {
        bundle::files(self.files)
            .find(|file| file.name == name)
            .map(|file| file.bytes)
            .ok_or(Error::Gone)
    }

    /// Read and echo one line. Returns `None` if the console is gone.
    fn read_line(&mut self, line: &mut [u8; LINE]) -> Option<usize> {
        print!("kest> ");
        let mut length = 0;
        loop {
            let Some(index) = self.unread.next() else {
                self.unread = match self.console.read(&mut self.typed) {
                    Ok(count) => 0..count,
                    // The driver was replaced or needs room. Ask again.
                    Err(Error::Lost | Error::Limit) => 0..0,
                    Err(_) => return None,
                };
                continue;
            };
            match self.typed[index] {
                b'\r' | b'\n' => {
                    println!();
                    return Some(length);
                }
                8 | 127 if length > 0 => {
                    length -= 1;
                    print!("\u{8} \u{8}");
                }
                byte @ b' '..=b'~' if length < LINE => {
                    line[length] = byte;
                    length += 1;
                    print!("{}", char::from(byte));
                }
                _ => {}
            }
        }
    }

    fn run(
        &mut self,
        name: &str,
        arguments: &str,
        input: Option<&str>,
        grants: &str,
    ) -> Result<()> {
        let program = self.file(name)?;
        let input = input.map(|name| self.file(name)).transpose()?;
        let before = self.budget.usage()?;
        let badge = self.next;
        self.next += 1;
        // This program answers Ctrl-C however busy the other one is.
        let budget = self.budget.create_with_share(
            (before.frame_limit - before.frames) / 2,
            (before.object_limit - before.objects) / 2,
            (before.share - before.shares_given) / 2,
        )?;
        // A Ctrl-C at the prompt was not meant for this program.
        while self.events.receive(0).is_ok() {}
        let started = self.start(&budget, badge, program, arguments, input, grants);
        if let Err(error) = started {
            let _ = budget.destroy();
            return Err(error);
        }
        let outcome = self.wait(badge);
        budget.destroy()?;
        let after = self.budget.usage()?;
        // With the time of budgets that the program made for others.
        let time = (after.cpu_time - before.cpu_time) / 1000;
        // The program may have ended within a line. Whoever has its badge can
        // go on with that line at once.
        let mut console = Console::new(self.console_for(badge)?);
        let _ = outcome.report(&mut console, name, time);
        let missing = (after.frames - before.frames, after.objects - before.objects);
        // Mapping a larger file than ever before takes a page table or two.
        if missing.0 > 2 || missing.1 != 0 {
            println!(
                "{name}: {} frames and {} objects are missing",
                missing.0, missing.1
            );
        }
        Ok(())
    }

    fn start(
        &self,
        budget: &Budget,
        badge: u64,
        program: &[u8],
        arguments: &str,
        input: Option<&[u8]>,
        grants: &str,
    ) -> Result<()> {
        let supervisor = self.events.client(badge)?;
        let launch = Launch {
            space: &self.space,
            budget,
            supervisor: Some(&supervisor),
            arguments: arguments.as_bytes(),
        };
        // Everything that might fail comes before the handles are given up.
        let mut given: [Option<(&str, Memory)>; GRANTS] = [const { None }; GRANTS];
        let mut free = given.iter_mut();
        let mut add = |name, handle| -> Result<()> {
            *free.next().ok_or(Error::Limit)? = Some((name, handle));
            Ok(())
        };
        let console = self.console_for(badge)?;
        // Only the value matters here, not the kind.
        add(NAME, Memory::from_raw(console.into_raw()))?;
        if let Some(bytes) = input {
            // The first word holds the length, because memory comes in
            // whole pages.
            let memory = budget.memory((bytes.len() as u64 + 8).div_ceil(PAGE))?;
            let mapping = Mapping::new(&self.space, &memory, true)?;
            mapping.write(0, bytes.len() as u64);
            mapping.copy_in(8, bytes);
            add("input", memory.duplicate(rights::READ)?)?;
        }
        for name in grants.split(',').filter(|name| !name.is_empty()) {
            let own = startup::grant(name).ok_or(Error::BadHandle)?;
            let own = Own::new(Memory::from_raw(own));
            let access = match name {
                startup::BUNDLE => rights::READ,
                _ => rights::CALL,
            };
            add(name, own.badged(access, badge)?)?;
        }
        let mut list = [("", 0); GRANTS];
        let mut count = 0;
        for (name, handle) in given.into_iter().flatten() {
            list[count] = (name, handle.into_raw());
            count += 1;
        }
        launch.start_with(program, &list[..count]).map(|_| ())
    }

    /// The console as the program with this badge gets it. The program is in
    /// front, so it may read what is typed.
    fn console_for(&self, badge: u64) -> Result<Channel> {
        self.console.channel().badged(rights::CALL, badge | READER)
    }

    fn wait(&self, running: u64) -> Outcome {
        loop {
            match self.events.receive(FOREVER) {
                Ok(Message::Exit { badge, code }) if badge == running => {
                    return Outcome::Exit(code);
                }
                Ok(Message::Fault {
                    badge,
                    vector,
                    address,
                    instruction,
                    ..
                }) if badge == running => {
                    return Outcome::Fault {
                        vector,
                        address,
                        instruction,
                    };
                }
                Ok(Message::Signal(bits)) if bits & INTERRUPTED != 0 => return Outcome::Stopped,
                Ok(_) => {}
                Err(_) => return Outcome::Stopped,
            }
        }
    }
}

enum Outcome {
    Exit(u64),
    Fault {
        vector: u64,
        address: u64,
        instruction: u64,
    },
    Stopped,
}

impl Outcome {
    /// Say how the program ended and how much CPU time it used, in
    /// microseconds.
    fn report(&self, console: &mut Console, name: &str, time: u64) -> fmt::Result {
        match self {
            Self::Exit(0) => {}
            Self::Exit(code) => writeln!(console, "{name}: exit {code}")?,
            Self::Fault {
                vector,
                address,
                instruction,
            } => writeln!(
                console,
                "{name}: fault {vector} at {instruction:#x}, address {address:#x}"
            )?,
            Self::Stopped => writeln!(console, "{name}: stopped")?,
        }
        writeln!(console, "[{time} us]")
    }
}
