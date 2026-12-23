//! Ask TreeFS how much of a project's allowance is in use.
#![no_std]
#![no_main]

use kest::files::{self, Allowance, Failure, Files};
use kest::object::Channel;
use kest::{println, startup};

kest::main!(main);

fn usage(service: Channel, name: &str) -> files::Result<Allowance> {
    let space = startup::space();
    let memory = startup::budget().memory(1)?;
    Files::new(service, &space, &memory)?.allowance(name.as_bytes())
}

fn main() -> u64 {
    let name = core::str::from_utf8(startup::arguments()).unwrap_or("");
    let Some(service) = startup::grant(files::NAME).filter(|_| !name.is_empty()) else {
        println!("usage: with files limits PROJECT");
        return 1;
    };
    match usage(Channel::from_raw(service), name) {
        Ok(used) => println!(
            "{name}: {} of {} entries, {} of {} blocks (4 KiB each)",
            used.entries, used.entry_limit, used.blocks, used.block_limit
        ),
        Err(Failure::NotFound) => println!("{name}: no project limits configured"),
        Err(failure) => {
            println!("limits: cannot read usage for {name} ({failure:?})");
            return 1;
        }
    }
    0
}
