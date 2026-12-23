//! Random requests on a disk that fails, compared with a simple model.

use super::format::SLOTS;
use super::*;
use kest::block::SECTOR;
use kest::files::NAME_BYTES;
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
    configured(disk, blocks, bits, "")
}

fn configured(
    disk: &FakeDisk,
    blocks: u32,
    bits: u32,
    settings: &str,
) -> core::result::Result<Open, Unusable> {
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
        Box::leak(Box::new(Limits::parse(settings.as_bytes()).unwrap())),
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

/// Every path with its contents. Those of directories end with a slash.
type Model = BTreeMap<Vec<u8>, Vec<u8>>;

fn contents(volume: &mut Open) -> Model {
    let mut found = Model::new();
    let mut directories = vec![(File::ROOT, Vec::new())];
    while let Some((directory, above)) = directories.pop() {
        let mut last = None;
        loop {
            let (file, kind, name) = match volume.list(directory, last) {
                Ok(listed) => listed,
                Err(failure) => {
                    assert_eq!(failure, Failure::NotFound);
                    break;
                }
            };
            let facts = volume.describe(file).expect("a listed file");
            assert_eq!((facts.kind, facts.directory), (kind, directory));
            assert_eq!(volume.find(directory, name, None), Ok((file, facts)));
            let mut path = [&above, name.as_bytes()].concat();
            let bytes = if kind == Kind::Directory {
                path.push(b'/');
                assert_eq!(facts.size, 0);
                assert_eq!(read(volume, file, 0, 1), Err(Failure::Invalid));
                directories.push((file, path.clone()));
                Vec::new()
            } else {
                read(volume, file, 0, facts.size as usize + 9).expect("a readable file")
            };
            assert_eq!(bytes.len() as u64, facts.size);
            let twice = found.insert(path, bytes);
            assert!(twice.is_none(), "a name was listed twice");
            last = Some(file);
        }
    }
    found
}

/// Find a file in the root, with its size.
fn find(volume: &mut Open, name: Name) -> Result<(File, u64)> {
    let found = volume.find(File::ROOT, name, None);
    found.map(|(file, facts)| (file, facts.size))
}

/// The same, but create it if it is missing.
fn create(volume: &mut Open, name: Name) -> Result<(File, u64)> {
    let found = volume.find(File::ROOT, name, Some(Kind::File));
    found.map(|(file, facts)| (file, facts.size))
}

/// Follow a path of the model.
fn follow(volume: &mut Open, path: &[u8]) -> File {
    let names = path.split(|&byte| byte == b'/').filter_map(Name::new);
    names.fold(File::ROOT, |directory, name| {
        volume.find(directory, name, None).expect("a file").0
    })
}

/// Everything below a path, which ends with a slash.
fn below(model: &Model, path: &[u8]) -> Vec<Vec<u8>> {
    let paths = model.keys().filter(|other| other.starts_with(path));
    paths.filter(|other| *other != path).cloned().collect()
}

/// Move a path of the model as [`Volume::rename`] should. Paths of
/// directories end with a slash, and so do both or neither of these.
fn rename(model: &mut Model, from: &[u8], to: &[u8]) -> Result<()> {
    if from == to {
        return Ok(());
    }
    let is_directory = from.ends_with(b"/");
    let other_kind = match to.strip_suffix(b"/") {
        Some(file) => file.to_vec(),
        None => [to, b"/"].concat(),
    };
    if is_directory && to.starts_with(from) || model.contains_key(&other_kind) {
        return Err(Failure::Invalid);
    }
    if is_directory && !below(model, to).is_empty() {
        return Err(Failure::NotEmpty);
    }
    let mut paths = vec![from.to_vec()];
    if is_directory {
        paths.extend(below(model, from));
    }
    for path in paths {
        let contents = model.remove(&path).unwrap();
        model.insert([to, &path[from.len()..]].concat(), contents);
    }
    Ok(())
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
    let mut directories = vec![Vec::new()];
    directories.extend(model.keys().filter(|path| path.ends_with(b"/")).cloned());
    let somewhere = |random: &mut Random| {
        let above = &directories[random.below(directories.len() as u64) as usize];
        let text = format!("file {}", random.below(6));
        (
            above.clone(),
            name(&text),
            [above, text.as_bytes()].concat(),
        )
    };
    let (above, text, mut key) = somewhere(random);
    let directory = follow(volume, &above);
    let found = volume.find(directory, text, None);
    let is_directory = model.contains_key(&[&key[..], b"/"].concat());
    if is_directory {
        key.push(b'/');
    }
    let Some(size) = model.get(&key).map(Vec::len) else {
        assert_eq!(found, Err(Failure::NotFound));
        let kind = if directories.len() < 5 && random.below(4) == 0 {
            key.push(b'/');
            Kind::Directory
        } else {
            Kind::File
        };
        let found = volume.find(directory, text, Some(kind));
        let (_, facts) = found.expect("room for a file");
        let new = Facts {
            kind,
            size: 0,
            directory,
        };
        assert_eq!(facts, new);
        model.insert(key, Vec::new());
        return false;
    };
    let (file, facts) = found.expect("a file is missing");
    assert_eq!(facts.size, size as u64);
    let request = if is_directory {
        assert_eq!(facts.kind, Kind::Directory);
        // Only what files and directories have in common.
        13 + random.below(2)
    } else {
        random.below(20)
    };
    let free = volume.usage.free();
    let failure = match request {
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
            if is_directory && !below(model, &key).is_empty() {
                assert_eq!(volume.remove(file), Err(Failure::NotEmpty));
            } else {
                volume.remove(file).expect("a removal");
                assert_eq!(volume.remove(file), Err(Failure::NotFound));
                model.remove(&key);
            }
            None
        }
        14 => {
            let (above, text, mut to) = somewhere(random);
            if is_directory {
                to.push(b'/');
            }
            let directory = follow(volume, &above);
            let expected = rename(model, &key, &to);
            assert_eq!(volume.rename(file, directory, text), expected);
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
            let now = volume.find(directory, text, None).ok();
            assert_eq!(now.map(|(_, facts)| facts.size), size);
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
        let (file, _) = create(&mut volume, name(&format!("{index}"))).unwrap();
        write(&mut volume, file, 0, &[index]).unwrap();
    }
    for (text, size) in [("large", bytes / 4), ("rest", bytes / 3 - bytes / 4)] {
        let (file, _) = create(&mut volume, name(text)).unwrap();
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
        let (file, _) = create(&mut volume, name(&format!("{index}"))).unwrap();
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
        let (file, size) = find(&mut volume, name(&format!("{index}"))).unwrap();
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
    let (file, _) = create(&mut volume, name("large")).unwrap();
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
    let (file, size) = find(&mut volume, name("large")).unwrap();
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
        let (file, _) = create(&mut volume, name(&format!("{index}"))).unwrap();
        assert!(numbers.insert(file.0));
    }
    let another = name("another");
    assert_eq!(create(&mut volume, another), Err(Failure::NoSpace));
    sync(&mut volume).unwrap();
    let (first, ..) = volume.list(File::ROOT, None).unwrap();
    volume.remove(first).unwrap();
    let (file, _) = create(&mut volume, another).unwrap();
    assert!(numbers.insert(file.0));
    assert_eq!(read(&mut volume, first, 0, 1), Err(Failure::NotFound));
    volume.rename(file, File::ROOT, name("1")).unwrap();
    assert_eq!(find(&mut volume, name("1")), Ok((file, 0)));
    sync(&mut volume).unwrap();
    assert_eq!(contents(&mut open(&disk, 300)).len(), FILES - 1);
}

/// Give a store with two directories another table, and open it.
fn open_with(change: impl FnOnce(&mut [Record; 3])) -> Option<Unusable> {
    let disk = FakeDisk::default();
    let mut volume = open(&disk, 300);
    let kinds = [Kind::Directory, Kind::Directory, Kind::File];
    for (text, kind) in ["a", "b", "c"].into_iter().zip(kinds) {
        volume.find(File::ROOT, name(text), Some(kind)).unwrap();
    }
    sync(&mut volume).unwrap();
    let mut root = volume.root;
    let mut table = disk.page(root.tables[0].block);
    let read = |index| Record::decode(&table, index, 300).unwrap().unwrap();
    let mut records = core::array::from_fn(read);
    change(&mut records);
    for (index, record) in records.iter().enumerate() {
        record.encode(&mut table, index);
    }
    disk.set_page(root.tables[0].block, &table);
    root.tables[0] = Pointer::new(root.tables[0].block, &table);
    let mut page = [0; BLOCK];
    root.encode(&mut page);
    disk.set_page(root.slot(), &page);
    try_open(&disk, 300).err()
}

#[test]
fn every_directory_must_lead_to_the_root() {
    assert_eq!(open_with(|_| {}), None);
    // One below the other, and a file in the lower one.
    let nested = open_with(|[a, b, c]| (a.directory, b.directory, c.directory) = (0, 1, 2));
    assert_eq!(nested, None);
    let damaged = Some(Unusable::Damaged);
    assert_eq!(open_with(|[a, ..]| a.directory = 1), damaged, "in itself");
    let circle = open_with(|[a, b, _]| (a.directory, b.directory) = (2, 1));
    assert_eq!(circle, damaged);
    assert_eq!(open_with(|[a, ..]| a.directory = 3), damaged, "in a file");
    for nowhere in [4, FILES as Place, FILES as Place + 1, Place::MAX] {
        assert_eq!(open_with(|[.., c]| c.directory = nowhere), damaged);
    }
    assert_eq!(open_with(|[a, ..]| a.size = 1), damaged, "with contents");
}

/// Stores wrote zeroes there before there were directories.
#[test]
fn a_record_that_names_no_directory_is_a_file_in_the_root() {
    let mut table = [0; BLOCK];
    table[..3].copy_from_slice(b"old");
    table[NAME_BYTES] = 7;
    table[NAME_BYTES + 16] = 3;
    let record = Record::decode(&table, 0, 300).unwrap().unwrap();
    assert_eq!((record.kind, record.directory), (Kind::File, ROOT));
    assert_eq!((record.name, record.size), (name("old"), 7));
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
    assert_eq!(volume.list(File::ROOT, None), Err(Failure::NotFound));
    let (file, _) = create(&mut volume, name("a")).unwrap();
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

/// Read a disk from a text. Each line is a block, a position in it and the 32
/// bytes there. Everything else on the disk is zero.
fn saved_disk(text: &str) -> FakeDisk {
    let disk = FakeDisk::default();
    for line in text.lines() {
        let mut parts = line.split(' ');
        let mut number = || parts.next().and_then(|part| part.parse().ok());
        let (block, at) = (number().unwrap(), number().unwrap() as usize);
        let bytes = parts.next().unwrap().as_bytes().as_chunks::<2>().0;
        let mut page = disk.page(block);
        for (byte, digits) in page[at..at + 32].iter_mut().zip(bytes) {
            let digits = core::str::from_utf8(digits).unwrap();
            *byte = u8::from_str_radix(digits, 16).unwrap();
        }
        disk.set_page(block, &page);
    }
    disk
}

/// If this fails, the store can no longer read the disks that it wrote before
/// the change. So never replace the saved disk to make this pass. A store with
/// a new format has to read the old one too.
#[test]
fn files_of_an_earlier_version_stay_readable() {
    // Large enough for a file whose contents are three levels of maps away.
    const BLOCKS: u32 = 300_000;
    let long = "n".repeat(NAME_BYTES);
    // The path, the size and the last bytes.
    let files: [(&str, u64, &[u8]); 6] = [
        ("empty", 0, b""),
        ("short", 11, b"Some text.\n"),
        ("outer/inner/one level", 4098, b"\0far"),
        ("outer/inner/two levels", 2_101_250, b"\0far"),
        ("outer/inner/three levels", 1_073_745_922, b"\0far"),
        (&format!("outer/{long}"), 0, b""),
    ];
    let disk = saved_disk(include_str!("saved-disk.txt"));
    // The second time, the store itself has changed the disk.
    for _ in 0..2 {
        let mut volume = open(&disk, BLOCKS);
        for (path, size, end) in files {
            let file = follow(&mut volume, path.as_bytes());
            assert_eq!(volume.describe(file).unwrap().size, size, "{path}");
            let start = size - end.len() as u64;
            assert_eq!(read(&mut volume, file, start, 99).unwrap(), end, "{path}");
        }
        let removed = find(&mut volume, name("gone"));
        assert_eq!(removed, Err(Failure::NotFound));
        let (new, _) = create(&mut volume, name("new")).unwrap();
        write(&mut volume, new, 0, &[1; 9000]).unwrap();
        sync(&mut volume).unwrap();
    }
}

/// The client can take its memory away in the middle of a write.
#[test]
fn a_write_without_its_bytes_wastes_nothing() {
    let disk = FakeDisk::default();
    let mut volume = open(&disk, 300);
    let (file, _) = create(&mut volume, name("a")).unwrap();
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
        let (file, _) = create(&mut volume, name(text)).unwrap();
        write(&mut volume, file, 0, text.as_bytes()).unwrap();
    }
    sync(&mut volume).unwrap();
    let mut volume = open(&disk, 300);
    let (file, _) = find(&mut volume, name("a")).unwrap();
    let (_, record) = volume.slot(file).unwrap();
    let mut page = disk.page(record.contents.block);
    page[4000] ^= 0x10;
    disk.set_page(record.contents.block, &page);
    assert_eq!(read(&mut volume, file, 0, 1), Err(Failure::Device));
    assert_eq!(write(&mut volume, file, 1, b"x"), Err(Failure::Device));
    let (other, _) = find(&mut volume, name("b")).unwrap();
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
    let (file, _) = volume
        .find(File::ROOT, name("a"), Some(Kind::File))
        .unwrap();
    write(&mut volume, file, 0, b"a").unwrap();
    sync(&mut volume).unwrap();
    let mut volume = open(&disk, 300);
    let (file, _) = volume.find(File::ROOT, name("a"), None).unwrap();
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
        let (file, _) = volume
            .find(File::ROOT, name(text), Some(Kind::File))
            .unwrap();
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
    let (file, _) = volume
        .find(File::ROOT, name("a"), Some(Kind::File))
        .unwrap();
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
        let (file, _) = create(&mut volume, name(text)).unwrap();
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
        let next = |last: &(File, Kind, Name)| volume.list(File::ROOT, Some(last.0)).ok();
        let first = volume.list(File::ROOT, None).ok();
        let files: Vec<_> = successors(first, next).collect();
        for (file, ..) in files {
            let size = volume.describe(file).expect("a listed file").size;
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

#[test]
fn only_live_readers_keep_removed_blocks_in_use() {
    let disk = FakeDisk::default();
    let mut volume = open(&disk, 512);
    let free = volume.usage.free();
    for commit_removal in [true, false] {
        let root = File::ROOT;
        let (file, _) = volume
            .open_file(0, root, root, name("doc"), Opening::New)
            .unwrap();
        volume
            .open_file(1, root, root, name("doc"), Opening::Existing)
            .unwrap();
        write(&mut volume, file, 0, &[7; BLOCK * 3]).unwrap();
        sync(&mut volume).unwrap();
        volume.remove(file).unwrap();
        if commit_removal {
            sync(&mut volume).unwrap();
        }
        let mut recovered = open(&disk, 512);
        assert_eq!(find(&mut recovered, name("doc")).is_err(), commit_removal);
        volume.close(0, file);
        let mut bytes = [0; 8];
        let read = volume.read_open(1, file, BLOCK as u64 - 4, bytes.len(), &mut |at, part| {
            bytes[at..at + part.len()].copy_from_slice(part);
            Ok(())
        });
        assert_eq!(read, Ok((8, 3 * BLOCK as u64)));
        assert_eq!(bytes, [7; 8]);
        volume.reap(|client| client != 1);
        audit(&volume);
        if !commit_removal {
            assert!(volume.usage.free() < free);
            sync(&mut volume).unwrap();
        }
        assert_eq!(volume.usage.free(), free);
    }
}

fn project_store(disk: &FakeDisk, settings: &str) -> Open {
    configured(disk, MIN_BLOCKS, MIN_BLOCKS, settings).unwrap()
}

fn child(store: &mut Open, parent: File, text: &str, kind: Kind) -> File {
    store.find(parent, name(text), Some(kind)).unwrap().0
}

#[test]
fn project_settings_reject_ambiguous_or_incomplete_limits() {
    for bad in [
        "a",
        ":1:2",
        "a:1",
        "a:1:2:3",
        "a:1:2 a:3:4",
        "a/b:1:2",
        "..:0:0",
        "a:-1:0",
        "a:1:4294967296",
    ] {
        assert!(Limits::parse(bad.as_bytes()).is_none(), "{bad}");
    }
    assert!(Limits::parse(b"a:0:0 b:1:2").is_some());
}

#[test]
fn project_growth_counts_each_file_and_its_holes_before_changing_bytes() {
    let mut store = project_store(&FakeDisk::default(), "one:3:3");
    let top = child(&mut store, File::ROOT, "one", Kind::Directory);
    let sub = child(&mut store, top, "sub", Kind::Directory);
    let a = child(&mut store, sub, "a", Kind::File);
    let b = child(&mut store, top, "b", Kind::File);
    write(&mut store, a, 0, b"old").unwrap();
    store.resize(b, BLOCK as u64 + 1).unwrap();
    assert_eq!(
        store.find(sub, name("c"), Some(Kind::Directory)),
        Err(Failure::NoSpace)
    );
    assert_eq!(
        write(&mut store, a, 0, &[1; BLOCK + 1]),
        Err(Failure::NoSpace)
    );
    assert_eq!(read(&mut store, a, 0, BLOCK).unwrap(), b"old");
    assert_eq!(store.resize(a, BLOCK as u64 + 1), Err(Failure::NoSpace));
    write(&mut store, a, 0, b"same block").unwrap();
    store.resize(b, 1).unwrap();
    write(&mut store, a, BLOCK as u64, b"x").unwrap();
    assert_eq!(store.allowance(name("one")).unwrap().blocks, 3);
    store.remove(b).unwrap();
    child(&mut store, top, "new", Kind::Directory);
}

#[test]
fn project_moves_preserve_both_trees() {
    let mut store = project_store(&FakeDisk::default(), "one:4:1 two:1:0 empty:0:0");
    let a = child(&mut store, File::ROOT, "one", Kind::Directory);
    let b = child(&mut store, File::ROOT, "two", Kind::Directory);
    let sub = child(&mut store, a, "sub", Kind::Directory);
    let f = child(&mut store, sub, "file", Kind::File);
    let target = child(&mut store, b, "file", Kind::File);
    let free = child(&mut store, File::ROOT, "free", Kind::Directory);
    for (file, directory, to) in [
        (f, b, "file"),
        (sub, free, "sub"),
        (free, a, "free"),
        (a, File::ROOT, "other"),
        (free, File::ROOT, "empty"),
    ] {
        assert_eq!(
            store.rename(file, directory, name(to)),
            Err(Failure::Invalid)
        );
    }
    assert_eq!(store.find(b, name("file"), None).unwrap().0, target);
    assert_eq!(
        store.find(File::ROOT, name("empty"), Some(Kind::File)),
        Err(Failure::Invalid)
    );
    let empty = child(&mut store, File::ROOT, "empty", Kind::Directory);
    assert_eq!(store.remove(empty), Err(Failure::Invalid));
    assert_eq!(
        store.find(empty, name("x"), Some(Kind::File)),
        Err(Failure::NoSpace)
    );
    store.rename(f, a, name("moved")).unwrap();
    store.rename(free, File::ROOT, name("other")).unwrap();
    assert_eq!(store.allowance(name("one")).unwrap().entries, 2);
    assert_eq!(store.allowance(name("other")), Err(Failure::NotFound));
}

#[test]
fn project_keeps_a_replaced_file_until_the_last_reader_leaves() {
    let mut store = project_store(&FakeDisk::default(), "one:3:1");
    let top = child(&mut store, File::ROOT, "one", Kind::Directory);
    let sub = child(&mut store, top, "sub", Kind::Directory);
    let old = child(&mut store, sub, "old", Kind::File);
    write(&mut store, old, 0, b"kept").unwrap();
    for client in 0..2 {
        store
            .open_file(client, top, sub, name("old"), Opening::Existing)
            .unwrap();
    }
    let new = child(&mut store, top, "new", Kind::File);
    store.rename(new, sub, name("old")).unwrap();
    assert_eq!(
        store.find(top, name("more"), Some(Kind::File)),
        Err(Failure::NoSpace)
    );
    store.rename(new, top, name("new")).unwrap();
    store.remove(sub).unwrap();
    store.close(0, old);
    store.sync().unwrap();
    assert_eq!(write(&mut store, new, 0, b"x"), Err(Failure::NoSpace));
    store.reap(|_| false);
    write(&mut store, new, 0, b"x").unwrap();
    assert_eq!(store.allowance(name("one")).unwrap().entries, 1);
}

#[test]
fn project_reopens_synced_descendants_under_the_current_limits() {
    let disk = FakeDisk::default();
    let mut store = open(&disk, MIN_BLOCKS);
    let top = child(&mut store, File::ROOT, "one", Kind::Directory);
    let sub = child(&mut store, top, "sub", Kind::Directory);
    let data = child(&mut store, sub, "data", Kind::File);
    store.resize(data, 3 * BLOCK as u64).unwrap();
    store.sync().unwrap();
    store.remove(data).unwrap();
    let mut store = project_store(&disk, "one:2:1");
    let used = store.allowance(name("one")).unwrap();
    assert_eq!((used.entries, used.blocks), (2, 3));
    let top = store.find(File::ROOT, name("one"), None).unwrap().0;
    let sub = store.find(top, name("sub"), None).unwrap().0;
    let data = store.find(sub, name("data"), None).unwrap().0;
    assert_eq!(store.resize(data, 4 * BLOCK as u64), Err(Failure::NoSpace));
    store.resize(data, 0).unwrap();
    write(&mut store, data, 0, b"ok").unwrap();
    assert_eq!(store.allowance(name("one")).unwrap().blocks, 1);
}

#[test]
fn project_name_conflict_leaves_the_synced_file_intact() {
    let disk = FakeDisk::default();
    let mut store = open(&disk, MIN_BLOCKS);
    let data = child(&mut store, File::ROOT, "one", Kind::File);
    write(&mut store, data, 0, b"saved").unwrap();
    store.sync().unwrap();
    assert_eq!(
        configured(&disk, MIN_BLOCKS, MIN_BLOCKS, "one:0:0").err(),
        Some(Unusable::NotDirectory)
    );
    let mut store = open(&disk, MIN_BLOCKS);
    let data = follow(&mut store, b"one");
    assert_eq!(read(&mut store, data, 0, 5).unwrap(), b"saved");
}

#[test]
fn project_charges_only_the_steps_that_finished() {
    let mut store = project_store(&FakeDisk::default(), "one:2:17");
    let top = child(&mut store, File::ROOT, "one", Kind::Directory);
    let data = child(&mut store, top, "data", Kind::File);
    let step = STEP as usize * BLOCK;
    let result = store.write(data, 0, step + 1, &mut |at, bytes| {
        if at == step {
            return Err(Failure::Device);
        }
        bytes.fill(1);
        Ok(())
    });
    assert_eq!(result, Err(Failure::Device));
    assert_eq!(store.allowance(name("one")).unwrap().blocks, STEP);
    let more = child(&mut store, top, "more", Kind::File);
    store.resize(more, BLOCK as u64).unwrap();
    assert_eq!(store.resize(more, BLOCK as u64 + 1), Err(Failure::NoSpace));
}
