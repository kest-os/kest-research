//! Run a statically linked x86-64 Linux program from the bundle.
//!
//! Each Linux process runs in a foreign space. Kest sends its system calls
//! and faults here as messages. Use `-v` to report unsupported calls.
#![no_std]
#![no_main]

mod calls;
mod clock;
mod files;
mod machine;
mod pipes;
mod process;
mod server;
mod signals;

use core::cell::UnsafeCell;
use kest::files::Files;
use kest::input::Input;
use kest::map::Buffer;
use kest::object::{Channel, Memory, Space};
use kest::{Error, PAGE, Result, bundle, println, startup};
use kest_linux::Errno;
use server::{CANNOT_RUN, Server, Services, Tables};

kest::main!(main);

struct Once(UnsafeCell<Tables>);
// SAFETY: Only `main` uses it, and only one thread runs `main`, once.
unsafe impl Sync for Once {}

/// The process tables are too large for the stack.
static TABLES: Once = Once(UnsafeCell::new(Tables::EMPTY));

/// Linux shells distinguish a missing program (127) from one that cannot run (126).
const NOT_FOUND: u64 = 127;

/// Keep room for the server's own mappings.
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
        println!("usage: with bundle,random linux [-v] PROGRAM [ARGUMENTS]");
        return NOT_FOUND;
    };
    // Linux expects random bytes on the initial stack, even if the program
    // never asks for more.
    let bundle = startup::grant(startup::BUNDLE);
    let random = startup::grant(kest::random::NAME);
    let (Some(bundle), Some(_)) = (bundle, random) else {
        let missing = match (bundle, random) {
            (None, None) => "`bundle` and `random`",
            (None, _) => "`bundle`",
            _ => "`random`",
        };
        println!(
            "linux: missing {missing}. Try `with bundle,random linux {}`",
            text.escape_ascii()
        );
        return CANNOT_RUN;
    };
    let space = startup::space();
    let memory = Memory::from_raw(bundle);
    // SAFETY: This name is only ever given to the bundle.
    let files = match unsafe { kest::map::immutable(&space, memory) } {
        Ok(files) => files,
        Err(error) => {
            println!("linux: cannot map the bundle ({error})");
            return CANNOT_RUN;
        }
    };
    let shown = name.escape_ascii();
    let Some(file) = bundle::files(files).find(|file| file.name.as_bytes() == name) else {
        println!("linux: {shown} not found in the bundle");
        return NOT_FOUND;
    };
    // SAFETY: Nothing else uses the tables, and `main` runs once.
    let tables = unsafe { &mut *TABLES.0.get() };
    let mut server = match prepare(&space, tables, files, verbose) {
        Ok(server) => server,
        Err(error) => {
            println!("linux: cannot start the server ({error})");
            return CANNOT_RUN;
        }
    };
    if let Err(error) = server.start(file.bytes, arguments) {
        match error {
            Errno::NOEXEC => {
                println!("linux: cannot run {shown}. Expected a static x86-64 Linux executable")
            }
            Errno::NOMEM => println!("linux: cannot run {shown}. Out of memory"),
            _ => println!("linux: cannot run {shown} (errno {})", error.0),
        }
        return CANNOT_RUN;
    }
    server.run()
}

fn prepare<'a>(
    space: &'a Space,
    tables: &'static mut Tables,
    programs: &'static [u8],
    verbose: bool,
) -> Result<Server<'a>> {
    let own = startup::budget();
    let staging = Buffer::new(space, own.memory(machine::STAGING as u64 / PAGE)?)?;
    let saved = Buffer::new(space, own.memory(server::SAVED_PAGES)?)?;
    let events = own.channel()?;
    let input = Input::start(space, &own, &events)?;
    // Without the service the only files are those of the bundle.
    let files = startup::grant(kest::files::NAME).map(Channel::from_raw);
    let files = files.map(|service| Files::new(service, space, &staging.memory));
    let files = files.transpose().map_err(|_| Error::Gone)?;
    let usage = own.usage()?;
    let budget = own.create(
        (usage.frame_limit - usage.frames).saturating_sub(RESERVED_FRAMES),
        // Reserve one server handle per memory object the Linux program can create.
        (usage.object_limit - usage.objects) / 2,
    )?;
    Server::new(
        Services {
            space,
            budget,
            staging,
            saved,
            events,
            input,
            files,
            programs,
        },
        tables,
        verbose,
    )
}
