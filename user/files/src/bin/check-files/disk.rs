//! A disk that loses power when the test says so.
//!
//! It passes requests on to the real disk, but holds back what was written
//! until it is flushed. The test can stop the store after any request and
//! choose the [`Fate`] of what was not flushed. The block service promises
//! only that each such sector has its old or its new value.

use core::ops::Range;
use core::sync::atomic::{AtomicU64, Ordering};
use kest::block::{Block, Description, Disk, FLUSH, READ, Result, SECTOR, Transfer, WRITE, serve};
use kest::map::{Lent, table};
use kest::object::{Budget, Channel, Memory, Space};
use kest::testing::Random;
use kest::{PAGE, rights, startup, thread};

const PASSAGE_PAGES: u64 = 8;
const PASSAGE: usize = PASSAGE_PAGES as usize * PAGE as usize / SECTOR;

/// What becomes of sectors that were written but not flushed.
#[derive(Clone, Copy)]
pub enum Fate {
    /// They keep their old values.
    Lost,
    /// They have their new values for good.
    Kept,
    /// Only the program ended, and the disk goes on. They have their new
    /// values, which are still not flushed and can be lost another time.
    Cached,
    /// Only the last write reached the disk, before all others.
    Reordered,
    /// Each one is lost or not.
    Mixed,
}

impl Fate {
    pub const ALL: [Self; 5] = [
        Self::Lost,
        Self::Kept,
        Self::Cached,
        Self::Reordered,
        Self::Mixed,
    ];
}

/// The budget of the store that runs.
static STORE: AtomicU64 = AtomicU64::new(0);
/// After how many more requests it stops. Zero means never.
static LEFT: AtomicU64 = AtomicU64::new(0);
static FATE: AtomicU64 = AtomicU64::new(0);
static REQUESTS: AtomicU64 = AtomicU64::new(0);
static WRITES: AtomicU64 = AtomicU64::new(0);

/// What the thread that serves this disk needs.
static REAL: AtomicU64 = AtomicU64::new(0);
static SEED: AtomicU64 = AtomicU64::new(0);

/// Put this disk in front of `real`. Returns the end for its clients. Only
/// the thread that serves the disk can receive.
pub fn start(space: &Space, real: Channel, seed: u64) -> kest::Result<Channel> {
    let budget = startup::budget();
    let channel = budget.channel()?;
    REAL.store(real.into_raw(), Ordering::Relaxed);
    SEED.store(seed, Ordering::Relaxed);
    let listen = channel.duplicate(rights::RECEIVE)?;
    thread::spawn(space, &budget, run, listen.into_raw())?;
    channel.duplicate(rights::CALL | rights::DUPLICATE)
}

/// Requests that this disk has carried out for anyone.
pub fn requests() -> u64 {
    REQUESTS.load(Ordering::Relaxed)
}

pub fn writes() -> u64 {
    WRITES.load(Ordering::Relaxed)
}

/// The store that [`stop_after`] stops is all that runs in `budget`. End the
/// one before, if it ended by itself.
pub fn power(budget: Budget) {
    let before = STORE.swap(budget.into_raw(), Ordering::Relaxed);
    if before != 0 {
        let _ = Budget::from_raw(before).destroy();
    }
}

/// Cut the power once `requests` more have been carried out.
pub fn stop_after(requests: u64, fate: Fate) {
    FATE.store(fate as u64, Ordering::Relaxed);
    LEFT.store(requests, Ordering::Relaxed);
}

/// Forget the last [`stop_after`].
pub fn go_on() {
    LEFT.store(0, Ordering::Relaxed);
}

extern "C" fn run(listen: u64) -> ! {
    let space = startup::space();
    let real = Channel::from_raw(REAL.load(Ordering::Relaxed));
    let listen = Channel::from_raw(listen);
    if let Some(mut disk) = Fragile::new(&space, real) {
        serve(&listen, &mut disk);
    }
    // Ending a thread closes no handles. Close this one, because a call to
    // the disk only fails once nobody holds a receiving end.
    drop(listen);
    kest::end_thread()
}

struct Fragile<'a> {
    real: Block<'a>,
    description: Description,
    /// The memory behind `real`.
    passage: Memory,
    /// The new values of the sectors that were `written` since the last
    /// flush.
    recent: Memory,
    written: &'static mut [bool],
    /// The sectors of the last write.
    last: Range<usize>,
    random: Random,
}

impl<'a> Fragile<'a> {
    fn new(space: &'a Space, real: Channel) -> Option<Self> {
        let budget = startup::budget();
        let passage = budget.memory(PASSAGE_PAGES).ok()?;
        let real = Block::new(real, space, &passage).ok()?;
        let description = real.describe().ok()?;
        let bytes = description.sectors * SECTOR as u64;
        Some(Self {
            real,
            description,
            passage,
            recent: budget.memory(bytes.div_ceil(PAGE)).ok()?,
            written: table(space, &budget, description.sectors as usize, || false).ok()?,
            last: 0..0,
            random: Random(SEED.load(Ordering::Relaxed)),
        })
    }

    /// Give the real disk the new values of those sectors that `keep` picks.
    /// The others lose them.
    fn settle(&mut self, mut keep: impl FnMut(usize) -> bool) -> Result<()> {
        let mut sector = 0;
        while sector < self.written.len() {
            let first = sector;
            while sector < self.written.len()
                && sector - first < PASSAGE
                && core::mem::take(&mut self.written[sector])
                && keep(sector)
            {
                sector += 1;
            }
            let sectors = sector - first;
            if sectors > 0 {
                let (at, bytes) = (first * SECTOR, sectors * SECTOR);
                self.passage.copy_from(0, &self.recent, at, bytes)?;
                self.real.ask([WRITE, first as u64, sectors as u64, 0])?;
            }
            // This one was not written, or it was lost, or the passage is
            // full and it still waits.
            if sectors < PASSAGE {
                sector += 1;
            }
        }
        Ok(())
    }

    /// One more request has been carried out. Its answer may never arrive.
    fn count(&mut self) -> Result<()> {
        REQUESTS.fetch_add(1, Ordering::Relaxed);
        let left = LEFT.load(Ordering::Relaxed);
        if left > 0 {
            LEFT.store(left - 1, Ordering::Relaxed);
        }
        if left != 1 {
            return Ok(());
        }
        let store = Budget::from_raw(STORE.swap(0, Ordering::Relaxed));
        store.destroy()?;
        let fate = FATE.load(Ordering::Relaxed);
        match Fate::ALL[fate as usize] {
            Fate::Lost => self.settle(|_| false),
            Fate::Kept => self.settle(|_| true),
            Fate::Cached => Ok(()),
            Fate::Reordered => {
                let last = self.last.clone();
                self.settle(|sector| last.contains(&sector))
            }
            Fate::Mixed => {
                let mut random = Random(self.random.number());
                self.settle(|_| random.below(2) == 0)
            }
        }
    }
}

impl Disk for Fragile<'_> {
    fn describe(&self) -> Description {
        // It outlives every store, whatever the real one does.
        Description {
            volatile: false,
            ..self.description
        }
    }

    fn read(&mut self, transfer: Transfer, memory: &Lent) -> Result<()> {
        let first = transfer.sector as usize;
        let mut done = 0;
        while done < transfer.sectors {
            let sector = first + done;
            let recent = self.written[sector];
            let sectors = self.written[sector..first + transfer.sectors]
                .iter()
                .take(PASSAGE)
                .take_while(|written| **written == recent)
                .count();
            let (source, at) = if recent {
                (&self.recent, sector * SECTOR)
            } else {
                self.real.ask([READ, sector as u64, sectors as u64, 0])?;
                (&self.passage, 0)
            };
            let offset = transfer.offset + done * SECTOR;
            memory.put(offset, source, at, sectors * SECTOR)?;
            done += sectors;
        }
        self.count()
    }

    fn write(&mut self, transfer: Transfer, memory: &Lent) -> Result<()> {
        let sector = transfer.sector as usize;
        let bytes = transfer.sectors * SECTOR;
        memory.get(transfer.offset, &self.recent, sector * SECTOR, bytes)?;
        self.last = sector..sector + transfer.sectors;
        self.written[self.last.clone()].fill(true);
        WRITES.fetch_add(1, Ordering::Relaxed);
        self.count()
    }

    fn flush(&mut self) -> Result<()> {
        self.settle(|_| true)?;
        self.real.ask([FLUSH, 0, 0, 0])?;
        self.count()
    }
}
