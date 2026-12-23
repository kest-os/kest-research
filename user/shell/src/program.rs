//! Programs, from their start until nothing is left of them.

use crate::{Command, Shell};
use core::fmt::{self, Write};
use kest::console::{Console, NAME, READER};
use kest::launch::Launch;
use kest::map::Mapping;
use kest::object::{Budget, Channel, Memory};
use kest::startup::{self, Own};
use kest::{Error, PAGE, Result, println, rights, system};

/// The most handles that one command can pass on.
const GRANTS: usize = 8;

/// A program that was started and not yet ended.
pub struct Program {
    /// How many programs had been started when this one was, itself included.
    /// So no two programs ever have the same number.
    pub number: u64,
    pub name: &'static str,
    /// Whether it gets what is typed, and Ctrl-C stops it.
    in_front: bool,
    budget: Budget,
    /// The frames and objects that this shell gave for it.
    given: (u64, u64),
}

/// How a program ended.
pub enum Outcome {
    Exit(u64),
    Fault {
        vector: u64,
        address: u64,
        instruction: u64,
    },
    Stopped,
}

impl Program {
    /// Start a program in a budget of its own, with half of what is left.
    pub fn start(shell: &Shell, number: u64, command: &Command) -> Result<Self> {
        let (name, file) = shell.file(command.name)?;
        let input = command.input.map(|name| shell.file(name)).transpose()?;
        let before = shell.budget.usage()?;
        // The shell keeps half of its CPU time as well, so it answers Ctrl-C
        // however busy the programs are.
        let budget = shell.budget.create_with_share(
            (before.frame_limit - before.frames) / 2,
            (before.object_limit - before.objects) / 2,
            (before.share - before.shares_given) / 2,
        )?;
        let mut program = Self {
            number,
            name,
            in_front: command.in_front,
            budget,
            given: (0, 0),
        };
        if let Err(error) = program.launch(shell, file, input.map(|(_, bytes)| bytes), command) {
            let _ = program.budget.destroy();
            return Err(error);
        }
        let after = shell.budget.usage()?;
        program.given = (after.frames - before.frames, after.objects - before.objects);
        Ok(program)
    }

    /// The badge that tells this program apart from all others at the
    /// services, and also when it ends.
    pub fn badge(&self) -> u64 {
        system::FIRST_BADGE + self.number
    }

    /// The console as this program gets it.
    fn console(&self, shell: &Shell) -> Result<Channel> {
        let reader = if self.in_front { READER } else { 0 };
        let console = shell.console.channel();
        console.badged(rights::CALL, self.badge() | reader)
    }

    fn launch(
        &self,
        shell: &Shell,
        file: &[u8],
        input: Option<&[u8]>,
        command: &Command,
    ) -> Result<()> {
        let supervisor = shell.events.client(self.badge())?;
        let launch = Launch {
            space: &shell.space,
            budget: &self.budget,
            supervisor: Some(&supervisor),
            arguments: command.arguments.as_bytes(),
        };
        // Everything that might fail comes before the handles are given up.
        let mut given: [Option<(&str, Memory)>; GRANTS] = [const { None }; GRANTS];
        let mut free = given.iter_mut();
        let mut add = |name, handle| -> Result<()> {
            *free.next().ok_or(Error::Limit)? = Some((name, handle));
            Ok(())
        };
        // Only the value matters here, not the kind.
        add(NAME, Memory::from_raw(self.console(shell)?.into_raw()))?;
        if let Some(bytes) = input {
            // The first word holds the length, because memory comes in
            // whole pages.
            let pages = (bytes.len() as u64 + 8).div_ceil(PAGE);
            let memory = self.budget.memory(pages)?;
            let mapping = Mapping::new(&shell.space, &memory, true)?;
            mapping.write(0, bytes.len() as u64);
            mapping.copy_in(8, bytes);
            add("input", memory.duplicate(rights::READ)?)?;
        }
        for name in command.grants.split(',').filter(|name| !name.is_empty()) {
            let own = startup::grant(name).ok_or(Error::BadHandle)?;
            let own = Own::new(Memory::from_raw(own));
            let access = match name {
                startup::BUNDLE => rights::READ,
                _ => rights::CALL,
            };
            add(name, own.badged(access, self.badge())?)?;
        }
        let mut list = [("", 0); GRANTS];
        let mut count = 0;
        for (name, handle) in given.into_iter().flatten() {
            list[count] = (name, handle.into_raw());
            count += 1;
        }
        launch.start_with(file, &list[..count]).map(|_| ())
    }

    /// Say what the program uses.
    pub fn describe(&self) -> Result<()> {
        let Self { number, name, .. } = self;
        let usage = self.budget.usage()?;
        let (frames, limit) = (usage.frames, usage.frame_limit);
        let time = usage.cpu_time / 1000;
        println!("job {number}: {name}, {frames} of {limit} frames, {time} us");
        Ok(())
    }

    /// Destroy whatever is left of the program and say how it ended.
    pub fn end(self, shell: &Shell, outcome: &Outcome) -> Result<()> {
        // It may have ended within a line. Whoever has its badge can go on
        // with that line at once.
        let mut console = Console::new(self.console(shell)?);
        let Self { number, name, .. } = self;
        let before = shell.budget.usage()?;
        self.budget.destroy()?;
        let after = shell.budget.usage()?;
        // With the time of budgets that the program made for others.
        let time = (after.cpu_time - before.cpu_time) / 1000;
        let _ = match (self.in_front, outcome) {
            (true, Outcome::Exit(0)) => Ok(()),
            (true, _) => writeln!(console, "{name}: {outcome}"),
            (false, _) => writeln!(console, "job {number}: {name}: {outcome}"),
        };
        let _ = writeln!(console, "[{time} us]");
        let frames = (self.given.0 + after.frames).saturating_sub(before.frames);
        let objects = (self.given.1 + after.objects).saturating_sub(before.objects);
        // Reading a larger file than ever before takes a page table or two.
        if frames > 2 || objects > 0 {
            println!("{name}: {frames} frames and {objects} objects are missing");
        }
        Ok(())
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, text: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Exit(code) => write!(text, "exit {code}"),
            Self::Fault {
                vector,
                address,
                instruction,
            } => write!(
                text,
                "fault {vector} at {instruction:#x}, address {address:#x}"
            ),
            Self::Stopped => write!(text, "stopped"),
        }
    }
}
