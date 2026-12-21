//! One read at a time on the dedicated function, with a split queue and
//! all device-visible storage in one frame. No user address is accepted.

use crate::frames::Frame;
use crate::paging::ENTRIES;
use crate::reject::Reject;

pub const PCI_CFG: u8 = 0x84;
pub const CONFIG_WORDS: usize = PCI_CFG as usize / 4 + 1;
pub const BAR: u32 = 4;
const REGION: u32 = 4096;
pub const ISR: u32 = REGION;
pub const DEVICE: u32 = 2 * REGION;
pub const NOTIFY: u32 = 3 * REGION;

/// Require the complete QEMU layout, including the capability chain
/// and the absence of MSI-X. No offsets are taken from the device.
pub fn identify(config: &[u32; CONFIG_WORDS]) -> Result<(), Reject> {
    if config[0] == u32::MAX {
        return Err(Reject::BlockMissing);
    }
    // Vendor capability headers encode type, size, next and vendor ID.
    if config[0] != 0x1042_1af4
        || config[1] & (1 << 20) == 0
        || config[2] != 0x0100_0001
        || config[3] & 0xff_0000 != 0
        || config[13] as u8 != PCI_CFG
        || config[16..20] != [0x0110_0009, BAR, 0, REGION]
        || config[20..24] != [0x0310_4009, BAR, ISR, REGION]
        || config[24..28] != [0x0410_5009, BAR, DEVICE, REGION]
        || config[28..33] != [0x0214_6009, BAR, NOTIFY, REGION, 4]
        || config[33] != 0x0514_7009
    {
        return Err(Reject::BlockLayout);
    }
    Ok(())
}

pub const READ_ONLY: u32 = 1 << 5;
pub const VERSION_1: u32 = 1;
pub const QUEUE_SIZE: u16 = 8;

pub fn features(low: u32, high: u32) -> Result<(), Reject> {
    if low & READ_ONLY == 0 || high & VERSION_1 == 0 {
        return Err(Reject::BlockSetup);
    }
    Ok(())
}

/// The object starts at sector zero. An empty object still needs a
/// nonempty raw disk, but grants no access to the padding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Disk(usize);

impl Disk {
    pub fn new(bytes: usize) -> Result<Self, Reject> {
        if bytes > crate::program::Project::LIMIT {
            return Err(Reject::InputLength);
        }
        Ok(Self(bytes))
    }

    pub fn sectors(self) -> u64 {
        self.0.div_ceil(SECTOR).max(1) as u64
    }

    pub fn setup(self, queues: u16, size: u16, notify: u16, capacity: u64) -> Result<(), Reject> {
        if queues != 1 || size != QUEUE_SIZE || notify != 0 {
            return Err(Reject::BlockSetup);
        }
        if capacity != self.sectors() {
            return Err(Reject::BlockCapacity);
        }
        Ok(())
    }

    /// Only a complete in-range request can reach the queue. Derive the
    /// sector and DMA length here, independently of the provider.
    pub fn read(self, offset: u64, count: u8) -> Result<Read, Reject> {
        if offset >= self.0 as u64 || usize::from(count) != (self.0 - offset as usize).min(64) {
            return Err(Reject::InputLength);
        }
        let skip = offset as usize % SECTOR;
        let count = usize::from(count);
        Ok(Read {
            sector: offset / SECTOR as u64,
            skip,
            count,
            length: (skip + count).next_multiple_of(SECTOR),
        })
    }
}

#[derive(Clone, Copy)]
pub struct Read {
    sector: u64,
    skip: usize,
    count: usize,
    length: usize,
}

pub const AVAILABLE: usize = 128;
pub const USED: usize = 160;
const HEADER: usize = 256;
const DATA: usize = 512;
const SECTOR: usize = 512;
const _: () = {
    assert!(16 * QUEUE_SIZE as usize <= AVAILABLE);
    assert!(AVAILABLE + 6 + 2 * QUEUE_SIZE as usize <= USED);
    assert!(USED + 6 + 8 * QUEUE_SIZE as usize <= HEADER);
    assert!(HEADER + 16 <= DATA && DATA + 2 * SECTOR < ENTRIES * 8);
};

impl Read {
    /// Prepare the complete chain before the device can see a live queue.
    pub fn initial(self, base: u64) -> impl Iterator<Item = u64> {
        const NEXT: u64 = 1 << 32;
        const WRITE: u64 = 2 << 32;
        (0..ENTRIES).map(move |word| match word * 8 {
            0 => base + HEADER as u64,
            8 => 16 | NEXT | (1 << 48),
            16 => base + DATA as u64,
            24 => self.length as u64 | WRITE | NEXT | (2 << 48),
            32 => base + (DATA + self.length) as u64,
            40 => 1 | WRITE,
            // No interrupt requested, one available chain starting at zero.
            AVAILABLE => 1 | (1 << 16),
            // VIRTIO_BLK_T_IN and reserved bytes are zero.
            n if n == HEADER + 8 => self.sector,
            n if n == DATA + self.length => 0xff,
            _ => 0,
        })
    }

    /// Inspect only after reset. Check the entire completion before
    /// extracting the selected bytes. Never forward sector padding.
    pub fn completion(self, read: impl Fn(usize) -> u64) -> Result<[u8; 64], Reject> {
        let used = read(USED / 8);
        if used_index(used) != 1
            || used >> 32 != 0
            || read(USED / 8 + 1) as u32 != self.length as u32 + 1
            || read((DATA + self.length) / 8) as u8 != 0
        {
            return Err(Reject::BlockCompletion);
        }
        let mut bytes = [0; 64];
        for (i, byte) in bytes[..self.count].iter_mut().enumerate() {
            let pos = DATA + self.skip + i;
            *byte = read(pos / 8).to_le_bytes()[pos % 8];
        }
        Ok(bytes)
    }
}

pub fn used_index(word: u64) -> u16 {
    (word >> 16) as u16
}

pub const MASTER: u16 = 1 << 2;
pub const MASK_INTX: u16 = 1 << 10;

pub struct Reset {
    pub status: u8,
    pub enabled: u16,
    pub command: u16,
    pub interrupt: u8,
}

impl Reset {
    pub fn verified(&self) -> bool {
        self.status == 0
            && self.enabled == 0
            && self.command & (MASTER | MASK_INTX) == MASK_INTX
            && self.interrupt == 0
    }
}

/// Losing this token keeps the frame charged, including on timeout.
#[must_use]
pub struct Submitted(Frame);

impl Submitted {
    pub fn new(frame: Frame) -> Self {
        Self(frame)
    }

    pub fn frame(&self) -> &Frame {
        &self.0
    }

    pub fn retire(self, reset: Reset) -> Result<Frame, Reject> {
        reset
            .verified()
            .then_some(self.0)
            .ok_or(Reject::BlockActive)
    }
}

#[cfg(test)]
mod tests;
