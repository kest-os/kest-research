//! Keep the last synced state intact while writing changes to free blocks.
//!
//! Write data first, then the maps that refer to it. Keep the updated file
//! table in memory until sync. A sync writes that table to free blocks,
//! flushes the disk and replaces the older of two roots. After an interrupted
//! sync the newest intact root still identifies a complete state.
//!
//! [`Volume::open`] checks each pointer as it walks the tree to discover
//! which blocks are in use. No separate list of free blocks lives on disk.

mod batch;
mod format;
mod limits;
#[cfg(test)]
mod tests;
mod usage;

pub use format::{BLOCK, Page};
pub use limits::Limits;

use batch::Batch;
use core::ops::Range;
use format::{
    FANOUT, MAX_HEIGHT, Place, Pointer, RECORDS, ROOT, Record, Root, SLOTS, TABLES, blocks, height,
    span,
};
use kest::files::{CLIENTS, Facts, Failure, File, Kind, Name, Opening, Result};
use usage::Usage;

/// A disk, and the memory that blocks pass through on their way. A failure
/// means that the disk refused, and that each sector of a write holds its old
/// or new value.
pub trait Disk {
    /// How many blocks the memory holds, at least one.
    fn capacity(&self) -> u32;
    fn copy_out(&self, at: u32, page: &mut Page);
    fn copy_in(&mut self, at: u32, page: &Page);
    /// Read blocks into the memory, from its start.
    fn read(&mut self, blocks: Range<u32>) -> Result<()>;
    /// Write blocks from the start of the memory.
    fn write(&mut self, blocks: Range<u32>) -> Result<()>;
    /// Every write so far survives a crash.
    fn flush(&mut self) -> Result<()>;
}

/// A smaller disk cannot hold 64 files besides what is set aside.
const MIN_BLOCKS: u32 = 256;
/// Set aside so that a sync always finds room for the table.
const FOR_SYNC: u32 = TABLES as u32;
/// Set aside so that a file can be shortened even if the disk is full.
const FOR_SHRINKING: u32 = 8;
/// Data blocks that change in one step, which either happens or does not.
const STEP: u64 = 16;

const FILES: usize = TABLES * RECORDS;
/// No directory lists a removed file. This value never goes to disk.
const REMOVED: Place = Place::MAX;
const _: () = assert!(FILES < REMOVED as usize && CLIENTS <= u32::BITS as usize);

/// Why a disk cannot be used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unusable {
    TooSmall,
    /// A configured project name is already a regular file.
    NotDirectory,
    /// The files could not fill the part of it that the contract promises.
    TooLarge,
    /// It is not blank, and what it holds is not from this store. It is left
    /// as it is.
    Foreign,
    /// It belongs to this store, but parts of it are wrong or cannot be
    /// read. It is left as it is.
    Damaged,
    /// A disk request failed during startup.
    Device,
}

impl core::fmt::Display for Unusable {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::TooSmall => write!(
                f,
                "disk too small (need at least {MIN_BLOCKS} blocks of {BLOCK} bytes)"
            ),
            Self::NotDirectory => {
                f.write_str("a project name is already a file, check the configured directories")
            }
            Self::TooLarge => f.write_str("disk exceeds the supported size"),
            Self::Foreign => f.write_str("unrecognised disk format, left unchanged"),
            Self::Damaged => f.write_str("damaged or unreadable file store, left unchanged"),
            Self::Device => f.write_str("disk request failed while opening the store"),
        }
    }
}

#[derive(Clone, Copy)]
struct Entry {
    project: Option<u8>,
    number: u64,
    record: Record,
}

/// Memory for everything but the two bits for each block.
pub struct Tables {
    files: [Option<Entry>; FILES],
    /// One bit per client that still has the file open.
    readers: [u32; FILES],
    /// Generation of the root when a still-open file lost its name.
    removed_at: [u64; FILES],
    /// The last block seen on each level. Data has level zero.
    pages: [Page; MAX_HEIGHT + 1],
    /// What each page holds, or `None` if that is on no disk.
    held: [Option<Pointer>; MAX_HEIGHT + 1],
}

impl Tables {
    pub const EMPTY: Self = Self {
        files: [None; FILES],
        readers: [0; FILES],
        removed_at: [0; FILES],
        pages: [[0; BLOCK]; MAX_HEIGHT + 1],
        held: [None; MAX_HEIGHT + 1],
    };
}

/// Blocks that one step wrote, and those it replaced.
#[derive(Default)]
struct Change {
    taken: List,
    replaced: List,
}

/// A step touches at most two neighbouring blocks on each map level, or adds
/// one level after another.
const LONGEST: usize = STEP as usize + 2 * MAX_HEIGHT;

#[derive(Default)]
struct List {
    pointers: [Option<Pointer>; LONGEST],
    length: usize,
}

impl List {
    fn push(&mut self, pointer: Pointer) {
        self.pointers[self.length] = Some(pointer);
        self.length += 1;
    }
}

/// Bytes `from..to` of a file.
struct Piece {
    from: u64,
    to: u64,
}

/// Fills a slice with the bytes at an offset of the request.
type Source<'a> = &'a mut dyn FnMut(usize, &mut [u8]) -> Result<()>;
/// Takes the bytes at an offset of the request.
type Sink<'a> = &'a mut dyn FnMut(usize, &[u8]) -> Result<()>;

/// An open store.
pub struct Volume<'a, D> {
    limits: &'a Limits,
    disk: Batch<D>,
    blocks: u32,
    usage: Usage<'a>,
    tables: &'a mut Tables,
    root: Root,
    /// Table blocks that differ from the ones the root names, a bit each.
    stale: u32,
    /// Whether anything happened since the last commit.
    changed: bool,
    /// Files numbered so far.
    numbered: u64,
    /// File numbers survive a move and cannot refer to a reused slot.
    roots: [Option<File>; CLIENTS],
    /// Clients that may still be keeping removed files.
    retained: u32,
}

impl<'a, D: Disk> Volume<'a, D> {
    /// Open a disk of `blocks` blocks, or make it an empty store if it is
    /// blank. If the bitmaps have too few bits, the rest of the disk is
    /// not used. They must cover half of it, so that a third is left for
    /// files after the maps and what is set aside.
    pub fn open(
        disk: D,
        blocks: u64,
        bitmaps: [&'a mut [u64]; 2],
        tables: &'a mut Tables,
        limits: &'a Limits,
    ) -> core::result::Result<Self, Unusable> {
        let bits = bitmaps[0].len().min(bitmaps[1].len()) as u64 * 64;
        let used = blocks.min(bits).min(span(MAX_HEIGHT));
        if used < u64::from(MIN_BLOCKS) {
            return Err(Unusable::TooSmall);
        }
        if blocks > 2 * used {
            return Err(Unusable::TooLarge);
        }
        let blocks = used as u32;
        tables.files.fill(None);
        tables.readers.fill(0);
        tables.held.fill(None);
        let mut volume = Self {
            limits,
            disk: Batch::new(disk, blocks),
            blocks,
            usage: Usage::new(bitmaps, blocks),
            tables,
            root: Root {
                generation: 0,
                tables: [Pointer::NULL; TABLES],
            },
            stale: 0,
            changed: true,
            numbered: 0,
            roots: [None; CLIENTS],
            retained: 0,
        };
        let mut newest: Option<Root> = None;
        let mut damaged = false;
        for slot in 0..SLOTS {
            let page = &mut volume.tables.pages[0];
            volume.disk.read(slot, page).map_err(|_| Unusable::Device)?;
            match Root::decode(page, slot, blocks) {
                Ok(None) => {}
                Err(_) => damaged = true,
                Ok(Some(root)) => {
                    if newest.is_none_or(|other| other.generation < root.generation) {
                        newest = Some(root);
                    }
                }
            }
        }
        match newest {
            Some(root) => {
                // The last store may have ended before it flushed this root.
                // The state before it is overwritten from now on.
                volume.disk.flush().map_err(|_| Unusable::Device)?;
                volume.load_files(root)?;
            }
            None if damaged => return Err(Unusable::Damaged),
            None if !volume.is_blank()? => return Err(Unusable::Foreign),
            None => volume.sync().map_err(|_| Unusable::Device)?,
        }
        Ok(volume)
    }

    /// Whether the start of the disk is empty. Every common partition table
    /// and file system leaves a mark there.
    fn is_blank(&mut self) -> core::result::Result<bool, Unusable> {
        for block in 0..MIN_BLOCKS {
            let page = &mut self.tables.pages[0];
            self.disk.read(block, page).map_err(|_| Unusable::Device)?;
            if page.iter().any(|&byte| byte != 0) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn load_files(&mut self, root: Root) -> core::result::Result<(), Unusable> {
        for (at, &table) in root.tables.iter().enumerate() {
            self.claim(table, 0)?;
            // The page stays, because only maps are read in the loop.
            self.load(table, 0).map_err(|_| Unusable::Damaged)?;
            for index in 0..RECORDS {
                let record = Record::decode(&self.tables.pages[0], index, self.blocks)
                    .map_err(|_| Unusable::Damaged)?;
                if let Some(record) = record {
                    self.claim(record.contents, record.height)?;
                    let slot = at * RECORDS + index;
                    self.tables.files[slot] = Some(Entry {
                        project: None,
                        number: self.number(slot),
                        record,
                    });
                }
            }
        }
        if !self.is_tree() {
            return Err(Unusable::Damaged);
        }
        self.restore_projects()?;
        self.root = root;
        self.usage.commit();
        self.changed = false;
        Ok(())
    }

    /// Mark everything below a pointer as used. Each block can be claimed
    /// only once, so this ends whatever the disk contains.
    fn claim(&mut self, pointer: Pointer, level: usize) -> core::result::Result<(), Unusable> {
        if pointer.is_null() {
            return Ok(());
        }
        if !self.usage.claim(pointer.block) {
            return Err(Unusable::Damaged);
        }
        if level > 0 {
            self.load(pointer, level).map_err(|_| Unusable::Damaged)?;
            for index in 0..FANOUT {
                self.claim(self.child(level, index), level - 1)?;
            }
        }
        Ok(())
    }

    // Blocks.

    /// Bring a block into the page of its level.
    fn load(&mut self, pointer: Pointer, level: usize) -> Result<()> {
        if self.tables.held[level] == Some(pointer) {
            return Ok(());
        }
        self.tables.held[level] = None;
        let page = &mut self.tables.pages[level];
        if pointer.is_null() {
            page.fill(0);
        } else {
            self.disk.read(pointer.block, page)?;
            // From here on every pointer in memory can be followed.
            let intact = Pointer::new(pointer.block, page) == pointer
                && (level == 0
                    || (0..FANOUT).all(|at| Pointer::get(page, at).is_valid(self.blocks)));
            if !intact {
                self.disk.forget();
                return Err(Failure::Device);
            }
        }
        self.tables.held[level] = Some(pointer);
        Ok(())
    }

    /// Write the page of a level to a free block.
    fn store(&mut self, change: &mut Change, level: usize) -> Result<Pointer> {
        let block = self.usage.take().ok_or(Failure::NoSpace)?;
        let page = &self.tables.pages[level];
        let pointer = Pointer::new(block, page);
        change.taken.push(pointer);
        self.disk.write(block, page)?;
        self.tables.held[level] = Some(pointer);
        Ok(pointer)
    }

    /// The page of a level, to change it.
    fn page(&mut self, level: usize) -> &mut Page {
        self.tables.held[level] = None;
        &mut self.tables.pages[level]
    }

    fn child(&self, level: usize, index: usize) -> Pointer {
        Pointer::get(&self.tables.pages[level], index)
    }

    /// Wait for the writes of a step. Then give up the blocks that are no
    /// longer needed, whichever they are.
    fn finish<T>(&mut self, change: &Change, result: Result<T>) -> Result<T> {
        let written = self.disk.settle();
        let result = result.and_then(|value| written.map(|()| value));
        let list = match result {
            Ok(_) => &change.replaced,
            Err(_) => &change.taken,
        };
        for &pointer in list.pointers.iter().flatten() {
            self.usage.release(pointer);
        }
        result
    }

    fn room(&self, needed: u64, reserve: u32) -> Result<()> {
        if u64::from(self.usage.free()) < needed + u64::from(reserve) {
            return Err(Failure::NoSpace);
        }
        Ok(())
    }

    // Trees. Each of these functions uses only the pages of its own level
    // and of those below.

    /// Write a piece below `pointer`, whose first data block is number
    /// `base` of the file. Returns the pointer that replaces it.
    fn write_below(
        &mut self,
        change: &mut Change,
        pointer: Pointer,
        level: usize,
        base: u64,
        piece: &Piece,
        source: Source<'_>,
    ) -> Result<Pointer> {
        if level == 0 {
            let start = base * BLOCK as u64;
            let within = |position: u64| position.saturating_sub(start).min(BLOCK as u64) as usize;
            let (from, to) = (within(piece.from), within(piece.to));
            if (from, to) != (0, BLOCK) {
                self.load(pointer, 0)?;
            }
            let offset = start + from as u64 - piece.from;
            source(offset as usize, &mut self.page(0)[from..to])?;
        } else {
            self.load(pointer, level)?;
            let below = span(level - 1);
            let first = (piece.from / BLOCK as u64).saturating_sub(base) / below;
            let last = ((piece.to - 1) / BLOCK as u64 - base) / below;
            for index in first..=last.min(FANOUT as u64 - 1) {
                let old = self.child(level, index as usize);
                let base = base + index * below;
                let new = self.write_below(change, old, level - 1, base, piece, source)?;
                new.set(self.page(level), index as usize);
            }
        }
        let new = self.store(change, level)?;
        change.replaced.push(pointer);
        Ok(new)
    }

    /// Copy the maps that lead to the first `keep` data blocks and also to
    /// others, without those others.
    fn trim(
        &mut self,
        change: &mut Change,
        pointer: Pointer,
        level: usize,
        keep: u64,
    ) -> Result<Pointer> {
        if keep == 0 {
            return Ok(Pointer::NULL);
        }
        if pointer.is_null() || keep >= span(level) {
            return Ok(pointer);
        }
        self.load(pointer, level)?;
        let below = span(level - 1);
        let whole = (keep / below) as usize;
        let partial = self.trim(change, self.child(level, whole), level - 1, keep % below)?;
        let page = self.page(level);
        page[whole * Pointer::BYTES..].fill(0);
        partial.set(page, whole);
        self.store(change, level)
    }

    /// Release what [`Self::trim`] left out or copied.
    ///
    /// If a map cannot be read, the blocks below it stay in use until the
    /// disk is opened again.
    fn release_after(&mut self, pointer: Pointer, level: usize, keep: u64, removal_synced: bool) {
        if pointer.is_null() || keep >= span(level) {
            return;
        }
        if removal_synced {
            self.usage.forget(pointer);
        }
        self.usage.release(pointer);
        if level > 0 && self.load(pointer, level).is_ok() {
            let below = span(level - 1);
            for index in keep / below..FANOUT as u64 {
                let child = self.child(level, index as usize);
                self.release_after(
                    child,
                    level - 1,
                    keep.saturating_sub(index * below),
                    removal_synced,
                );
            }
        }
    }

    // Files.

    /// The low digits say where the file is, the others make it unique.
    fn number(&mut self, slot: usize) -> u64 {
        self.numbered += 1;
        self.numbered * FILES as u64 + slot as u64
    }

    /// Where something of either kind is.
    fn any(&self, file: File) -> Result<(usize, Record)> {
        let slot = (file.0 % FILES as u64) as usize;
        match self.tables.files[slot] {
            Some(entry) if entry.number == file.0 && entry.record.directory != REMOVED => {
                Ok((slot, entry.record))
            }
            _ => Err(Failure::NotFound),
        }
    }

    /// Where a file is.
    fn slot(&self, file: File) -> Result<(usize, Record)> {
        let (slot, record) = self.any(file)?;
        match record.kind {
            Kind::File => Ok((slot, record)),
            Kind::Directory => Err(Failure::Invalid),
        }
    }

    fn directory(&self, file: File) -> Result<Place> {
        if file == File::ROOT {
            return Ok(ROOT);
        }
        let (slot, record) = self.any(file)?;
        match record.kind {
            Kind::Directory => Ok(slot as Place + 1),
            Kind::File => Err(Failure::Invalid),
        }
    }

    /// What is in a directory, from a slot on.
    fn members(&self, directory: Place, first: usize) -> impl Iterator<Item = (usize, &Entry)> {
        let files = self.tables.files.iter().enumerate().skip(first);
        files.filter_map(move |(slot, entry)| {
            let entry = entry.as_ref()?;
            (entry.record.directory == directory).then_some((slot, entry))
        })
    }

    fn named(&self, directory: Place, name: Name) -> Option<(usize, &Entry)> {
        self.members(directory, 0)
            .find(|(_, entry)| entry.record.name == name)
    }

    /// What is at a place other than the root.
    fn at(&self, place: Place) -> Option<&Entry> {
        self.tables.files.get(usize::from(place) - 1)?.as_ref()
    }

    /// Whether everything is in a directory that leads to the root. A damaged
    /// table can lead in a circle.
    fn is_tree(&self) -> bool {
        self.tables.files.iter().flatten().all(|entry| {
            let mut place = entry.record.directory;
            for _ in 0..=FILES {
                if place == ROOT {
                    return true;
                }
                match self.at(place) {
                    Some(above) if above.record.kind == Kind::Directory => {
                        place = above.record.directory;
                    }
                    _ => return false,
                }
            }
            false
        })
    }

    /// Whether a directory is the one at `other` or somewhere below it.
    fn is_within(&self, mut place: Place, other: Place) -> bool {
        while place != other
            && place != ROOT
            && let Some(entry) = self.at(place)
        {
            place = entry.record.directory;
        }
        place == other
    }

    /// Replace a record and remember to write it.
    fn update(&mut self, slot: usize, record: Record) {
        if let Some(entry) = &mut self.tables.files[slot] {
            entry.record = record;
        }
        self.touch(slot);
    }

    fn touch(&mut self, slot: usize) {
        self.stale |= 1 << (slot / RECORDS);
        self.changed = true;
    }

    fn facts(&self, record: &Record) -> Facts {
        let directory = match record.directory {
            ROOT => None,
            place => self.at(place),
        };
        Facts {
            kind: record.kind,
            size: record.size,
            directory: directory.map_or(File::ROOT, |entry| File(entry.number)),
        }
    }

    pub fn find(
        &mut self,
        directory: File,
        name: Name,
        create: Option<Kind>,
    ) -> Result<(File, Facts)> {
        let directory = self.directory(directory)?;
        if let Some((_, entry)) = self.named(directory, name) {
            return Ok((File(entry.number), self.facts(&entry.record)));
        }
        let kind = create.ok_or(Failure::NotFound)?;
        let project = self.project_for_creation(directory, name, kind)?;
        let slot = self.tables.files.iter().position(Option::is_none);
        let slot = slot.ok_or(Failure::NoSpace)?;
        let number = self.number(slot);
        let record = Record {
            name,
            kind,
            directory,
            size: 0,
            height: 0,
            contents: Pointer::NULL,
        };
        self.tables.files[slot] = Some(Entry {
            number,
            record,
            project,
        });
        self.touch(slot);
        Ok((File(number), self.facts(&record)))
    }

    /// Register the reader before the next request can replace the name.
    pub fn open_file(
        &mut self,
        client: usize,
        root: File,
        directory: File,
        name: Name,
        how: Opening,
    ) -> Result<(File, Kind)> {
        if self.roots[client].is_some_and(|old| old != root) {
            return Err(Failure::Invalid);
        }
        let place = self.directory(directory)?;
        if !self.inside(place, root) {
            return Err(Failure::NotFound);
        }
        if how == Opening::New && self.named(place, name).is_some() {
            return Err(Failure::Exists);
        }
        let create = (how != Opening::Existing).then_some(Kind::File);
        let (file, facts) = self.find(directory, name, create)?;
        if facts.kind == Kind::File {
            self.roots[client] = Some(root);
            self.tables.readers[(file.0 % FILES as u64) as usize] |= 1 << client;
        }
        Ok((file, facts.kind))
    }

    fn inside(&self, directory: Place, root: File) -> bool {
        root == File::ROOT
            || self
                .directory(root)
                .is_ok_and(|top| self.is_within(directory, top))
    }

    pub fn close(&mut self, client: usize, file: File) {
        let slot = (file.0 % FILES as u64) as usize;
        if self.tables.files[slot].is_some_and(|entry| entry.number == file.0) {
            self.close_slot(client, slot);
        }
    }

    fn close_slot(&mut self, client: usize, slot: usize) {
        self.tables.readers[slot] &= !(1 << client);
        if self.tables.readers[slot] == 0
            && let Some(entry) = self.tables.files[slot]
            && entry.record.directory == REMOVED
        {
            self.tables.files[slot] = None;
            let synced = self.tables.removed_at[slot] != self.root.generation;
            self.release_after(entry.record.contents, entry.record.height, 0, synced);
        }
    }

    pub fn reap(&mut self, live: impl Fn(usize) -> bool) {
        let mut remaining = self.retained;
        while remaining != 0 {
            let client = remaining.trailing_zeros() as usize;
            remaining &= remaining - 1;
            if !live(client) {
                self.forget(client);
            }
        }
    }

    pub fn forget(&mut self, client: usize) {
        self.retained &= !(1 << client);
        if self.roots[client].take().is_some() {
            for slot in 0..FILES {
                if self.tables.readers[slot] & (1 << client) != 0 {
                    self.close_slot(client, slot);
                }
            }
        }
    }

    pub fn read_open(
        &mut self,
        client: usize,
        file: File,
        position: u64,
        length: usize,
        sink: Sink<'_>,
    ) -> Result<(usize, u64)> {
        let slot = (file.0 % FILES as u64) as usize;
        let entry = self.tables.files[slot].ok_or(Failure::NotFound)?;
        let root = self.roots[client].ok_or(Failure::NotFound)?;
        let directory = entry.record.directory;
        if entry.number != file.0
            || self.tables.readers[slot] & (1 << client) == 0
            || directory != REMOVED && !self.inside(directory, root)
        {
            return Err(Failure::NotFound);
        }
        let bytes = self.read_record(entry.record, position, length, sink)?;
        Ok((bytes, entry.record.size))
    }

    pub fn describe(&self, file: File) -> Result<Facts> {
        self.any(file).map(|(_, record)| self.facts(&record))
    }

    /// A file never changes its slot, and its number tells the slot even
    /// after it is gone.
    pub fn list(&self, directory: File, after: Option<File>) -> Result<(File, Kind, Name)> {
        let directory = self.directory(directory)?;
        let first = after.map_or(0, |file| (file.0 % FILES as u64) as usize + 1);
        let next = self.members(directory, first).next();
        next.map(|(_, entry)| (File(entry.number), entry.record.kind, entry.record.name))
            .ok_or(Failure::NotFound)
    }

    pub fn rename(&mut self, file: File, directory: File, name: Name) -> Result<()> {
        let (slot, record) = self.any(file)?;
        let directory = self.directory(directory)?;
        if self.is_within(directory, slot as Place + 1) {
            return Err(Failure::Invalid);
        }
        if directory == record.directory && name == record.name {
            return Ok(());
        }
        // Check both paths before a replacement can remove its target.
        if self.project(record.directory) != self.project(directory)
            || record.directory == ROOT && self.limits.index(record.name).is_some()
            || directory == ROOT && self.limits.index(name).is_some()
        {
            return Err(Failure::Invalid);
        }
        match self.named(directory, name) {
            Some((_, other)) if other.record.kind != record.kind => return Err(Failure::Invalid),
            Some((_, other)) => self.remove(File(other.number))?,
            None => {}
        }
        let record = Record {
            name,
            directory,
            ..record
        };
        self.update(slot, record);
        Ok(())
    }

    pub fn remove(&mut self, file: File) -> Result<()> {
        let (slot, record) = self.any(file)?;
        if record.directory == ROOT && self.limits.index(record.name).is_some() {
            return Err(Failure::Invalid);
        }
        // Only a directory can hold something. Looking takes a while.
        if record.kind == Kind::Directory && self.members(slot as Place + 1, 0).next().is_some() {
            return Err(Failure::NotEmpty);
        }
        // A whole-store client could have moved the file or an ancestor
        // outside a reader's directory and written new bytes there.
        let mut readers = self.tables.readers[slot];
        while readers != 0 {
            let client = readers.trailing_zeros() as usize;
            readers &= readers - 1;
            if !self.roots[client].is_some_and(|root| self.inside(record.directory, root)) {
                self.tables.readers[slot] &= !(1 << client);
            }
        }
        if self.tables.readers[slot] == 0 {
            self.tables.files[slot] = None;
            self.release_after(record.contents, record.height, 0, false);
        } else if let Some(entry) = &mut self.tables.files[slot] {
            self.retained |= self.tables.readers[slot];
            entry.record.directory = REMOVED;
            self.tables.removed_at[slot] = self.root.generation;
        }
        self.touch(slot);
        Ok(())
    }

    /// Pass up to `length` bytes to `sink`, each piece with its offset from
    /// `position`. Returns how many there were.
    pub fn read(
        &mut self,
        file: File,
        position: u64,
        length: usize,
        sink: Sink<'_>,
    ) -> Result<usize> {
        let (_, record) = self.slot(file)?;
        self.read_record(record, position, length, sink)
    }

    fn read_record(
        &mut self,
        record: Record,
        position: u64,
        length: usize,
        sink: Sink<'_>,
    ) -> Result<usize> {
        let length = record.size.saturating_sub(position).min(length as u64) as usize;
        let mut done = 0;
        while done < length {
            let at = position + done as u64;
            let block = at / BLOCK as u64;
            let mut pointer = record.contents;
            for level in (1..=record.height).rev() {
                self.load(pointer, level)?;
                let index = block / span(level - 1) % FANOUT as u64;
                pointer = self.child(level, index as usize);
            }
            self.load(pointer, 0)?;
            let start = (at % BLOCK as u64) as usize;
            let bytes = (length - done).min(BLOCK - start);
            sink(done, &self.tables.pages[0][start..start + bytes])?;
            done += bytes;
        }
        Ok(length)
    }

    /// Write `length` bytes, at least one, that `source` supplies.
    pub fn write(
        &mut self,
        file: File,
        position: u64,
        length: usize,
        source: Source<'_>,
    ) -> Result<()> {
        let (slot, record) = self.slot(file)?;
        let end = position
            .checked_add(length as u64)
            .ok_or(Failure::Invalid)?;
        self.fits(slot, &record, position, end)?;
        if position > record.size {
            self.extend(slot, position)?;
        }
        self.raise(slot, height(end))?;
        let mut from = position;
        while from < end {
            let to = end.min((from / BLOCK as u64 + STEP) * BLOCK as u64);
            let mut part = |offset: usize, bytes: &mut [u8]| {
                source((from - position) as usize + offset, bytes)
            };
            self.write_step(slot, from, to, &mut part)?;
            from = to;
        }
        Ok(())
    }

    /// Change the size. New bytes are zero.
    pub fn resize(&mut self, file: File, size: u64) -> Result<()> {
        let (slot, record) = self.slot(file)?;
        if size > record.size {
            self.fits(slot, &record, size, size)?;
            self.extend(slot, size)
        } else {
            self.shorten(slot, record, size)
        }
    }

    /// Refuse to write `from..to` unless every block that this could take is
    /// there. Afterwards nothing fails for lack of space.
    fn fits(&self, slot: usize, record: &Record, from: u64, to: u64) -> Result<()> {
        let size = to.max(record.size);
        if blocks(size) > u64::from(self.blocks) {
            return Err(Failure::NoSpace);
        }
        self.check_growth(slot, blocks(size) - blocks(record.size))?;
        let height = height(size).max(record.height);
        // The end of the file as it was, the levels added on top, and two
        // blocks on each level that are copied before the old are released.
        let mut needed = 1 + 4 * height as u64;
        if from < to {
            let (first, last) = (from / BLOCK as u64, (to - 1) / BLOCK as u64);
            needed += (0..=height)
                .map(|level| last / span(level) - first / span(level) + 1)
                .sum::<u64>();
        }
        self.room(needed, FOR_SYNC + FOR_SHRINKING)
    }

    /// Make a file longer without writing to the new part.
    fn extend(&mut self, slot: usize, size: u64) -> Result<()> {
        let Some(Entry { record, .. }) = self.tables.files[slot] else {
            return Err(Failure::NotFound);
        };
        let end = blocks(record.size) * BLOCK as u64;
        if record.size < end.min(size) {
            // Cut-off bytes may follow the old end.
            self.write_step(slot, record.size, end.min(size), &mut |_, bytes| {
                bytes.fill(0);
                Ok(())
            })?;
        }
        self.raise(slot, height(size))?;
        if let Some(entry) = &mut self.tables.files[slot] {
            entry.record.size = size;
        }
        self.touch(slot);
        Ok(())
    }

    /// Put maps above the contents of a file until it has this height.
    fn raise(&mut self, slot: usize, height: usize) -> Result<()> {
        let Some(Entry { mut record, .. }) = self.tables.files[slot] else {
            return Err(Failure::NotFound);
        };
        if record.height >= height {
            return Ok(());
        }
        let mut change = Change::default();
        let result = (record.height + 1..=height).try_for_each(|level| {
            if !record.contents.is_null() {
                let page = self.page(level);
                page.fill(0);
                record.contents.set(page, 0);
                record.contents = self.store(&mut change, level)?;
            }
            record.height = level;
            Ok(())
        });
        self.finish(&change, result)?;
        self.update(slot, record);
        Ok(())
    }

    /// Write at most [`STEP`] blocks, or change nothing.
    fn write_step(&mut self, slot: usize, from: u64, to: u64, source: Source<'_>) -> Result<()> {
        let Some(Entry { mut record, .. }) = self.tables.files[slot] else {
            return Err(Failure::NotFound);
        };
        let piece = Piece { from, to };
        let mut change = Change::default();
        let result = self.write_below(
            &mut change,
            record.contents,
            record.height,
            0,
            &piece,
            source,
        );
        record.contents = self.finish(&change, result)?;
        record.size = record.size.max(to);
        self.update(slot, record);
        Ok(())
    }

    fn shorten(&mut self, slot: usize, old: Record, size: u64) -> Result<()> {
        let mut record = Record { size, ..old };
        let keep = blocks(size);
        if keep < blocks(old.size) {
            self.room(MAX_HEIGHT as u64, FOR_SYNC)?;
            record.height = height(size);
            for level in (record.height + 1..=old.height).rev() {
                self.load(record.contents, level)?;
                record.contents = self.child(level, 0);
            }
            let mut change = Change::default();
            let result = self.trim(&mut change, record.contents, record.height, keep);
            record.contents = self.finish(&change, result)?;
            self.release_after(old.contents, old.height, keep, false);
        }
        self.update(slot, record);
        Ok(())
    }

    // Commits.

    /// Make the current state the one that the next [`Self::open`] finds.
    pub fn sync(&mut self) -> Result<()> {
        if !self.changed {
            return Ok(());
        }
        for at in 0..TABLES {
            if self.stale & 1 << at != 0 {
                let mut change = Change::default();
                let result = self.store_table(&mut change, at);
                let table = self.finish(&change, result)?;
                self.usage.release(self.root.tables[at]);
                self.root.tables[at] = table;
                self.stale &= !(1 << at);
            }
        }
        self.disk.flush()?;
        let root = Root {
            generation: self.root.generation + 1,
            ..self.root
        };
        let page = self.page(0);
        root.encode(page);
        let written = self
            .disk
            .write(root.slot(), &self.tables.pages[0])
            .and_then(|()| self.disk.flush());
        if written.is_err() {
            // The new root may be there all the same. The next attempt has
            // the same generation and therefore replaces it.
            self.usage.protect_both();
            return written;
        }
        self.root = root;
        self.usage.commit();
        self.changed = false;
        Ok(())
    }

    fn store_table(&mut self, change: &mut Change, at: usize) -> Result<Pointer> {
        self.page(0).fill(0);
        let mut empty = true;
        for index in 0..RECORDS {
            if let Some(entry) = &self.tables.files[at * RECORDS + index]
                && entry.record.directory != REMOVED
            {
                entry.record.encode(&mut self.tables.pages[0], index);
                empty = false;
            }
        }
        if empty {
            return Ok(Pointer::NULL);
        }
        self.store(change, 0)
    }
}
