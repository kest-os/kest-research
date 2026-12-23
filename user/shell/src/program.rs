//! Start a program, pass it the requested handles and reclaim its budget on exit.

use crate::{Command, LINE, Shell};
use core::fmt::{self, Write};
use kest::console::{Console, NAME, READER};
use kest::launch::Launch;
use kest::map::Mapping;
use kest::object::{Budget, Channel, Memory};
use kest::startup::{self, Own};
use kest::{Error, PAGE, Result, files, println, rights, system};

/// Includes the console and optional input file.
const GRANTS: usize = 8;

/// Keep the argument that failed while the shell still has the command line.
pub enum StartError<'a> {
    Program,
    Input(&'a str),
    Grant(&'a str),
    Directory(&'a str),
    Call(Error),
}

impl From<Error> for StartError<'_> {
    fn from(error: Error) -> Self {
        Self::Call(error)
    }
}

impl fmt::Display for StartError<'_> {
    fn fmt(&self, text: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Program => text.write_str("not found"),
            Self::Input("") => text.write_str("expected a file name after '<'"),
            Self::Input(name) => write!(text, "input file '{name}' not found in the bundle"),
            Self::Grant(name) => write!(text, "unknown grant '{name}'"),
            Self::Directory(path) => write!(text, "'{path}' cannot contain '.' or '..'"),
            Self::Call(error) => write!(text, "cannot start ({error})"),
        }
    }
}

pub struct Program {
    /// The shell never reuses a job number, even after the job ends.
    pub number: u64,
    pub name: &'static str,
    /// Keep the exact grants for `jobs` after the shell reuses its line.
    grants: [u8; LINE],
    in_front: bool,
    budget: Budget,
    /// Frames and objects charged to the shell at launch.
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
    pub fn start<'a>(
        shell: &Shell,
        number: u64,
        command: &Command<'a>,
    ) -> core::result::Result<Self, StartError<'a>> {
        let file = shell.file(command.name).ok_or(StartError::Program)?;
        let input = command
            .input
            .map(|name| shell.file(name).ok_or(StartError::Input(name)))
            .transpose()?;
        let before = shell.budget.usage()?;
        // Reserve CPU time for the shell so a busy program cannot delay Ctrl-C indefinitely.
        let budget = shell.budget.create_with_share(
            (before.frame_limit - before.frames) / 2,
            (before.object_limit - before.objects) / 2,
            (before.share - before.shares_given) / 2,
        )?;
        let mut program = Self {
            number,
            name: file.name,
            grants: [0; LINE],
            in_front: command.in_front,
            budget,
            given: (0, 0),
        };
        program.grants[..command.grants.len()].copy_from_slice(command.grants.as_bytes());
        if let Err(error) = program.launch(shell, file.bytes, input.map(|file| file.bytes), command)
        {
            let _ = program.budget.destroy();
            return Err(error);
        }
        let after = shell.budget.usage()?;
        program.given = (after.frames - before.frames, after.objects - before.objects);
        Ok(program)
    }

    /// Services and exit reports identify the same program by this badge.
    pub fn badge(&self) -> u64 {
        system::FIRST_BADGE + self.number
    }

    fn console(&self, shell: &Shell) -> Result<Channel> {
        let reader = if self.in_front { READER } else { 0 };
        let console = shell.console.channel();
        console.badged(rights::CALL, self.badge() | reader)
    }

    fn launch<'a>(
        &self,
        shell: &Shell,
        file: &[u8],
        input: Option<&[u8]>,
        command: &Command<'a>,
    ) -> core::result::Result<(), StartError<'a>> {
        let supervisor = shell.events.client(self.badge())?;
        let launch = Launch {
            space: &shell.space,
            budget: &self.budget,
            supervisor: Some(&supervisor),
            arguments: command.arguments.as_bytes(),
        };
        // Keep the wrappers until every grant is ready so a failure closes them all.
        let mut given: [Option<(&str, Memory)>; GRANTS] = [const { None }; GRANTS];
        let mut free = given.iter_mut();
        let mut add = |name, handle| -> Result<()> {
            *free.next().ok_or(Error::Limit)? = Some((name, handle));
            Ok(())
        };
        // The startup page stores raw handle values regardless of object type.
        add(NAME, Memory::from_raw(self.console(shell)?.into_raw()))?;
        if let Some(bytes) = input {
            // The last page can have padding, so store the byte count before the data.
            let pages = (bytes.len() as u64 + 8).div_ceil(PAGE);
            let memory = self.budget.memory(pages)?;
            let mapping = Mapping::new(&shell.space, &memory, true)?;
            mapping.write(0, bytes.len() as u64);
            mapping.copy_in(8, bytes);
            add("input", memory.duplicate(rights::READ)?)?;
        }
        for name in command.grants.split(',').filter(|name| !name.is_empty()) {
            if let Some(path) = name.strip_prefix("files=") {
                let files = self.files_within(shell, path)?;
                add(files::NAME, Memory::from_raw(files.into_raw()))?;
                continue;
            }
            add(name, self.pass_on(name)?)?;
        }
        let mut list = [("", 0); GRANTS];
        let mut count = 0;
        for (name, handle) in given.into_iter().flatten() {
            list[count] = (name, handle.into_raw());
            count += 1;
        }
        launch.start_with(file, &list[..count])?;
        Ok(())
    }

    fn pass_on<'a>(&self, name: &'a str) -> core::result::Result<Memory, StartError<'a>> {
        let own = startup::grant(name).ok_or(StartError::Grant(name))?;
        let access = match name {
            startup::BUNDLE => rights::READ,
            _ => rights::CALL,
        };
        Ok(Own::new(Memory::from_raw(own)).badged(access, self.badge())?)
    }

    /// `within` serves one directory as the root. Charging it to the program's
    /// budget ensures they stop together.
    fn files_within<'a>(
        &self,
        shell: &Shell,
        path: &'a str,
    ) -> core::result::Result<Channel, StartError<'a>> {
        // The store accepts these as literal names, but Linux interprets
        // them as the current and parent directories.
        if path.split('/').any(|name| matches!(name, "." | "..")) {
            return Err(StartError::Directory(path));
        }
        let file = shell.file("within").ok_or(Error::Gone)?;
        let channel = self.budget.channel()?;
        let launch = Launch {
            space: &shell.space,
            budget: &self.budget,
            supervisor: None,
            arguments: path.as_bytes(),
        };
        let handles = [
            (
                startup::LISTEN,
                channel.duplicate(rights::RECEIVE)?.into_raw(),
            ),
            ("store", self.pass_on(files::NAME)?.into_raw()),
        ];
        launch.start(file.bytes, handles)?;
        Ok(channel.badged(rights::CALL, self.badge())?)
    }

    pub fn describe(&self) -> Result<()> {
        let Self { number, name, .. } = self;
        let usage = self.budget.usage()?;
        let (frames, limit) = (usage.frames, usage.frame_limit);
        let time = usage.cpu_time / 1000;
        let grants = core::str::from_utf8(&self.grants)
            .unwrap()
            .trim_end_matches('\0');
        let separator = if grants.is_empty() { "" } else { ", " };
        println!("job {number}: {name}{separator}{grants}, {frames} of {limit} frames, {time} us");
        Ok(())
    }

    pub fn end(self, shell: &Shell, outcome: &Outcome) -> Result<()> {
        // If the program stopped mid-line, the console accepts more text
        // immediately only from the same badge.
        let mut console = Console::new(self.console(shell)?);
        let Self { number, name, .. } = self;
        let before = shell.budget.usage()?;
        self.budget.destroy()?;
        let after = shell.budget.usage()?;
        // Destroying the budget also returns CPU time used by its children.
        let time = (after.cpu_time - before.cpu_time) / 1000;
        let _ = match (self.in_front, outcome) {
            (true, Outcome::Exit(0)) => Ok(()),
            (true, _) => writeln!(console, "{name}: {outcome}"),
            (false, _) => writeln!(console, "job {number}: {name}: {outcome}"),
        };
        let _ = writeln!(console, "[{time} us]");
        let frames = (self.given.0 + after.frames).saturating_sub(before.frames);
        let objects = (self.given.1 + after.objects).saturating_sub(before.objects);
        // Mapping a larger input file can leave up to two new page tables in the shell.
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
