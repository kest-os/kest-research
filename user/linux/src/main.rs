//! Runs a Linux program.
//!
//! ```text
//! linux [-v] PROGRAM [ARGUMENTS]
//! ```
//!
//! The program is a file in the bundle: an executable for Linux on x86-64
//! that needs no shared libraries. It runs in a foreign space, so each of
//! its system calls and faults arrives here as a message. This program has
//! no special rights and passes on none. With `-v` it reports calls that it
//! does not know.
#![no_std]
#![no_main]

mod calls;
mod clock;
mod files;
mod input;
mod machine;
mod process;
mod signals;

use core::cell::UnsafeCell;
use input::Input;
use kest::files::Files;
use kest::map::Buffer;
use kest::object::{Channel, Memory, Space};
use kest::{Error, PAGE, Result, bundle, println, startup};
use machine::Kernel;
use process::{Process, Services, Tables};

kest::main!(main);

struct Once(UnsafeCell<Tables>);
// SAFETY: Only `main` uses it, and only one thread runs `main`, once.
unsafe impl Sync for Once {}

/// Too large for the stack.
static TABLES: Once = Once(UnsafeCell::new(Tables::EMPTY));

/// The codes that a Linux shell uses.
const CANNOT_RUN: u64 = 126;
const NOT_FOUND: u64 = 127;

/// What this program keeps for its own mappings.
const RESERVED_FRAMES: u64 = 64;

fn main() -> u64 {
    let text = startup::arguments();
    let mut words = text.split(|&byte| byte == b' ').filter(|w| !w.is_empty());
    let mut arguments = words.clone();
    let verbose = words.next() == Some(b"-v");
    if verbose {
        arguments.next();
    }
    let Some(name) = arguments.clone().next() else {
        println!("linux [-v] PROGRAM [ARGUMENTS]");
        return NOT_FOUND;
    };
    // Every program expects some at its start, so refuse without a source.
    startup::require(kest::random::NAME);
    let space = startup::space();
    let memory = Memory::from_raw(startup::require(startup::BUNDLE));
    // SAFETY: This name is only ever given to the bundle.
    let Ok(files) = (unsafe { kest::map::immutable(&space, memory) }) else {
        return CANNOT_RUN;
    };
    let shown = name.escape_ascii();
    let Some(file) = bundle::files(files).find(|file| file.name.as_bytes() == name) else {
        println!("linux: there is no {shown}");
        return NOT_FOUND;
    };
    // SAFETY: Nothing else uses the tables, and `main` runs once.
    let tables = unsafe { &mut *TABLES.0.get() };
    let process = prepare(&space, tables, files, verbose);
    let mut process = match process {
        Ok(process) => process,
        Err(error) => {
            println!("linux: cannot start: {error:?}");
            return CANNOT_RUN;
        }
    };
    if process.start(file.bytes, arguments).is_none() {
        println!("linux: {shown} is not a program that can run here");
        return CANNOT_RUN;
    }
    process.run()
}

/// Set up everything but the program itself.
fn prepare<'a>(
    space: &'a Space,
    tables: &'static mut Tables,
    programs: &'static [u8],
    verbose: bool,
) -> Result<Process<'a>> {
    let own = startup::budget();
    let staging = Buffer::new(space, own.memory(machine::STAGING as u64 / PAGE)?)?;
    let saved = Buffer::new(space, own.memory(process::SAVED_PAGES)?)?;
    let events = own.channel()?;
    let input = Input::start(space, &own, &events)?;
    // Without the service the only files are those of the bundle.
    let files = startup::grant(kest::files::NAME).map(Channel::from_raw);
    let files = files.map(|service| Files::new(service, space, &staging.memory));
    let files = files.transpose().map_err(|_| Error::Gone)?;
    let usage = own.usage()?;
    let budget = own.create(
        (usage.frame_limit - usage.frames).saturating_sub(RESERVED_FRAMES),
        // This program holds a handle to every piece of the other's memory.
        (usage.object_limit - usage.objects) / 2,
    )?;
    let foreign = budget.foreign_space(&events.client(0)?)?;
    tables.regions.backing = Kernel {
        budget,
        space: foreign,
    };
    Ok(Process::new(
        Services {
            staging,
            saved,
            events,
            input,
            files,
            programs,
        },
        tables,
        verbose,
    ))
}
