//! A disk that lives in memory and ends with this program.
//!
//! It is the simplest provider of the block service, to compare others with.
//! Its argument is the number of sectors.
#![no_std]
#![no_main]

use kest::block::{Description, Disk, Result, SECTOR, Transfer, serve};
use kest::map::Lent;
use kest::object::{Channel, Memory};
use kest::{PAGE, startup};

kest::main!(main);

struct RamDisk {
    contents: Memory,
    sectors: u64,
}

impl Disk for RamDisk {
    fn describe(&self) -> Description {
        Description {
            sectors: self.sectors,
            read_only: false,
            volatile: true,
        }
    }

    fn read(&mut self, transfer: Transfer, memory: &Lent) -> Result<()> {
        let at = transfer.sector as usize * SECTOR;
        let bytes = transfer.sectors * SECTOR;
        Ok(memory.put(transfer.offset, &self.contents, at, bytes)?)
    }

    fn write(&mut self, transfer: Transfer, memory: &Lent) -> Result<()> {
        let at = transfer.sector as usize * SECTOR;
        let bytes = transfer.sectors * SECTOR;
        Ok(memory.get(transfer.offset, &self.contents, at, bytes)?)
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

fn main() -> u64 {
    let text = core::str::from_utf8(startup::arguments()).unwrap_or("");
    let sectors: u64 = text.trim().parse().unwrap_or(2048);
    let pages = (sectors * SECTOR as u64).div_ceil(PAGE);
    let Ok(contents) = startup::budget().memory(pages) else {
        return 1;
    };
    let listen = Channel::from_raw(startup::require(startup::LISTEN));
    serve(&listen, &mut RamDisk { contents, sectors }) as u64
}
