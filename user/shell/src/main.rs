//! Starts programs by name.
//!
//! Each program runs in a budget of its own, at most half of what is left,
//! and receives only a console and whatever the command line gives it. To stop
//! a program, the shell destroys the budget. That works no matter what the
//! program is doing, and it returns every frame.
//!
//! One program can be in front. It gets what is typed, and Ctrl-C stops it.
//! Others run in the background, and the shell goes on meanwhile.
#![no_std]
#![no_main]

mod program;

use core::ops::Range;
use core::sync::atomic::{AtomicU64, Ordering};
use kest::bundle;
use kest::console::{CHUNK, Console, NAME};
use kest::input::{ARRIVED, Input};
use kest::object::{Budget, Channel, Memory, Message, Space};
use kest::startup::Own;
use kest::{Error, FOREVER, Result, print, println, rights, startup, system, thread};
use program::{Outcome, Program};

kest::main!(main);

const LINE: usize = 256;
/// The most programs in the background.
const JOBS: usize = 8;
/// The signal that someone pressed Ctrl-C, beside [`ARRIVED`].
const INTERRUPTED: u64 = 2;
const PROMPT: &str = "kest> ";

const HELP: &str = "\
Type the name of a program to run it, with `< FILE` to give it a file.
Ctrl-C stops the program. With `&` at the end of the line it runs in the
background, and you can go on.

  jobs    list the programs in the background
  stop JOB
          stop the program in the background with this number
  with NAME,NAME PROGRAM
          run a program that may also use what this shell has under these
          names, such as `bundle` or a service. With `files=PATH` it only
          gets this directory of the file store.
  ls      list the programs and files in the bundle
  free    show what this shell may still use
  restart SERVICE
          end a service and have another one take over
  help    show this text
  exit    stop the machine

Ctrl-\\ ends the console driver itself. Another one takes over.";

/// A program to start, as someone typed it:
/// `with GRANTS NAME ARGUMENTS < INPUT &`.
struct Command<'a> {
    name: &'a str,
    arguments: &'a str,
    /// A file in the bundle that the program may read.
    input: Option<&'a str>,
    /// What else it may use, by the names that this shell has for it.
    grants: &'a str,
    in_front: bool,
}

struct Shell {
    space: Own<Space>,
    budget: Own<Budget>,
    console: Console,
    /// Everything that this shell waits for arrives here.
    events: Channel,
    /// Signals that arrived and were not looked at.
    signals: u64,
    files: &'static [u8],
    input: Input,
    /// Input that has arrived but not been used.
    typed: [u8; CHUNK],
    unread: Range<usize>,
    /// How many programs were ever started.
    started: u64,
    jobs: [Option<Program>; JOBS],
}

/// What the shell waits for.
enum Event {
    /// Someone typed, or the console is gone.
    Typed,
    /// Someone pressed Ctrl-C.
    Interrupted,
    /// The program with this badge ended.
    Ended(u64, Outcome),
}

fn main() -> u64 {
    let Ok(mut shell) = Shell::new() else {
        return 1;
    };
    println!("Kest. Type `help` for help.");
    let mut line = [0; LINE];
    loop {
        let Some(length) = shell.read_line(&mut line) else {
            return 1;
        };
        let text = core::str::from_utf8(&line[..length]).unwrap_or("").trim();
        let (text, in_front) = match text.strip_suffix('&') {
            Some(text) => (text, false),
            None => (text, true),
        };
        let (command, input) = match text.split_once('<') {
            Some((command, input)) => (command.trim(), Some(input.trim())),
            None => (text.trim(), None),
        };
        let (name, arguments) = command.split_once(' ').unwrap_or((command, ""));
        let arguments = arguments.trim();
        match name {
            "" => {}
            "help" => println!("{HELP}"),
            "exit" => return arguments.parse().unwrap_or(0),
            "jobs" => shell.list_jobs(),
            "stop" => shell.stop_job(arguments),
            "restart" => {
                let system = startup::channel(system::NAME);
                match system::restart(&system, arguments) {
                    Ok(()) => println!("{arguments}: restarted"),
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
                        (grants, name, arguments.trim())
                    }
                    _ => ("", name, arguments),
                };
                let command = Command {
                    name,
                    arguments,
                    input,
                    grants,
                    in_front,
                };
                if let Err(error) = shell.run(&command) {
                    match error {
                        Error::Gone => println!("{name}: not found"),
                        _ => println!("{name}: cannot start: {error:?}"),
                    }
                }
            }
        }
    }
}

/// What the thread that waits for Ctrl-C needs, by handle value.
static CONSOLE: AtomicU64 = AtomicU64::new(0);

/// Turn every Ctrl-C into a signal, so that the first thread can wait for it
/// and for other events at the same time.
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
    fn new() -> Result<Self> {
        let (space, budget) = (startup::space(), startup::budget());
        let bundle = Memory::from_raw(startup::require(startup::BUNDLE));
        // SAFETY: This name is only ever given to the bundle.
        let files = unsafe { kest::map::immutable(&space, bundle) }?;
        let console = Console::new(Channel::from_raw(startup::require(NAME)));
        let events = budget.channel()?;
        let own = console.channel().duplicate(rights::CALL)?;
        CONSOLE.store(own.into_raw(), Ordering::Relaxed);
        let signal = events.duplicate(rights::SIGNAL)?.into_raw();
        thread::spawn(&space, &budget, forward_interrupts, signal)?;
        let input = Input::start(&space, &budget, &events)?;
        Ok(Self {
            space,
            budget,
            console,
            events,
            signals: 0,
            files,
            input,
            typed: [0; CHUNK],
            unread: 0..0,
            started: 0,
            jobs: [const { None }; JOBS],
        })
    }

    /// A file of the bundle, with its name.
    fn file(&self, name: &str) -> Result<(&'static str, &'static [u8])> {
        bundle::files(self.files)
            .find(|file| file.name == name)
            .map(|file| (file.name, file.bytes))
            .ok_or(Error::Gone)
    }

    /// Wait for the next event. Returns `None` after the deadline.
    fn next_event(&mut self, deadline: u64) -> Option<Event> {
        loop {
            for (signal, event) in [(INTERRUPTED, Event::Interrupted), (ARRIVED, Event::Typed)] {
                if self.signals & signal != 0 {
                    self.signals &= !signal;
                    return Some(event);
                }
            }
            match self.events.receive(deadline).ok()? {
                Message::Signal(signals) => self.signals = signals,
                Message::Exit { badge, code } => {
                    return Some(Event::Ended(badge, Outcome::Exit(code)));
                }
                Message::Fault {
                    badge,
                    vector,
                    address,
                    instruction,
                    ..
                } => {
                    let fault = Outcome::Fault {
                        vector,
                        address,
                        instruction,
                    };
                    return Some(Event::Ended(badge, fault));
                }
                _ => {}
            }
        }
    }

    /// Read and echo one line. Returns `None` if the console is gone.
    fn read_line(&mut self, line: &mut [u8; LINE]) -> Option<usize> {
        print!("{PROMPT}");
        let mut length = 0;
        loop {
            let Some(index) = self.unread.next() else {
                self.input.want();
                match self.next_event(FOREVER)? {
                    Event::Typed => {
                        let (typed, count) = self.input.take();
                        if count == 0 {
                            return None;
                        }
                        (self.typed, self.unread) = (typed, 0..count);
                    }
                    Event::Ended(badge, outcome) => {
                        println!();
                        self.end_job(badge, &outcome);
                        let line = core::str::from_utf8(&line[..length]);
                        print!("{PROMPT}{}", line.unwrap_or(""));
                    }
                    // Nothing runs in front.
                    Event::Interrupted => {}
                }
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

    fn run(&mut self, command: &Command) -> Result<()> {
        // A Ctrl-C at the prompt was not meant for this program.
        while let Some(event) = self.next_event(0) {
            if let Event::Ended(badge, outcome) = event {
                self.end_job(badge, &outcome);
            }
        }
        let free = self.jobs.iter().position(Option::is_none);
        if free.is_none() && !command.in_front {
            return Err(Error::Limit);
        }
        self.started += 1;
        let program = Program::start(self, self.started, command)?;
        if let Some(slot) = free.filter(|_| !command.in_front) {
            println!("job {}: {}", program.number, program.name);
            self.jobs[slot] = Some(program);
            return Ok(());
        }
        let outcome = self.wait(program.badge());
        program.end(self, &outcome)
    }

    /// Wait until the program in front ends or someone presses Ctrl-C.
    fn wait(&mut self, running: u64) -> Outcome {
        loop {
            match self.next_event(FOREVER) {
                Some(Event::Ended(badge, outcome)) if badge == running => return outcome,
                Some(Event::Ended(badge, outcome)) => self.end_job(badge, &outcome),
                // Nothing is typed for this shell while a program is in front.
                Some(Event::Typed) => {}
                Some(Event::Interrupted) | None => return Outcome::Stopped,
            }
        }
    }

    /// End the program with this badge, if it is still in the background.
    fn end_job(&mut self, badge: u64, outcome: &Outcome) {
        let is = |job: &Option<Program>| job.as_ref().is_some_and(|job| job.badge() == badge);
        let slot = self.jobs.iter().position(is);
        if let Some(program) = slot.and_then(|slot| self.jobs[slot].take())
            && let Err(error) = program.end(self, outcome)
        {
            println!("{error:?}");
        }
    }

    fn list_jobs(&self) {
        for job in self.jobs.iter().flatten() {
            if let Err(error) = job.describe() {
                println!("{error:?}");
            }
        }
    }

    fn stop_job(&mut self, number: &str) {
        let is = |job: &&Program| Ok(job.number) == number.parse();
        match self.jobs.iter().flatten().find(is).map(Program::badge) {
            Some(badge) => self.end_job(badge, &Outcome::Stopped),
            None => println!("stop: there is no job {number}"),
        }
    }
}
