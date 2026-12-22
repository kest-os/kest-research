//! A file store on the block service. [`kest_files::treefs`] explains how
//! it works. This program connects it to the disk and to its clients.
#![no_std]
#![no_main]

use core::cell::UnsafeCell;
use kest::block::{self, Block, SECTOR};
use kest::files::{Failure, File, Name, Result, Store, serve};
use kest::map::{Buffer, Lent};
use kest::object::Channel;
use kest::{PAGE, println, startup};
use kest_files::treefs::{BLOCK, Disk, Page, Tables, Volume};

kest::main!(main);

const SECTORS: u64 = (BLOCK / SECTOR) as u64;
/// One bit for each block of 32 GiB. What lies behind is not used, and a disk
/// of more than twice that size is refused.
const WORDS: usize = (32 << 30) / BLOCK / 64;

/// Too large for the stack.
struct Large {
    bitmaps: [[u64; WORDS]; 2],
    tables: Tables,
}

struct Once(UnsafeCell<Large>);
// SAFETY: Only `main` uses it, and only one thread runs `main`, once.
unsafe impl Sync for Once {}

static LARGE: Once = Once(UnsafeCell::new(Large {
    bitmaps: [[0; WORDS]; 2],
    tables: Tables::EMPTY,
}));

/// The program's codes when it cannot go on.
const UNUSABLE: u64 = 1;
const LOST_DISK: u64 = 2;

struct Service<'a> {
    block: Block<'a>,
}

/// Sort out a failure of the block service.
///
/// If its provider ended, writes that were not flushed may be lost, and with
/// them parts of the current state. Only the last sync can be relied on. So
/// this program ends too and leaves it to the next one to find that state.
fn done(result: block::Result<()>) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(block::Failure::Lost | block::Failure::Gone | block::Failure::NotAttached) => {
            kest::exit(LOST_DISK)
        }
        Err(_) => Err(Failure::Device),
    }
}

impl Disk for Service<'_> {
    fn read(&mut self, block: u32, page: &mut Page) -> Result<()> {
        done(self.block.read(u64::from(block) * SECTORS, page))
    }

    fn write(&mut self, block: u32, page: &Page) -> Result<()> {
        done(self.block.write(u64::from(block) * SECTORS, page))
    }

    fn flush(&mut self) -> Result<()> {
        done(self.block.flush())
    }
}

struct Server<'a, D> {
    volume: Volume<'a, D>,
    /// Between the clients' memory and the pages of the volume.
    buffer: &'a Buffer<'a>,
}

impl<D: Disk> Store for Server<'_, D> {
    fn find(&mut self, name: Name, create: bool) -> Result<(File, u64)> {
        self.volume.find(name, create)
    }

    fn read(&mut self, file: File, position: u64, length: usize, memory: &Lent) -> Result<usize> {
        self.volume
            .read(file, position, length, &mut |offset, bytes| {
                self.buffer.mapping.copy_in(0, bytes);
                Ok(memory.put(offset, &self.buffer.memory, 0, bytes.len())?)
            })
    }

    fn write(&mut self, file: File, position: u64, length: usize, memory: &Lent) -> Result<()> {
        self.volume
            .write(file, position, length, &mut |offset, bytes| {
                memory.get(offset, &self.buffer.memory, 0, bytes.len())?;
                self.buffer.mapping.copy_out(0, bytes);
                Ok(())
            })
    }

    fn resize(&mut self, file: File, size: u64) -> Result<()> {
        self.volume.resize(file, size)
    }

    fn rename(&mut self, file: File, name: Name) -> Result<()> {
        self.volume.rename(file, name)
    }

    fn remove(&mut self, file: File) -> Result<()> {
        self.volume.remove(file)
    }

    fn list(&mut self, after: Option<File>) -> Result<(File, u64, Name)> {
        self.volume.list(after)
    }

    fn sync(&mut self) -> Result<()> {
        self.volume.sync()
    }
}

fn main() -> u64 {
    // SAFETY: This is the only place that refers to it, and `main` runs once.
    let large = unsafe { &mut *LARGE.0.get() };
    let space = startup::space();
    let page = || startup::budget().memory(BLOCK as u64 / PAGE);
    let Ok(buffer) = page().and_then(|memory| Buffer::new(&space, memory)) else {
        return UNUSABLE;
    };
    let Ok(memory) = page() else {
        return UNUSABLE;
    };
    let service = Channel::from_raw(startup::require(block::NAME));
    let connected = Block::new(service, &space, &memory)
        .and_then(|block| block.describe().map(|disk| (block, disk.sectors)));
    let (block, sectors) = match connected {
        Ok(connected) => connected,
        Err(failure) => {
            println!("treefs: no disk: {failure:?}");
            return LOST_DISK;
        }
    };
    let [current, committed] = &mut large.bitmaps;
    let volume = Volume::open(
        Service { block },
        sectors / SECTORS,
        [current, committed],
        &mut large.tables,
    );
    match volume {
        Ok(volume) => {
            let listen = Channel::from_raw(startup::require(startup::LISTEN));
            let buffer = &buffer;
            serve(&listen, buffer, &mut Server { volume, buffer }) as u64
        }
        Err(reason) => {
            println!("treefs: cannot use the disk: {reason:?}");
            UNUSABLE
        }
    }
}
