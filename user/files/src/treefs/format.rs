//! What is on the disk.
//!
//! The disk is an array of blocks. The first two are the root slots, and
//! everything else hangs from the newer of them. All numbers are
//! little-endian.
//!
//! ```text
//! root slot      magic, generation, a pointer to each table block, digest
//! table block    32 records of 128 bytes
//! record         name, size, pointer to the contents, name length, height,
//!                kind, place of its directory
//! map block      512 pointers
//! pointer        block, digest of that block
//! ```
//!
//! Contents of height zero are one data block. Each further level is a map
//! block, whose pointers lead one level down. A pointer to block zero stands
//! for zeroes that take no space.
//!
//! Disks outlive the program that wrote them. So a store that writes another
//! format must still read this one, which the test with `saved-disk.txt` checks.

use kest::block::SECTOR;
use kest::files::{Kind, NAME_BYTES, Name};

pub const BLOCK: usize = 4096;
pub type Page = [u8; BLOCK];

/// Generation `n` is written to slot `n % SLOTS`, so a commit never touches
/// the root before it.
pub const SLOTS: u32 = 2;
/// Pointers in a map block.
pub const FANOUT: usize = BLOCK / Pointer::BYTES;
/// Levels of map blocks above the data blocks of one file.
pub const MAX_HEIGHT: usize = 3;
/// Table blocks that the root can name.
pub const TABLES: usize = 32;
pub const RECORDS: usize = BLOCK / RECORD_BYTES;

const RECORD_BYTES: usize = 128;
const MAGIC: [u8; 8] = *b"treefs\0\x01";
/// The root lies in one sector, which is never torn.
const ROOT_BYTES: usize = SECTOR;
const ROOT_TABLES: usize = 16;
const ROOT_DIGEST: usize = ROOT_BYTES - 8;
const _: () = assert!(ROOT_TABLES + TABLES * Pointer::BYTES <= ROOT_DIGEST);

/// Tell damaged bytes from intact ones. This detects accidents, not
/// forgeries. The length of `bytes` must be a multiple of eight.
pub fn digest(bytes: &[u8]) -> u64 {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    for word in bytes.as_chunks::<8>().0 {
        // Each step can be undone, so two inputs that differ in one word
        // never meet again.
        state = (state ^ u64::from_le_bytes(*word)).wrapping_mul(0xff51_afd7_ed55_8ccd);
        state ^= state >> 32;
    }
    state
}

fn word(bytes: &[u8], at: usize) -> u64 {
    let mut word = [0; 8];
    word.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(word)
}

fn put(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

/// Where a block is and what it must contain.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Pointer {
    pub block: u32,
    pub digest: u32,
}

impl Pointer {
    pub const BYTES: usize = 8;
    pub const NULL: Self = Self {
        block: 0,
        digest: 0,
    };

    pub fn new(block: u32, page: &Page) -> Self {
        Self {
            block,
            digest: digest(page) as u32,
        }
    }

    pub fn is_null(self) -> bool {
        self == Self::NULL
    }

    /// Whether the pointer may appear on a disk with this many blocks.
    pub fn is_valid(self, blocks: u32) -> bool {
        self.is_null() || (SLOTS..blocks).contains(&self.block)
    }

    fn decode(bytes: &[u8], at: usize) -> Self {
        let value = word(bytes, at);
        Self {
            block: value as u32,
            digest: (value >> 32) as u32,
        }
    }

    fn encode(self, bytes: &mut [u8], at: usize) {
        put(
            bytes,
            at,
            u64::from(self.block) | u64::from(self.digest) << 32,
        );
    }

    /// Read a pointer of a map block.
    pub fn get(map: &Page, index: usize) -> Self {
        Self::decode(map, index * Self::BYTES)
    }

    pub fn set(self, map: &mut Page, index: usize) {
        self.encode(map, index * Self::BYTES);
    }
}

/// Data blocks below a pointer of this height.
pub const fn span(height: usize) -> u64 {
    (FANOUT as u64).pow(height as u32)
}

/// Data blocks of a file.
pub const fn blocks(size: u64) -> u64 {
    size.div_ceil(BLOCK as u64)
}

/// The least height for a file of this size, which may exceed the maximum.
pub fn height(size: u64) -> usize {
    let mut height = 0;
    while height <= MAX_HEIGHT && span(height) < blocks(size) {
        height += 1;
    }
    height
}

/// One complete state of the store.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Root {
    pub generation: u64,
    pub tables: [Pointer; TABLES],
}

/// Something that carries this store's mark but that no store writes.
#[derive(Debug, Eq, PartialEq)]
pub struct Damaged;

impl Root {
    pub fn slot(&self) -> u32 {
        (self.generation % u64::from(SLOTS)) as u32
    }

    pub fn encode(&self, page: &mut Page) {
        page.fill(0);
        page[..8].copy_from_slice(&MAGIC);
        put(page, 8, self.generation);
        for (index, table) in self.tables.iter().enumerate() {
            table.encode(page, ROOT_TABLES + index * Pointer::BYTES);
        }
        let seal = digest(&page[..ROOT_DIGEST]);
        put(page, ROOT_DIGEST, seal);
    }

    /// Read a root slot. Without the mark it belongs to something else.
    pub fn decode(page: &Page, slot: u32, blocks: u32) -> Result<Option<Self>, Damaged> {
        if page[..8] != MAGIC {
            return Ok(None);
        }
        let root = Self {
            generation: word(page, 8),
            tables: core::array::from_fn(|index| {
                Pointer::decode(page, ROOT_TABLES + index * Pointer::BYTES)
            }),
        };
        let intact = word(page, ROOT_DIGEST) == digest(&page[..ROOT_DIGEST])
            && root.slot() == slot
            && root.generation < u64::MAX
            && root.tables.iter().all(|table| table.is_valid(blocks));
        if intact { Ok(Some(root)) } else { Err(Damaged) }
    }
}

/// Where a directory is in the table, counted from one. The root is not in
/// the table and has place zero.
pub type Place = u16;
pub const ROOT: Place = 0;

/// A file or directory as the table describes it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Record {
    pub name: Name,
    pub kind: Kind,
    pub directory: Place,
    pub size: u64,
    pub height: usize,
    /// Bytes past the size, up to the end of the last block, can be anything.
    pub contents: Pointer,
}

impl Record {
    pub fn encode(&self, table: &mut Page, index: usize) {
        let record = &mut table[index * RECORD_BYTES..][..RECORD_BYTES];
        let name = self.name.as_bytes();
        record[..name.len()].copy_from_slice(name);
        put(record, NAME_BYTES, self.size);
        self.contents.encode(record, NAME_BYTES + 8);
        record[NAME_BYTES + 16] = name.len() as u8;
        record[NAME_BYTES + 17] = self.height as u8;
        record[NAME_BYTES + 18] = match self.kind {
            Kind::File => 0,
            Kind::Directory => 1,
        };
        record[NAME_BYTES + 20..][..2].copy_from_slice(&self.directory.to_le_bytes());
    }

    /// Read a record, if there is one at `index`.
    pub fn decode(table: &Page, index: usize, disk: u32) -> Result<Option<Self>, Damaged> {
        let record = &table[index * RECORD_BYTES..][..RECORD_BYTES];
        let length = usize::from(record[NAME_BYTES + 16]);
        if length == 0 {
            return Ok(None);
        }
        let name = record[..NAME_BYTES].get(..length).and_then(Name::new);
        let kind = match record[NAME_BYTES + 18] {
            0 => Kind::File,
            1 => Kind::Directory,
            _ => return Err(Damaged),
        };
        let record = Self {
            name: name.ok_or(Damaged)?,
            kind,
            directory: Place::from_le_bytes([record[NAME_BYTES + 20], record[NAME_BYTES + 21]]),
            size: word(record, NAME_BYTES),
            height: usize::from(record[NAME_BYTES + 17]),
            contents: Pointer::decode(record, NAME_BYTES + 8),
        };
        let valid = record.height <= MAX_HEIGHT
            && blocks(record.size) <= span(record.height).min(u64::from(disk))
            && record.contents.is_valid(disk)
            && (record.kind == Kind::File || record.size == 0 && record.contents.is_null());
        valid.then_some(Some(record)).ok_or(Damaged)
    }
}
