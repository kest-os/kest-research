//! A disk that lives in memory and ends with this program.
//!
//! It is the simplest provider of the block service, to compare others with.
//! Its argument is the number of sectors.
#![no_std]
#![no_main]

use kest::block::{Description, Disk, Result, SECTOR, Transfer, serve};
use kest::map::Mapping;
use kest::object::Channel;
use kest::{PAGE, startup};

kest::main!(main);

struct RamDisk<'a> {
    contents: Mapping<'a>,
}

impl Disk for RamDisk<'_> {
    fn describe(&self) -> Description {
        Description {
            sectors: (self.contents.len() / SECTOR) as u64,
            read_only: false,
        }
    }

    fn read(&mut self, transfer: Transfer, memory: &Mapping<'_>) -> Result<()> {
        let at = transfer.sector as usize * SECTOR;
        memory.copy_from(
            transfer.offset,
            &self.contents,
            at,
            transfer.sectors * SECTOR,
        );
        Ok(())
    }

    fn write(&mut self, transfer: Transfer, memory: &Mapping<'_>) -> Result<()> {
        let at = transfer.sector as usize * SECTOR;
        self.contents
            .copy_from(at, memory, transfer.offset, transfer.sectors * SECTOR);
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        // Nothing here outlives the program. The contract has no word for
        // that, so the promise about flushing is the one this disk breaks.
        Ok(())
    }
}

fn main() -> u64 {
    let text = core::str::from_utf8(startup::arguments()).unwrap_or("");
    let sectors: u64 = text.trim().parse().unwrap_or(2048);
    let space = startup::space();
    let pages = (sectors * SECTOR as u64).div_ceil(PAGE);
    let Ok(memory) = startup::budget().memory(pages) else {
        return 1;
    };
    let Ok(contents) = Mapping::new(&space, &memory, true) else {
        return 1;
    };
    let listen = Channel::from_raw(startup::require("listen"));
    serve(&listen, &space, &mut RamDisk { contents }) as u64
}
