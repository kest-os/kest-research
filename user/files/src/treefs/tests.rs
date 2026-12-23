//! Random requests on a disk that fails, compared with a simple model.

use super::format::SLOTS;
use super::*;
use kest::block::SECTOR;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::iter::successors;
use std::rc::Rc;
use std::vec::Vec;
use std::{boxed::Box, format, vec};

const SECTORS: usize = BLOCK / SECTOR;

struct Random(u64);

impl Random {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, limit: u64) -> u64 {
        (self.next() >> 11) % limit
    }
}

type Sector = [u8; SECTOR];

/// A disk with a cache that it writes back in any order.
#[derive(Default)]
struct State {
    durable: HashMap<u64, Sector>,
    /// Every value written to a sector since the last flush.
    pending: HashMap<u64, Vec<Sector>>,
    /// The disk fails once, or for good, after this many requests.
    fails_after: Option<u32>,
    dead: bool,
    /// Whether it has failed since it last lost power.
    failed: bool,
    /// Blocks that must not be written.
    fixed: BTreeSet<u32>,
    /// Blocks that cannot be read.
    unreadable: BTreeSet<u32>,
    /// Where the disk ends.
    end: u32,
    memory: [Vec<u8>; MEMORY],
    /// How many reads and writes there were.
    requests: [u32; 2],
}

/// Blocks that the memory of the disk holds, fewer than some steps write.
const MEMORY: usize = 5;

#[derive(Clone, Default)]
struct FakeDisk(Rc<RefCell<State>>);

impl FakeDisk {
    fn fails(&self, for_good: bool, after: u32) {
        let state = &mut *self.0.borrow_mut();
        state.fails_after = Some(after);
        state.dead = for_good;
    }

    fn has_failed(&self) -> bool {
        self.0.borrow().failed
    }

    /// Whether this request fails. A failed write may still have an effect.
    fn step(state: &mut State) -> Result<()> {
        match &mut state.fails_after {
            Some(0) => {
                state.failed = true;
                if !state.dead {
                    state.fails_after = None;
                }
                Err(Failure::Device)
            }
            Some(left) => {
                *left -= 1;
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Lose power. Each sector keeps any value it had since the last flush.
    fn crash(&self, random: &mut Random) {
        self.go_on();
        let state = &mut *self.0.borrow_mut();
        let mut pending: Vec<_> = state.pending.drain().collect();
        pending.sort_by_key(|(sector, _)| *sector);
        for (sector, values) in pending {
            let kept = random.below(values.len() as u64 + 1) as usize;
            if let Some(value) = values.get(kept) {
                state.durable.insert(sector, *value);
            }
        }
    }

    /// Work again. What was not flushed is still there and can still be lost.
    fn go_on(&self) {
        let state = &mut *self.0.borrow_mut();
        state.fails_after = None;
        state.failed = false;
    }

    fn page(&self, block: u32) -> Page {
        Self::page_of(&self.0.borrow(), block)
    }

    fn page_of(state: &State, block: u32) -> Page {
        let mut page = [0; BLOCK];
        for (index, bytes) in page.as_chunks_mut::<SECTOR>().0.iter_mut().enumerate() {
            let sector = u64::from(block) * SECTORS as u64 + index as u64;
            let written = state.pending.get(&sector).and_then(|values| values.last());
            if let Some(value) = written.or_else(|| state.durable.get(&sector)) {
                *bytes = *value;
            }
        }
        page
    }

    /// Change the disk behind the store's back.
    fn set_page(&self, block: u32, page: &Page) {
        let state = &mut *self.0.borrow_mut();
        for (index, bytes) in page.as_chunks::<SECTOR>().0.iter().enumerate() {
            let sector = u64::from(block) * SECTORS as u64 + index as u64;
            state.pending.remove(&sector);
            state.durable.insert(sector, *bytes);
        }
    }
}

impl Disk for FakeDisk {
    fn capacity(&self) -> u32 {
        MEMORY as u32
    }

    fn copy_out(&self, at: u32, page: &mut Page) {
        page.copy_from_slice(&self.0.borrow().memory[at as usize]);
    }

    fn copy_in(&mut self, at: u32, page: &Page) {
        self.0.borrow_mut().memory[at as usize] = page.to_vec();
    }

    fn read(&mut self, blocks: Range<u32>) -> Result<()> {
        let state = &mut *self.0.borrow_mut();
        state.requests[0] += 1;
        assert!(blocks.end <= state.end, "a read behind the last block");
        let mut result = Self::step(state);
        if blocks
            .clone()
            .any(|block| state.unreadable.contains(&block))
        {
            result = Err(Failure::Device);
        }
        for (at, block) in blocks.enumerate() {
            // A failed read leaves anything in the memory.
            state.memory[at] = match result {
                Ok(()) => Self::page_of(state, block).to_vec(),
                Err(_) => vec![0xbb; BLOCK],
            };
        }
        result
    }

    fn write(&mut self, blocks: Range<u32>) -> Result<()> {
        let state = &mut *self.0.borrow_mut();
        state.requests[1] += 1;
        let result = Self::step(state);
        for (at, block) in blocks.enumerate() {
            assert!(!state.fixed.contains(&block), "a block in use was written");
            let page = state.memory[at].clone();
            for (index, bytes) in page.as_chunks::<SECTOR>().0.iter().enumerate() {
                // Part of a failed write arrives.
                if result.is_ok() || index % 3 == 0 {
                    let sector = u64::from(block) * SECTORS as u64 + index as u64;
                    state.pending.entry(sector).or_default().push(*bytes);
                }
            }
        }
        result
    }

    fn flush(&mut self) -> Result<()> {
        let state = &mut *self.0.borrow_mut();
        Self::step(state)?;
        for (sector, values) in state.pending.drain() {
            if let Some(value) = values.last() {
                state.durable.insert(sector, *value);
            }
        }
        Ok(())
    }
}

type Open = Volume<'static, FakeDisk>;

fn try_open(disk: &FakeDisk, blocks: u32) -> core::result::Result<Open, Unusable> {
    open_with_bits(disk, blocks, blocks)
}

/// Open a disk with fewer bits than it has blocks.
fn open_with_bits(disk: &FakeDisk, blocks: u32, bits: u32) -> core::result::Result<Open, Unusable> {
    disk.0.borrow_mut().end = blocks;
    // The tests are short-lived, and so is what they leak.
    let bitmap = || vec![0; bits.div_ceil(64) as usize].leak();
    // Allocated piece by piece, because it is too large for a test's stack.
    let tables: Box<[Tables]> = (0..1).map(|_| Tables::EMPTY).collect();
    let tables = &mut Box::leak(tables)[0];
    Volume::open(
        disk.clone(),
        u64::from(blocks),
        [bitmap(), bitmap()],
        tables,
    )
}

fn open(disk: &FakeDisk, blocks: u32) -> Open {
    let volume = try_open(disk, blocks).expect("a store");
    audit(&volume);
    volume
}

fn name(text: &str) -> Name {
    Name::new(text.as_bytes()).expect("a valid name")
}

fn write(volume: &mut Open, file: File, position: u64, bytes: &[u8]) -> Result<()> {
    volume.write(file, position, bytes.len(), &mut |offset, part| {
        part.copy_from_slice(&bytes[offset..offset + part.len()]);
        Ok(())
    })
}

fn read(volume: &mut Open, file: File, position: u64, length: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![0xee; length];
    let read = volume.read(file, position, length, &mut |offset, part| {
        bytes[offset..offset + part.len()].copy_from_slice(part);
        Ok(())
    })?;
    bytes.truncate(read);
    Ok(bytes)
}

/// Collect the blocks below a pointer straight from the disk.
fn collect(disk: &FakeDisk, pointer: Pointer, level: usize, blocks: &mut BTreeSet<u32>) {
    if pointer.is_null() {
        return;
    }
    assert!(blocks.insert(pointer.block), "a block has two uses");
    if level > 0 {
        let page = disk.page(pointer.block);
        for index in 0..FANOUT {
            collect(disk, Pointer::get(&page, index), level - 1, blocks);
        }
    }
}

/// The current files use exactly the blocks that are marked. The committed
/// state is on the disk, and from now on nothing may write to it.
fn audit(volume: &Open) {
    let mut current: BTreeSet<u32> = (0..SLOTS).collect();
    for table in volume.root.tables {
        collect(volume.disk.disk(), table, 0, &mut current);
    }
    for entry in volume.tables.files.iter().flatten() {
        let Record {
            contents, height, ..
        } = entry.record;
        collect(volume.disk.disk(), contents, height, &mut current);
    }
    let marked: BTreeSet<u32> = (0..volume.blocks)
        .filter(|&block| volume.usage.is_current(block))
        .collect();
    // A disk that fails makes the store forget blocks.
    let exact = current == marked || volume.disk.disk().has_failed();
    assert!(exact && current.is_subset(&marked), "wrong blocks in use");

    let committed = (0..SLOTS).find_map(|slot| {
        let page = volume.disk.disk().page(slot);
        let root = Root::decode(&page, slot, volume.blocks).ok().flatten();
        root.filter(|root| root.generation == volume.root.generation)
    });
    let committed = committed.expect("the last commit is gone");
    let mut fixed = [committed.slot()].into();
    for table in committed.tables {
        collect(volume.disk.disk(), table, 0, &mut fixed);
        let page = volume.disk.disk().page(table.block);
        for index in 0..RECORDS {
            if table.is_null() {
                break;
            }
            let record = Record::decode(&page, index, volume.blocks).expect("a good record");
            if let Some(record) = record {
                collect(
                    volume.disk.disk(),
                    record.contents,
                    record.height,
                    &mut fixed,
                );
            }
        }
    }
    let used = marked.union(&fixed).count() as u32;
    assert_eq!(volume.usage.free(), volume.blocks - used);
    volume.disk.disk().0.borrow_mut().fixed = fixed;
}

fn sync(volume: &mut Open) -> Result<()> {
    volume.sync()?;
    audit(volume);
    Ok(())
}

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

fn contents(volume: &mut Open) -> Model {
    let mut found = Model::new();
    let mut last = None;
    loop {
        let (file, size, name) = match volume.list(last) {
            Ok(listed) => listed,
            Err(failure) => {
                assert_eq!(failure, Failure::NotFound);
                break;
            }
        };
        let bytes = read(volume, file, 0, size as usize + 9).expect("a readable file");
        assert_eq!(bytes.len() as u64, size);
        assert_eq!(volume.find(name, false), Ok((file, size)));
        let twice = found.insert(name.as_bytes().to_vec(), bytes);
        assert!(twice.is_none(), "a name was listed twice");
        last = Some(file);
    }
    found
}

/// A size or position that is often close to an interesting one.
fn place(random: &mut Random, limit: u64) -> u64 {
    let block = BLOCK as u64;
    let near = match random.below(4) {
        0 => random.below(limit),
        1 => random.below(3 * block),
        2 => random.below(limit / block) * block,
        _ => FANOUT as u64 * block,
    };
    (near + random.below(3)).saturating_sub(1).min(limit)
}

/// One random request on the store and the model. Returns whether it failed
/// because of the disk, which leaves the outcome open.
fn step(volume: &mut Open, model: &mut Model, random: &mut Random, limit: u64) -> bool {
    let text = format!("file {}", random.below(6));
    let key = text.clone().into_bytes();
    let known = model.get(&key).map(Vec::len);
    let found = volume.find(name(&text), false);
    let Some(size) = known else {
        assert_eq!(found, Err(Failure::NotFound));
        let (_, size) = volume.find(name(&text), true).expect("room for a file");
        assert_eq!(size, 0);
        model.insert(key, Vec::new());
        return false;
    };
    let (file, found) = found.expect("a file is missing");
    assert_eq!(found, size as u64);
    let free = volume.usage.free();
    let failure = match random.below(20) {
        0..9 => {
            let position = place(random, limit) as usize;
            let position = if random.below(2) == 0 {
                position.min(size)
            } else {
                position
            };
            let length = 1 + random.below(40_000) as usize;
            let bytes: Vec<u8> = (0..length).map(|_| random.next() as u8).collect();
            let result = write(volume, file, position as u64, &bytes);
            if result.is_ok() {
                let contents = model.get_mut(&key).unwrap();
                let end = position + length;
                contents.resize(size.max(end), 0);
                contents[position..end].copy_from_slice(&bytes);
            }
            result.err()
        }
        9..13 => {
            let new = place(random, limit) as usize;
            let result = volume.resize(file, new as u64);
            if result.is_ok() {
                model.get_mut(&key).unwrap().resize(new, 0);
            }
            result.err()
        }
        13 => {
            volume.remove(file).expect("a removal");
            assert_eq!(volume.remove(file), Err(Failure::NotFound));
            model.remove(&key);
            None
        }
        14 => {
            let new = format!("file {}", random.below(6));
            volume.rename(file, name(&new)).expect("a new name");
            let contents = model.remove(&key).unwrap();
            model.insert(new.into_bytes(), contents);
            None
        }
        _ => {
            let position = place(random, limit) as usize;
            let length = random.below(20_000) as usize;
            let wanted = &model[&key];
            let from = position.min(wanted.len());
            let to = (position + length).min(wanted.len());
            match read(volume, file, position as u64, length) {
                Ok(bytes) => {
                    assert!(bytes == wanted[from..to], "wrong contents");
                    None
                }
                Err(failure) => Some(failure),
            }
        }
    };
    match failure {
        None => false,
        Some(Failure::NoSpace) => {
            let size = model.get(&key).map(|bytes| bytes.len() as u64);
            let now = volume.find(name(&text), false).ok();
            assert_eq!(now.map(|(_, size)| size), size);
            assert_eq!(volume.usage.free(), free, "a refusal changed something");
            false
        }
        Some(failure) => {
            assert_eq!(failure, Failure::Device);
            true
        }
    }
}

/// Seeds to try. Set `KEST_SEED` to try one.
fn seeds(count: u64) -> core::ops::Range<u64> {
    match std::env::var("KEST_SEED") {
        Ok(seed) => {
            let seed = seed.parse().expect("KEST_SEED must be a number");
            seed..seed + 1
        }
        Err(_) => 0..count,
    }
}

/// Lose power after any request to the disk. What comes back is the last
/// sync, or the interrupted one.
#[test]
fn a_crash_leaves_the_last_sync() {
    let mut interrupted = [0; 2];
    for seed in seeds(60) {
        std::println!("seed {seed}");
        let random = &mut Random::new(seed);
        let blocks = [256, 300, 1500][random.below(3) as usize];
        let limit = u64::from(blocks) * BLOCK as u64;
        let disk = FakeDisk::default();
        let mut volume = open(&disk, blocks);
        let mut model = Model::new();
        let mut synced = Model::new();
        for _ in 0..12 {
            let after = random.below(300) as u32;
            disk.fails(true, after);
            let new = loop {
                if random.below(12) == 0 {
                    if sync(&mut volume).is_err() {
                        break Some(model);
                    }
                    synced = model.clone();
                } else if step(&mut volume, &mut model, random, limit) || disk.has_failed() {
                    // Removing a file succeeds even then, but forgets blocks.
                    break None;
                }
                audit(&volume);
            };
            disk.crash(random);
            volume = open(&disk, blocks);
            let found = contents(&mut volume);
            if found != synced {
                assert!(Some(&found) == new.as_ref(), "a mixture of states");
                interrupted[0] += 1;
                synced = found.clone();
            } else if new.is_some() {
                interrupted[1] += 1;
            }
            model = found;
        }
    }
    if std::env::var("KEST_SEED").is_err() {
        assert!(interrupted.iter().all(|&count| count > 5), "too few");
    }
}

/// End only the store after each request of a sync, and lose power later.
/// What the next store found in between is still there.
#[test]
fn a_state_that_was_found_lasts() {
    for seed in seeds(60) {
        std::println!("seed {seed}");
        let random = &mut Random::new(seed);
        let blocks = 256;
        let limit = u64::from(blocks) * BLOCK as u64 / 8;
        let disk = FakeDisk::default();
        let mut volume = open(&disk, blocks);
        let mut model = Model::new();
        for after in 0.. {
            for _ in 0..4 {
                assert!(!step(&mut volume, &mut model, random, limit));
            }
            disk.fails(true, after);
            let synced = sync(&mut volume).is_ok();
            disk.go_on();
            if synced {
                break;
            }
            volume = open(&disk, blocks);
            let found = contents(&mut volume);
            model = found.clone();
            for _ in 0..4 {
                assert!(!step(&mut volume, &mut model, random, limit));
            }
            disk.crash(random);
            volume = open(&disk, blocks);
            assert!(contents(&mut volume) == found, "what was found is gone");
            model = found;
        }
    }
}

/// The disk fails now and then, and the store goes on. No failure harms
/// another file or the last sync, and a later sync succeeds.
#[test]
fn a_store_survives_a_failing_disk() {
    for seed in seeds(60) {
        std::println!("seed {seed}");
        let random = &mut Random::new(seed);
        let blocks = 400;
        let limit = u64::from(blocks) * BLOCK as u64;
        let disk = FakeDisk::default();
        let mut volume = open(&disk, blocks);
        let mut model = Model::new();
        for _ in 0..20 {
            disk.fails(false, random.below(60) as u32);
            let mut syncing = false;
            while disk.0.borrow().fails_after.is_some() {
                syncing = random.below(10) == 0;
                if syncing {
                    let _ = sync(&mut volume);
                } else if step(&mut volume, &mut model, random, limit) {
                    break;
                }
            }
            if !syncing {
                // At most the file of the failed request differs.
                let found = contents(&mut volume);
                let differ = |(name, bytes): &(&Vec<u8>, &Vec<u8>)| model.get(*name) != Some(bytes);
                assert!(found.iter().filter(differ).count() <= 1);
                assert!(model.keys().all(|name| found.contains_key(name)));
                model = found;
            }
            if random.below(2) == 0 {
                sync(&mut volume).expect("a sync on a good disk");
                disk.crash(random);
                volume = open(&disk, blocks);
            }
            assert!(contents(&mut volume) == model, "wrong contents");
        }
    }
}

#[test]
fn a_small_disk_holds_what_the_contract_asks_for() {
    let disk = FakeDisk::default();
    holds_what_the_contract_asks_for(&disk, MIN_BLOCKS, MIN_BLOCKS);
}

/// The bits stand for the ones of the program, and the disk for the largest
/// that they are enough for.
#[test]
fn the_largest_disk_holds_what_the_contract_asks_for() {
    let bits = 1024;
    let disk = FakeDisk::default();
    holds_what_the_contract_asks_for(&disk, 2 * bits, bits);
    // One block more would be promised and could not be kept.
    let disk = FakeDisk::default();
    let refused = open_with_bits(&disk, 2 * bits + 1, bits);
    assert_eq!(refused.err(), Some(Unusable::TooLarge));
    let state = disk.0.borrow();
    assert!(state.durable.is_empty() && state.pending.is_empty());
}

fn holds_what_the_contract_asks_for(disk: &FakeDisk, blocks: u32, bits: u32) {
    let mut volume = open_with_bits(disk, blocks, bits).expect("a store");
    let bytes = u64::from(blocks) * BLOCK as u64;
    for index in 0..62 {
        let (file, _) = volume.find(name(&format!("{index}")), true).unwrap();
        write(&mut volume, file, 0, &[index]).unwrap();
    }
    for (text, size) in [("large", bytes / 4), ("rest", bytes / 3 - bytes / 4)] {
        let (file, _) = volume.find(name(text), true).unwrap();
        for at in (0..size).step_by(1000) {
            write(&mut volume, file, at, &[7; 1000]).unwrap();
        }
    }
    sync(&mut volume).unwrap();
    let before = contents(&mut volume);
    assert_eq!(before.len(), 64);
    let mut volume = open_with_bits(disk, blocks, bits).expect("a store");
    assert!(contents(&mut volume) == before);
}

/// Nothing but a sync gives the last commit's blocks back, so what frees
/// space must never need more of it than is left.
#[test]
fn a_full_store_can_be_emptied() {
    let disk = FakeDisk::default();
    let mut volume = open(&disk, 700);
    let mut files = Vec::new();
    for index in 0..8 {
        let (file, _) = volume.find(name(&format!("{index}")), true).unwrap();
        files.push(file);
    }
    let mut written = 0;
    'full: loop {
        for &file in &files {
            match write(&mut volume, file, written, &[1; BLOCK]) {
                Ok(()) => {}
                Err(Failure::NoSpace) => break 'full,
                Err(failure) => panic!("{failure:?}"),
            }
        }
        written += BLOCK as u64;
    }
    sync(&mut volume).expect("a sync on a full disk");
    audit(&volume);
    for file in files {
        let result = volume.resize(file, 5000);
        if result == Err(Failure::NoSpace) {
            sync(&mut volume).expect("a sync on a full disk");
            volume.resize(file, 5000).expect("a sync gives space back");
        }
        audit(&volume);
    }
    sync(&mut volume).unwrap();
    let mut volume = open(&disk, 700);
    assert!(volume.usage.free() > 600);
    for index in 0..8 {
        let (file, size) = volume.find(name(&format!("{index}")), false).unwrap();
        assert_eq!(size, 5000);
        volume.remove(file).unwrap();
    }
    sync(&mut volume).unwrap();
    assert_eq!(volume.usage.free(), 700 - SLOTS);
}

/// A sparse file that needs every level of maps.
#[test]
fn a_file_can_grow_to_the_size_of_a_large_disk() {
    let blocks = 1 << 19;
    let disk = FakeDisk::default();
    let mut volume = open(&disk, blocks);
    let capacity = u64::from(blocks) * BLOCK as u64;
    let (file, _) = volume.find(name("large"), true).unwrap();
    let mut places = vec![0, 4095, 4096, 2 << 20, (2 << 20) - 3, 1 << 30];
    places.extend([(1 << 30) - 3, capacity - 6]);
    places.sort_unstable();
    for &at in &places {
        write(&mut volume, file, at, &at.to_le_bytes()[..6]).unwrap();
    }
    audit(&volume);
    for request in [capacity + 1, 1 << 50, u64::MAX] {
        assert_eq!(volume.resize(file, request), Err(Failure::NoSpace));
        let result = write(&mut volume, file, request - 1, b"x");
        assert_eq!(result, Err(Failure::NoSpace));
    }
    assert_eq!(
        write(&mut volume, file, u64::MAX, b"xy"),
        Err(Failure::Invalid)
    );
    sync(&mut volume).unwrap();
    let mut volume = open(&disk, blocks);
    let (file, size) = volume.find(name("large"), false).unwrap();
    assert_eq!(size, capacity);
    for (index, &at) in places.iter().enumerate().rev() {
        let end = places.get(index + 1).map_or(6, |next| (next - at).min(6));
        let bytes = read(&mut volume, file, at, end as usize).unwrap();
        assert_eq!(bytes, at.to_le_bytes()[..end as usize]);
        // Cut it off and grow again. It must not come back.
        volume.resize(file, at).unwrap();
        audit(&volume);
        volume.resize(file, capacity).unwrap();
        let after = read(&mut volume, file, at, 9).unwrap();
        assert!(after.iter().all(|&byte| byte == 0));
        audit(&volume);
    }
    volume.resize(file, 0).unwrap();
    sync(&mut volume).unwrap();
    // Only the table is left.
    assert_eq!(volume.usage.free(), blocks - SLOTS - 1);
}

#[test]
fn there_is_room_for_many_files_and_no_number_is_used_twice() {
    let disk = FakeDisk::default();
    let mut volume = open(&disk, 300);
    let mut numbers = BTreeSet::new();
    for index in 0..FILES {
        let (file, _) = volume.find(name(&format!("{index}")), true).unwrap();
        assert!(numbers.insert(file.0));
    }
    let another = name("another");
    assert_eq!(volume.find(another, true), Err(Failure::NoSpace));
    sync(&mut volume).unwrap();
    let (first, ..) = volume.list(None).unwrap();
    volume.remove(first).unwrap();
    let (file, _) = volume.find(another, true).unwrap();
    assert!(numbers.insert(file.0));
    assert_eq!(read(&mut volume, first, 0, 1), Err(Failure::NotFound));
    volume.rename(file, name("1")).unwrap();
    assert_eq!(volume.find(name("1"), false), Ok((file, 0)));
    sync(&mut volume).unwrap();
    assert_eq!(contents(&mut open(&disk, 300)).len(), FILES - 1);
}

#[test]
fn only_a_blank_disk_is_taken() {
    assert_eq!(
        try_open(&FakeDisk::default(), MIN_BLOCKS - 1).err(),
        Some(Unusable::TooSmall)
    );
    // A mark of something else, wherever it is in the first MiB.
    for (block, at) in [(0, 510), (1, 0), (16, 64), (MIN_BLOCKS - 1, 4095)] {
        let disk = FakeDisk::default();
        let mut page = [0; BLOCK];
        page[at] = 1;
        disk.set_page(block, &page);
        assert_eq!(try_open(&disk, 300).err(), Some(Unusable::Foreign));
        assert_eq!(disk.page(block), page);
        assert_eq!(disk.page(1 - block.min(1)), [0; BLOCK]);
    }
    let disk = FakeDisk::default();
    let mut volume = open(&disk, 300);
    assert_eq!(volume.list(None), Err(Failure::NotFound));
    let (file, _) = volume.find(name("a"), true).unwrap();
    write(&mut volume, file, 0, b"kept").unwrap();
    sync(&mut volume).unwrap();
    // The older root takes over if the newer one is damaged, but a store
    // without any intact root is left alone.
    for (slot, expected) in [(0, Ok(0)), (1, Err(Unusable::Damaged))] {
        let mut page = disk.page(slot);
        page[20] ^= 1;
        disk.set_page(slot, &page);
        let opened = try_open(&disk, 300);
        let files = opened.map(|mut volume| contents(&mut volume).len());
        assert_eq!(files, expected);
        assert_eq!(disk.page(slot), page);
    }
}

/// The client can take its memory away in the middle of a write.
#[test]
fn a_write_without_its_bytes_wastes_nothing() {
    let disk = FakeDisk::default();
    let mut volume = open(&disk, 300);
    let (file, _) = volume.find(name("a"), true).unwrap();
    write(&mut volume, file, 0, &[1; 9000]).unwrap();
    let result = volume.write(file, 5000, 100_000, &mut |offset, bytes| {
        bytes.fill(2);
        if offset < 70_000 {
            Ok(())
        } else {
            Err(Failure::Gone)
        }
    });
    assert_eq!(result, Err(Failure::Gone));
    audit(&volume);
    let bytes = read(&mut volume, file, 0, 200_000).unwrap();
    assert!((9000..=75_000).contains(&bytes.len()));
    assert!(bytes[..5000] == [1; 5000]);
    assert!(bytes[5000..].iter().all(|byte| matches!(byte, 1 | 2)));
}

/// Damage to a data block concerns its file only, and is noticed.
#[test]
fn damaged_contents_are_never_returned() {
    let disk = FakeDisk::default();
    let mut volume = open(&disk, 300);
    for text in ["a", "b"] {
        let (file, _) = volume.find(name(text), true).unwrap();
        write(&mut volume, file, 0, text.as_bytes()).unwrap();
    }
    sync(&mut volume).unwrap();
    let mut volume = open(&disk, 300);
    let (file, _) = volume.find(name("a"), false).unwrap();
    let (_, record) = volume.slot(file).unwrap();
    let mut page = disk.page(record.contents.block);
    page[4000] ^= 0x10;
    disk.set_page(record.contents.block, &page);
    assert_eq!(read(&mut volume, file, 0, 1), Err(Failure::Device));
    assert_eq!(write(&mut volume, file, 1, b"x"), Err(Failure::Device));
    let (other, _) = volume.find(name("b"), false).unwrap();
    assert_eq!(read(&mut volume, other, 0, 9).unwrap(), b"b");
    // Replacing all of it needs nothing from the old block.
    write(&mut volume, file, 0, &[9; BLOCK]).unwrap();
    assert_eq!(read(&mut volume, file, 0, 1).unwrap(), [9]);
}

/// A block that arrived damaged is not kept.
#[test]
fn a_second_attempt_asks_the_disk_again() {
    let disk = FakeDisk::default();
    let mut volume = open(&disk, 300);
    let (file, _) = volume.find(name("a"), true).unwrap();
    write(&mut volume, file, 0, b"a").unwrap();
    sync(&mut volume).unwrap();
    let mut volume = open(&disk, 300);
    let (file, _) = volume.find(name("a"), false).unwrap();
    let block = volume.slot(file).unwrap().1.contents.block;
    let good = disk.page(block);
    disk.set_page(block, &[1; BLOCK]);
    assert_eq!(read(&mut volume, file, 0, 1), Err(Failure::Device));
    disk.set_page(block, &good);
    assert_eq!(read(&mut volume, file, 0, 1).unwrap(), b"a");
}

/// Reading ahead makes no file depend on the blocks of another.
#[test]
fn a_block_that_cannot_be_read_concerns_only_its_file() {
    const FILES: [&str; 6] = ["a", "b", "c", "d", "e", "f"];
    let disk = FakeDisk::default();
    let mut volume = open(&disk, 300);
    let files = FILES.map(|text| {
        let (file, _) = volume.find(name(text), true).unwrap();
        write(&mut volume, file, 0, text.as_bytes()).unwrap();
        file
    });
    let bad = volume.slot(files[4]).unwrap().1.contents.block;
    disk.0.borrow_mut().unreadable.insert(bad);
    for (file, text) in files.into_iter().zip(FILES) {
        let expected = if text == "e" {
            Err(Failure::Device)
        } else {
            Ok(text.as_bytes().to_vec())
        };
        assert_eq!(read(&mut volume, file, 0, 1), expected, "{text}");
    }
}

/// A request that fails may have changed the memory or the disk.
#[test]
fn nothing_is_held_after_a_failure() {
    let disk = FakeDisk::default();
    disk.0.borrow_mut().end = 100;
    for block in 0..10 {
        disk.set_page(block, &[block as u8; BLOCK]);
    }
    let mut batch = Batch::new(disk.clone(), 100);
    let mut page = [0; BLOCK];
    batch.read(2, &mut page).unwrap();
    disk.fails(true, 0);
    assert_eq!(batch.read(3, &mut page), Err(Failure::Device));
    disk.go_on();
    batch.read(2, &mut page).unwrap();
    assert_eq!(page, [2; BLOCK]);

    batch.write(5, &[50; BLOCK]).unwrap();
    disk.fails(false, 0);
    assert_eq!(batch.settle(), Err(Failure::Device));
    batch.read(5, &mut page).unwrap();
    assert_eq!(page, disk.page(5));
    assert_ne!(page, [50; BLOCK]);
}

#[test]
fn every_free_block_is_found() {
    let mut bits = [[0; 2]; 2];
    let [current, committed] = &mut bits;
    let mut usage = Usage::new([current, committed], 128);
    while usage.take().is_some() {}
    // Some are behind the last one that was found, others before it.
    for block in [SLOTS, 63, 64, 100, 70, 127, 5] {
        usage.release(Pointer::new(block, &[0; BLOCK]));
        assert_eq!(usage.take(), Some(block));
    }
}

/// Neighbouring blocks move together, in both directions.
#[test]
fn a_large_file_takes_few_requests() {
    let disk = FakeDisk::default();
    let mut volume = open(&disk, 1000);
    let (file, _) = volume.find(name("a"), true).unwrap();
    // The blocks of each part and the map above them fill the memory once.
    let part = [7; (MEMORY - 1) * BLOCK];
    write(&mut volume, file, 0, &part).unwrap();
    disk.0.borrow_mut().requests = [0; 2];
    for at in 1..60 {
        write(&mut volume, file, at * part.len() as u64, &part).unwrap();
    }
    assert_eq!(disk.0.borrow().requests, [0, 59]);
    let all = 60 * part.len();
    assert_eq!(read(&mut volume, file, 0, all).unwrap(), vec![7; all]);
    // The first ones fetch only a few blocks.
    let [reads, _] = disk.0.borrow().requests;
    assert!(reads < 65, "{reads} requests");
}

/// Change a random byte or word, preferring places that mean something.
fn spoil(page: &mut Page, random: &mut Random) {
    for _ in 0..=random.below(3) {
        let near = [300, BLOCK as u64][random.below(2) as usize];
        let at = random.below(near) as usize;
        page[at] = match random.below(3) {
            0 => 0xff,
            1 => random.below(4) as u8,
            _ => random.next() as u8,
        };
    }
}

/// A disk with wrong contents and matching digests, as only an enemy would
/// make it. The store may refuse it, but must neither panic nor hang.
#[test]
fn no_disk_makes_the_store_panic() {
    let blocks = 1500;
    let origin = FakeDisk::default();
    let mut volume = open(&origin, blocks);
    for (text, places) in [
        ("a", vec![0]),
        ("b", vec![9000, 90_000]),
        ("c", vec![1, 3 << 20]),
    ] {
        let (file, _) = volume.find(name(text), true).unwrap();
        for at in places {
            write(&mut volume, file, at, &[5; 5000]).unwrap();
        }
    }
    sync(&mut volume).unwrap();
    let newest = volume.root;
    let mut opened = 0;
    for seed in seeds(3000) {
        std::println!("seed {seed}");
        let random = &mut Random::new(seed);
        let disk = FakeDisk::default();
        disk.0.borrow_mut().durable = origin.0.borrow().durable.clone();
        let mut root = newest;
        let mut table = disk.page(root.tables[0].block);
        let index = random.below(3) as usize;
        let mut record = Record::decode(&table, index, blocks).unwrap().unwrap();
        if record.height > 0 && random.below(2) == 0 {
            // Spoil the topmost map.
            let mut map = disk.page(record.contents.block);
            spoil(&mut map, random);
            disk.set_page(record.contents.block, &map);
            record.contents = Pointer::new(record.contents.block, &map);
            record.encode(&mut table, index);
        } else {
            spoil(&mut table, random);
        }
        disk.set_page(root.tables[0].block, &table);
        root.tables[0] = Pointer::new(root.tables[0].block, &table);
        if random.below(8) == 0 {
            root.tables[1 + random.below(31) as usize] = Pointer {
                block: random.below(1600) as u32,
                digest: 0,
            };
        }
        let mut page = [0; BLOCK];
        root.encode(&mut page);
        disk.set_page(root.slot(), &page);

        let Ok(mut volume) = try_open(&disk, blocks) else {
            continue;
        };
        opened += 1;
        let next = |last: &(File, u64, Name)| volume.list(Some(last.0)).ok();
        let files: Vec<_> = successors(volume.list(None).ok(), next).collect();
        for (file, size, _) in files {
            for at in [0, size / 2, size.saturating_sub(1)] {
                let _ = read(&mut volume, file, at, 5000);
                let _ = write(&mut volume, file, at, b"new");
            }
            let _ = volume.resize(file, size / 2);
            let _ = volume.resize(file, size + 5000);
            let _ = volume.remove(file);
        }
        let _ = sync(&mut volume);
    }
    if std::env::var("KEST_SEED").is_err() {
        assert!((300..2700).contains(&opened), "{opened} were accepted");
    }
}
