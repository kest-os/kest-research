//! VirtIO over PCI, for drivers of any VirtIO device.
//!
//! This follows the modern interface of version 1.x of the specification:
//! <https://docs.oasis-open.org/virtio/virtio/v1.3/virtio-v1.3.html>.
//! [`Device::open`] agrees on features, [`Device::queue`] sets up split
//! queues and [`Device::run`] lets the device begin.

use crate::map::{Mapping, Plain};
use crate::object::{Channel, Interrupt, Space};
use crate::pci::{Buffer, Function};
use crate::{Error, PAGE, Result};
use core::sync::atomic::{Ordering, fence};

const VENDOR: u16 = 0x1af4;
/// Modern devices are numbered from here by their type.
const FIRST_DEVICE: u16 = 0x1040;

// Types of devices.
pub const NETWORK: u16 = 1;
pub const BLOCK: u16 = 2;
pub const ENTROPY: u16 = 4;

/// The device follows version 1 of the specification. Every driver needs it.
const VERSION_1: u64 = 1 << 32;

// Device status bits.
const ACKNOWLEDGE: u8 = 1;
const DRIVER: u8 = 2;
const DRIVER_OK: u8 = 4;
const FEATURES_OK: u8 = 8;
const FAILED: u8 = 128;

/// The capability that says where a structure lies.
const VENDOR_CAPABILITY: u8 = 0x09;
const COMMON: u8 = 1;
const NOTIFY: u8 = 2;
const SPECIFIC: u8 = 4;

// Offsets in the common configuration.
const DEVICE_FEATURE_SELECT: usize = 0x00;
const DEVICE_FEATURE: usize = 0x04;
const DRIVER_FEATURE_SELECT: usize = 0x08;
const DRIVER_FEATURE: usize = 0x0c;
const STATUS: usize = 0x14;
const QUEUE_SELECT: usize = 0x16;
const QUEUE_SIZE: usize = 0x18;
const QUEUE_VECTOR: usize = 0x1a;
const QUEUE_ENABLE: usize = 0x1c;
const QUEUE_NOTIFY: usize = 0x1e;
const QUEUE_DESCRIPTORS: usize = 0x20;
const QUEUE_AVAILABLE: usize = 0x28;
const QUEUE_USED: usize = 0x30;
const NO_VECTOR: u16 = 0xffff;

/// The most entries a queue uses. Each of its three parts then fits a page.
const MOST_ENTRIES: u16 = 128;

/// Where one structure lies in the registers.
#[derive(Clone, Copy)]
struct Place {
    base: usize,
    offset: usize,
    bytes: usize,
}

pub struct Device<'a> {
    function: &'a Function,
    space: &'a Space,
    registers: [Option<Mapping<'a>>; 6],
    common: Place,
    notify: Place,
    multiplier: usize,
    specific: Option<Place>,
    /// The features that both sides support.
    pub features: u64,
}

impl<'a> Device<'a> {
    /// Reset a device of type `kind` and agree on features. `wanted` lists
    /// those this driver can use. The result says which of them the device
    /// has.
    pub fn open(function: &'a Function, space: &'a Space, kind: u16, wanted: u64) -> Result<Self> {
        let identity = function.identity()?;
        if (identity.vendor, identity.device) != (VENDOR, FIRST_DEVICE + kind) {
            return Err(Error::Invalid);
        }
        let mut registers = [const { None }; 6];
        let mut places = [None; 5];
        let mut multiplier = 0;
        for at in function.capabilities(VENDOR_CAPABILITY) {
            let kind = (function.configuration(at)? >> 24) as u8;
            let base = function.configuration(at + 4)? as u8 as usize;
            let place = Place {
                base,
                offset: function.configuration(at + 8)? as usize,
                bytes: function.configuration(at + 12)? as usize,
            };
            // The first of each kind is the one the device prefers.
            let slot = places.get_mut(usize::from(kind));
            let Some(slot) = slot.filter(|slot| slot.is_none() && base < 6) else {
                continue;
            };
            if !matches!(kind, COMMON | NOTIFY | SPECIFIC) {
                continue;
            }
            if registers[base].is_none() {
                let memory = function.registers(base as u8)?;
                registers[base] = Some(Mapping::new(space, &memory, true)?);
            }
            let room = registers[base].as_ref().map_or(0, Mapping::len);
            if place
                .offset
                .checked_add(place.bytes)
                .is_none_or(|end| end > room)
            {
                return Err(Error::Invalid);
            }
            *slot = Some(place);
            if kind == NOTIFY {
                multiplier = function.configuration(at + 16)? as usize;
            }
        }
        let mut device = Self {
            function,
            space,
            registers,
            common: places[usize::from(COMMON)].ok_or(Error::Invalid)?,
            notify: places[usize::from(NOTIFY)].ok_or(Error::Invalid)?,
            multiplier,
            specific: places[usize::from(SPECIFIC)],
            features: 0,
        };
        device.set_status(0);
        while device.status() != 0 {
            core::hint::spin_loop();
        }
        device.set_status(ACKNOWLEDGE | DRIVER);
        let offered = (0..2).fold(0, |features, half| {
            device.write(device.common, DEVICE_FEATURE_SELECT, half as u32);
            let word: u32 = device.read(device.common, DEVICE_FEATURE);
            features | u64::from(word) << (32 * half)
        });
        device.features = offered & (wanted | VERSION_1);
        for half in 0..2 {
            device.write(device.common, DRIVER_FEATURE_SELECT, half as u32);
            let word = (device.features >> (32 * half)) as u32;
            device.write(device.common, DRIVER_FEATURE, word);
        }
        device.set_status(ACKNOWLEDGE | DRIVER | FEATURES_OK);
        if device.features & VERSION_1 == 0 || device.status() & FEATURES_OK == 0 {
            device.set_status(FAILED);
            return Err(Error::Invalid);
        }
        Ok(device)
    }

    fn read<T: Plain>(&self, place: Place, offset: usize) -> T {
        assert!(offset + size_of::<T>() <= place.bytes);
        self.registers[place.base]
            .as_ref()
            .expect("every known place is mapped")
            .read(place.offset + offset)
    }

    fn write<T: Plain>(&self, place: Place, offset: usize, value: T) {
        assert!(offset + size_of::<T>() <= place.bytes);
        self.registers[place.base]
            .as_ref()
            .expect("every known place is mapped")
            .write(place.offset + offset, value);
    }

    fn status(&self) -> u8 {
        self.read(self.common, STATUS)
    }

    fn set_status(&self, status: u8) {
        self.write(self.common, STATUS, status);
    }

    /// Read a field of the device's own configuration.
    pub fn specific<T: Plain>(&self, offset: usize) -> Result<T> {
        let place = self.specific.ok_or(Error::Invalid)?;
        if offset + size_of::<T>() > place.bytes {
            return Err(Error::Invalid);
        }
        Ok(self.read(place, offset))
    }

    /// Set up queue `index`. The device signals `bits` on `channel` when it
    /// has used something. Each queue needs a `vector` of its own.
    pub fn queue(
        &self,
        index: u16,
        vector: u16,
        channel: &Channel,
        bits: u64,
    ) -> Result<Queue<'a>> {
        self.write(self.common, QUEUE_SELECT, index);
        // The device says how many it can handle, always a power of two.
        let entries = MOST_ENTRIES.min(self.read(self.common, QUEUE_SIZE));
        if !entries.is_power_of_two() {
            return Err(Error::Invalid);
        }
        self.write(self.common, QUEUE_SIZE, entries);
        let interrupt = self.function.interrupt(vector, channel, bits)?;
        self.write(self.common, QUEUE_VECTOR, vector);
        if self.read::<u16>(self.common, QUEUE_VECTOR) == NO_VECTOR {
            return Err(Error::Limit);
        }
        let memory = self.function.buffer(self.space, 3)?;
        for (register, part) in [
            (QUEUE_DESCRIPTORS, DESCRIPTORS),
            (QUEUE_AVAILABLE, AVAILABLE),
            (QUEUE_USED, USED),
        ] {
            let address = self.function.address(&memory, part)?;
            self.write(self.common, register, address as u32);
            self.write(self.common, register + 4, (address >> 32) as u32);
        }
        let place: u16 = self.read(self.common, QUEUE_NOTIFY);
        self.write(self.common, QUEUE_ENABLE, 1_u16);
        let queue = Queue {
            memory,
            index,
            notify: usize::from(place) * self.multiplier,
            entries,
            free: entries,
            next_free: 0,
            submitted: 0,
            seen: 0,
            _interrupt: interrupt,
        };
        // Chain all descriptors into one list of free ones.
        for entry in 0..entries {
            let next = usize::from(entry) * 16 + 14;
            queue.memory.mapping.write(DESCRIPTORS + next, entry + 1);
        }
        Ok(queue)
    }

    /// Let the device begin. All queues must exist.
    pub fn run(&self) -> Result<()> {
        self.function.start()?;
        self.set_status(ACKNOWLEDGE | DRIVER | FEATURES_OK | DRIVER_OK);
        Ok(())
    }

    /// Tell the device about everything that was added to `queue`.
    pub fn notify(&self, queue: &Queue<'_>) {
        // The device must see the entries before it is told to look.
        fence(Ordering::SeqCst);
        self.write(self.notify, queue.notify, queue.index);
    }
}

// The three parts of a queue, one page each.
const DESCRIPTORS: usize = 0;
const AVAILABLE: usize = PAGE as usize;
const USED: usize = 2 * PAGE as usize;

const HAS_NEXT: u16 = 1;
const DEVICE_WRITES: u16 = 2;

/// A piece of memory for the device, by the address it uses.
#[derive(Clone, Copy, Debug)]
pub struct Piece {
    pub address: u64,
    pub bytes: u32,
    /// The device fills it instead of reading it.
    pub writable: bool,
}

/// One split queue.
pub struct Queue<'a> {
    memory: Buffer<'a>,
    index: u16,
    notify: usize,
    entries: u16,
    /// How many descriptors are free, and the first of them.
    free: u16,
    next_free: u16,
    /// How many chains were added and how many came back, modulo 65536.
    submitted: u16,
    seen: u16,
    _interrupt: Interrupt,
}

impl Queue<'_> {
    /// How many pieces can wait at the same time.
    pub fn entries(&self) -> u16 {
        self.entries
    }

    /// Add a chain. Pieces that the device reads come first. Returns a
    /// number that [`Queue::finished`] will report, or `None` if there is no
    /// room.
    pub fn submit(&mut self, pieces: &[Piece]) -> Option<u16> {
        let count = u16::try_from(pieces.len()).ok()?;
        if count == 0 || count > self.free {
            return None;
        }
        let memory = &self.memory.mapping;
        let head = self.next_free;
        let mut at = head;
        for (index, piece) in pieces.iter().enumerate() {
            let entry = DESCRIPTORS + usize::from(at) * 16;
            let next: u16 = memory.read(entry + 14);
            let more = index + 1 < pieces.len();
            let flags =
                if more { HAS_NEXT } else { 0 } | if piece.writable { DEVICE_WRITES } else { 0 };
            memory.write(entry, piece.address);
            memory.write(entry + 8, piece.bytes);
            memory.write(entry + 12, flags);
            at = next;
        }
        self.next_free = at;
        self.free -= count;
        let slot = usize::from(self.submitted % self.entries);
        memory.write(AVAILABLE + 4 + 2 * slot, head);
        self.submitted = self.submitted.wrapping_add(1);
        // The entry must be complete before the index covers it.
        fence(Ordering::SeqCst);
        memory.write(AVAILABLE + 2, self.submitted);
        Some(head)
    }

    /// Take back a chain that the device has used. Returns its number and
    /// how many bytes the device wrote.
    pub fn finished(&mut self) -> Option<(u16, u32)> {
        let memory = &self.memory.mapping;
        let used: u16 = memory.read(USED + 2);
        if used == self.seen {
            return None;
        }
        // Read the entry only after the index that covers it.
        fence(Ordering::SeqCst);
        let entry = USED + 4 + 8 * usize::from(self.seen % self.entries);
        let head: u32 = memory.read(entry);
        let bytes: u32 = memory.read(entry + 4);
        self.seen = self.seen.wrapping_add(1);
        let head = u16::try_from(head)
            .ok()
            .filter(|&head| head < self.entries)
            .expect("the device returned a chain that does not exist");
        // Put the whole chain back in front of the free ones.
        let mut last = head;
        let mut count = 1;
        while memory.read::<u16>(DESCRIPTORS + usize::from(last) * 16 + 12) & HAS_NEXT != 0 {
            last = memory.read(DESCRIPTORS + usize::from(last) * 16 + 14);
            count += 1;
        }
        memory.write(DESCRIPTORS + usize::from(last) * 16 + 14, self.next_free);
        self.next_free = head;
        self.free += count;
        Some((head, bytes))
    }
}
