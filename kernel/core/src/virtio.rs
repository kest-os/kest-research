//! One read from sector 1 of the test device, with a split queue and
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

pub fn setup(queues: u16, size: u16, notify: u16, capacity: u64) -> Result<(), Reject> {
    if queues != 1 || size != QUEUE_SIZE || notify != 0 {
        return Err(Reject::BlockSetup);
    }
    if capacity != 2 {
        return Err(Reject::BlockCapacity);
    }
    Ok(())
}

pub const AVAILABLE: usize = 128;
pub const USED: usize = 160;
const HEADER: usize = 256;
const DATA: usize = 512;
const STATUS: usize = 1024;
const SECTOR: u64 = 512;
const _: () = {
    assert!(16 * QUEUE_SIZE as usize <= AVAILABLE);
    assert!(AVAILABLE + 6 + 2 * QUEUE_SIZE as usize <= USED);
    assert!(USED + 6 + 8 * QUEUE_SIZE as usize <= HEADER);
    assert!(HEADER + 16 <= DATA && DATA + SECTOR as usize <= STATUS);
    assert!(STATUS < ENTRIES * 8);
};

/// Prepare the complete chain before the device can see a live queue.
pub fn initial(base: u64) -> impl Iterator<Item = u64> {
    const NEXT: u64 = 1 << 32;
    const WRITE: u64 = 2 << 32;
    (0..ENTRIES).map(move |word| match word * 8 {
        0 => base + HEADER as u64,
        8 => 16 | NEXT | (1 << 48),
        16 => base + DATA as u64,
        24 => SECTOR | WRITE | NEXT | (2 << 48),
        32 => base + STATUS as u64,
        40 => 1 | WRITE,
        // No interrupt requested, one available chain starting at zero.
        AVAILABLE => 1 | (1 << 16),
        // VIRTIO_BLK_T_IN and reserved bytes are zero.
        n if n == HEADER + 8 => 1,
        STATUS => 0xff,
        _ => 0,
    })
}

pub fn used_index(word: u64) -> u16 {
    (word >> 16) as u16
}

/// Read only after reset. The used element names descriptor 0 and
/// covers one sector plus the success byte.
pub fn completion(read: impl Fn(usize) -> u64) -> Result<[u64; 8], Reject> {
    let used = read(USED / 8);
    if used_index(used) != 1
        || used >> 32 != 0
        || read(USED / 8 + 1) as u32 != SECTOR as u32 + 1
        || read(STATUS / 8) as u8 != 0
    {
        return Err(Reject::BlockCompletion);
    }
    Ok(core::array::from_fn(|i| read(DATA / 8 + i)))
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
