//! The shell gives each program half its remaining budget. Destroying that
//! budget stops the program and frees its resources, even if it hangs.
//!
//! Only the foreground program can read the console. The shell handles Ctrl-C
//! and collects exit reports for background jobs while it waits.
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
const JOBS: usize = 8;
/// Keep Ctrl-C separate from the input signal [`ARRIVED`].
const INTERRUPTED: u64 = 2;
const PROMPT: &str = "kest> ";

const HELP: &str = "\
Type a program name to run it. Ctrl-C stops the foreground program.

  ls                     List programs and files in the bundle
  lines < sample         Give the file `sample` to `lines` as input
  spin &                 Run `spin` in the background
  jobs                   List background jobs and their numbers
  stop JOB               Stop a background job
  free                   Show the shell's remaining frames and objects
  restart SERVICE        Stop a service and start a new copy
  exit [CODE]            Shut down Kest
  help                   Show this list

Use `with` to give a program access to a service or the bundle.
  with inet ping 10.0.2.2
  with bundle,random linux hello-linux
Use `files=PATH` to limit file access to one directory.
Use `with files limits PROJECT` to see a project's file and block limits.

Ctrl-\\ restarts the console driver.";

struct Command<'a> {
    name: &'a str,
    arguments: &'a str,
    /// A file in the bundle that the program may read.
    input: Option<&'a str>,
    /// Comma-separated grants from `with`.
    grants: &'a str,
    in_front: bool,
}

struct Shell {
    space: Own<Space>,
    budget: Own<Budget>,
    console: Console,
    /// Input signals and exit reports share a channel.
    events: Channel,
    /// Pending bits from the last signal message.
    signals: u64,
    files: &'static [u8],
    input: Input,
    /// Input that has arrived but not been used.
    typed: [u8; CHUNK],
    unread: Range<usize>,
    /// Count launch attempts so even a failed start consumes its badge.
    started: u64,
    jobs: [Option<Program>; JOBS],
}

enum Event {
    /// Input is ready or the console has closed.
    Typed,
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
            "restart" if arguments.is_empty() => println!("usage: restart SERVICE"),
            "restart" => {
                let system = startup::channel(system::NAME);
                match system::restart(&system, arguments) {
                    Ok(()) => println!("{arguments}: restarted"),
                    Err(Error::Invalid) => println!("restart: unknown service '{arguments}'"),
                    Err(Error::Occupied) => {
                        println!("restart: '{arguments}' is already restarting")
                    }
                    Err(error) => println!("restart: cannot restart '{arguments}' ({error})"),
                }
            }
            "ls" => {
                for file in bundle::files(shell.files) {
                    println!("{:>8}  {}", file.bytes.len(), file.name);
                }
            }
            "free" => match shell.budget.usage() {
                Ok(usage) => println!(
                    "free: {} of {} frames, {} of {} objects",
                    usage.frame_limit - usage.frames,
                    usage.frame_limit,
                    usage.object_limit - usage.objects,
                    usage.object_limit
                ),
                Err(error) => println!("free: cannot read the shell budget ({error})"),
            },
            _ => {
                let (grants, name, arguments) = match name {
                    "with" => {
                        let (grants, rest) = arguments.split_once(' ').unwrap_or((arguments, ""));
                        let rest = rest.trim_start();
                        if rest.is_empty() {
                            println!("usage: with NAME[,NAME...] PROGRAM [ARGUMENTS]");
                            continue;
                        }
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
                shell.run(&command);
            }
        }
    }
}

/// The interrupt thread needs its own console handle.
static CONSOLE: AtomicU64 = AtomicU64::new(0);

/// Forward Ctrl-C to the same channel as input and exit reports.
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

    fn file(&self, name: &str) -> Option<bundle::File<'static>> {
        bundle::files(self.files).find(|file| file.name == name)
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

    fn run(&mut self, command: &Command) {
        // A Ctrl-C at the prompt was not meant for this program.
        while let Some(event) = self.next_event(0) {
            if let Event::Ended(badge, outcome) = event {
                self.end_job(badge, &outcome);
            }
        }
        let free = self.jobs.iter().position(Option::is_none);
        if free.is_none() && !command.in_front {
            println!("jobs: limit of {JOBS} background jobs reached");
            return;
        }
        self.started += 1;
        let program = match Program::start(self, self.started, command) {
            Ok(program) => program,
            Err(error) => {
                println!("{}: {error}", command.name);
                return;
            }
        };
        if let Some(slot) = free.filter(|_| !command.in_front) {
            println!("job {}: {}", program.number, program.name);
            self.jobs[slot] = Some(program);
            return;
        }
        let outcome = self.wait(program.badge());
        if let Err(error) = program.end(self, &outcome) {
            println!("{}: cannot finish cleanup ({error})", command.name);
        }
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
            println!("jobs: cannot finish cleanup ({error})");
        }
    }

    fn list_jobs(&self) {
        for job in self.jobs.iter().flatten() {
            if let Err(error) = job.describe() {
                println!("jobs: cannot read job {} ({error})", job.number);
            }
        }
    }

    fn stop_job(&mut self, number: &str) {
        let Ok(number) = number.parse::<u64>() else {
            if number.is_empty() {
                println!("usage: stop JOB");
            } else {
                println!("stop: expected a job number, got '{number}'");
            }
            return;
        };
        let is = |job: &&Program| job.number == number;
        match self.jobs.iter().flatten().find(is).map(Program::badge) {
            Some(badge) => self.end_job(badge, &Outcome::Stopped),
            None => println!("stop: no such job {number}"),
        }
    }
}
