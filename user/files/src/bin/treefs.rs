//! A file store on the block service. [`kest_files::treefs`] explains how
//! it works. This program connects it to the disk and to its clients.
#![no_std]
#![no_main]

use core::cell::UnsafeCell;
use core::ops::Range;
use kest::block::{self, Block, SECTOR};
use kest::files::{
    Allowance, Facts, Failure, File, Kind, Locks, Name, Opening, Result, Store, serve,
};
use kest::map::{Buffer, Lent};
use kest::object::Channel;
use kest::{PAGE, println, startup};
use kest_files::treefs::{BLOCK, Disk, Limits, Page, Tables, Volume};

kest::main!(main);

const SECTORS: u64 = (BLOCK / SECTOR) as u64;
/// The bitmap covers the first 32 GiB. Reject disks over twice that size.
const WORDS: usize = (32 << 30) / BLOCK / 64;

/// Maximum blocks per disk request. Each step writes fewer blocks.
const TRANSFER: u32 = 32;

/// Too large for the stack.
struct Large {
    bitmaps: [[u64; WORDS]; 2],
    tables: Tables,
    locks: Locks,
}

struct Once(UnsafeCell<Large>);
// SAFETY: Only `main` uses it, and only one thread runs `main`, once.
unsafe impl Sync for Once {}

static LARGE: Once = Once(UnsafeCell::new(Large {
    bitmaps: [[0; WORDS]; 2],
    tables: Tables::EMPTY,
    locks: Locks::EMPTY,
}));

/// Distinguish unusable storage from a lost disk driver.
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
    fn capacity(&self) -> u32 {
        TRANSFER
    }

    fn copy_out(&self, at: u32, page: &mut Page) {
        self.block.memory.copy_out(at as usize * BLOCK, page);
    }

    fn copy_in(&mut self, at: u32, page: &Page) {
        self.block.memory.copy_in(at as usize * BLOCK, page);
    }

    fn read(&mut self, blocks: Range<u32>) -> Result<()> {
        let sector = u64::from(blocks.start) * SECTORS;
        done(self.block.fetch(sector, blocks.len() * BLOCK))
    }

    fn write(&mut self, blocks: Range<u32>) -> Result<()> {
        let sector = u64::from(blocks.start) * SECTORS;
        done(self.block.send(sector, blocks.len() * BLOCK))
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
    fn allowance(&self, name: Name) -> Result<Allowance> {
        self.volume.allowance(name)
    }

    fn find(&mut self, directory: File, name: Name, create: Option<Kind>) -> Result<(File, Facts)> {
        self.volume.find(directory, name, create)
    }

    fn open_file(
        &mut self,
        client: usize,
        root: File,
        directory: File,
        name: Name,
        how: Opening,
    ) -> Result<(File, Kind)> {
        self.volume.open_file(client, root, directory, name, how)
    }

    fn close(&mut self, client: usize, file: File) {
        self.volume.close(client, file);
    }

    fn reap(&mut self, live: impl Fn(usize) -> bool) {
        self.volume.reap(live);
    }

    fn forget(&mut self, client: usize) {
        self.volume.forget(client);
    }

    fn read_open(
        &mut self,
        client: usize,
        file: File,
        position: u64,
        length: usize,
        memory: &Lent,
    ) -> Result<(usize, u64)> {
        self.volume
            .read_open(client, file, position, length, &mut |offset, bytes| {
                self.buffer.mapping.copy_in(0, bytes);
                Ok(memory.put(offset, &self.buffer.memory, 0, bytes.len())?)
            })
    }

    fn describe(&mut self, file: File) -> Result<Facts> {
        self.volume.describe(file)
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

    fn rename(&mut self, file: File, directory: File, name: Name) -> Result<()> {
        self.volume.rename(file, directory, name)
    }

    fn remove(&mut self, file: File) -> Result<()> {
        self.volume.remove(file)
    }

    fn list(&mut self, directory: File, after: Option<File>) -> Result<(File, Kind, Name)> {
        self.volume.list(directory, after)
    }

    fn sync(&mut self) -> Result<()> {
        self.volume.sync()
    }
}

fn main() -> u64 {
    let Some(limits) = Limits::parse(startup::arguments()) else {
        println!("treefs: expected up to 16 distinct projects as NAME:ENTRIES:BLOCKS");
        return UNUSABLE;
    };
    // SAFETY: This is the only place that refers to it, and `main` runs once.
    let large = unsafe { &mut *LARGE.0.get() };
    let space = startup::space();
    let memory = |blocks| startup::budget().memory(u64::from(blocks) * BLOCK as u64 / PAGE);
    let Ok(buffer) = memory(1).and_then(|memory| Buffer::new(&space, memory)) else {
        return UNUSABLE;
    };
    let Ok(memory) = memory(TRANSFER) else {
        return UNUSABLE;
    };
    let service = Channel::from_raw(startup::require(block::NAME));
    let connected = Block::new(service, &space, &memory)
        .and_then(|block| block.describe().map(|disk| (block, disk.sectors)));
    let (block, sectors) = match connected {
        Ok(connected) => connected,
        Err(failure) => {
            println!("treefs: cannot open the disk ({failure})");
            return LOST_DISK;
        }
    };
    let [current, committed] = &mut large.bitmaps;
    let volume = Volume::open(
        Service { block },
        sectors / SECTORS,
        [current, committed],
        &mut large.tables,
        &limits,
    );
    match volume {
        Ok(volume) => {
            let listen = Channel::from_raw(startup::require(startup::LISTEN));
            let buffer = &buffer;
            serve(
                &listen,
                buffer,
                &mut large.locks,
                &mut Server { volume, buffer },
            ) as u64
        }
        Err(reason) => {
            println!("treefs: {reason}");
            UNUSABLE
        }
    }
}
