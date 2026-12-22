//! Starts programs by name.
//!
//! Each program runs in a budget of its own and receives only a console and
//! whatever the command line gives it. Ctrl-C destroys the budget, which
//! stops the program no matter what it is doing and returns every frame.
#![no_std]
#![no_main]

use kest::bundle;
use kest::console::{CHUNK, Console, INTERRUPTED, NAME};
use kest::launch::Launch;
use kest::map::Mapping;
use kest::object::{Budget, Channel, Memory, Message, Space};
use kest::{Error, FOREVER, PAGE, Result, print, println, startup};

kest::main!(main);

const PROGRAM_FRAMES: u64 = 4096;
const PROGRAM_OBJECTS: u64 = 256;
const LINE: usize = 256;

const HELP: &str = "\
Type the name of a program to run it, with `< FILE` to give it a file.
Ctrl-C stops a running program.

  ls      list the programs and files in the bundle
  free    show what this shell may still use
  help    show this text
  exit    stop the machine";

struct Shell {
    space: Space,
    budget: Budget,
    console: Console,
    events: Channel,
    files: &'static [u8],
    /// Input that has arrived but not been used.
    typed: [u8; CHUNK],
    unread: core::ops::Range<usize>,
    /// Badge of the latest program. Older ones have nothing left to say.
    launched: u64,
}

fn main() -> u64 {
    let console = Channel::from_raw(startup::require(NAME));
    let budget = startup::budget();
    let Ok(events) = budget.channel() else {
        return 1;
    };
    let space = startup::space();
    let bundle = Memory::from_raw(startup::require("bundle"));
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
        launched: 0,
    };
    if shell.console.watch(&shell.events).is_err() {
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
                if let Err(error) = shell.run(name, arguments.trim(), input) {
                    match error {
                        Error::Gone => println!("{name}: not found"),
                        _ => println!("{name}: cannot start: {error:?}"),
                    }
                }
            }
        }
    }
}

impl Shell {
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
                    // The driver was replaced. Ask the new one.
                    Err(Error::Lost) => 0..0,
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

    fn run(&mut self, name: &str, arguments: &str, input: Option<&str>) -> Result<()> {
        let program = self.file(name)?;
        let input = input.map(|name| self.file(name)).transpose()?;
        let before = self.budget.usage()?;
        self.launched += 1;
        let badge = self.launched;
        let budget = self.budget.create(PROGRAM_FRAMES, PROGRAM_OBJECTS)?;
        let started = self.start(&budget, badge, program, arguments, input);
        if let Err(error) = started {
            let _ = budget.destroy();
            return Err(error);
        }
        let outcome = self.wait(badge);
        let time = budget.usage()?.cpu_time / 1000;
        budget.destroy()?;
        let after = self.budget.usage()?;
        match outcome {
            Outcome::Exit(0) => {}
            Outcome::Exit(code) => println!("{name}: exit {code}"),
            Outcome::Fault {
                vector,
                address,
                instruction,
            } => println!("{name}: fault {vector} at {instruction:#x}, address {address:#x}"),
            Outcome::Stopped => println!("{name}: stopped"),
        }
        println!("[{time} us]");
        let missing = (after.frames - before.frames, after.objects - before.objects);
        if missing != (0, 0) {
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
    ) -> Result<()> {
        let supervisor = self.events.client(badge)?;
        let launch = Launch {
            space: &self.space,
            budget,
            supervisor: Some(&supervisor),
            arguments: arguments.as_bytes(),
        };
        let console = self.console.channel().duplicate(kest::rights::CALL)?;
        match input {
            None => launch.start(program, [(NAME, console.into_raw())])?,
            Some(bytes) => {
                // The first word holds the length, because memory comes in
                // whole pages.
                let memory = budget.memory((bytes.len() as u64 + 8).div_ceil(PAGE))?;
                {
                    let mapping = Mapping::new(&self.space, &memory, true)?;
                    mapping.write(0, bytes.len() as u64);
                    mapping.copy_in(8, bytes);
                }
                let input = memory.duplicate(kest::rights::READ)?;
                launch.start(
                    program,
                    [(NAME, console.into_raw()), ("input", input.into_raw())],
                )?
            }
        };
        Ok(())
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
