//! The PCI service, through which a driver reaches its device.
//!
//! PCI connects most devices of a PC. A device has one or more functions, and
//! each works like a device of its own. A driver gets one function: its
//! registers, its interrupts and buffers that it can read and write.
//!
//! A function goes on writing to its buffers when its driver crashes. So the
//! buffers belong to this service, which first stops the function and only
//! then frees them. Otherwise the function could overwrite memory that
//! another program has got since.
//!
//! | Request | Words | Answer |
//! | --- | --- | --- |
//! | [`IDENTITY`] | | vendor and device, class, subsystem |
//! | [`CONFIGURATION`] | offset | the 32-bit word there |
//! | [`REGISTERS`] | index of the base address | bytes, and the memory |
//! | [`INTERRUPT`] | vector, bits, and a channel to signal | the interrupt |
//! | [`BUFFER`] | pages | its number, and the memory |
//! | [`ADDRESS`] | buffer number, page | where the function finds that page |
//! | [`START`] | | the function may transfer memory from now on |
//! | [`RESET`] | badge of a driver that has ended | |
//!
//! The first word of every answer is zero or an [`Error`]. Only a handle
//! without a badge can ask for [`RESET`], which stops the function, takes
//! back its buffers and makes it ready for another driver.

use crate::map::Mapping;
use crate::object::{Channel, Interrupt, Memory, Space};
use crate::{Error, PAGE, Result, rights};

pub const IDENTITY: u64 = 1;
pub const CONFIGURATION: u64 = 2;
pub const REGISTERS: u64 = 3;
pub const INTERRUPT: u64 = 4;
pub const BUFFER: u64 = 5;
pub const ADDRESS: u64 = 6;
pub const START: u64 = 7;
pub const RESET: u64 = 8;

/// The name under which drivers receive their function.
pub const NAME: &str = "pci";

/// The badge that stands for a function: its bus, device and function
/// number, plus one so that it is never zero.
pub const fn badge(bus: u8, device: u8, function: u8) -> u64 {
    (((bus as u64) << 8) | ((device as u64) << 3) | function as u64) + 1
}

/// Read an address such as `00:05.0`.
pub fn parse_address(text: &str) -> Option<u64> {
    let (bus, rest) = text.split_once(':')?;
    let (device, function) = rest.split_once('.')?;
    let bus = u8::from_str_radix(bus, 16).ok()?;
    let device = u8::from_str_radix(device, 16).ok()?;
    let function = function.parse().ok()?;
    (device < 32 && function < 8).then(|| badge(bus, device, function))
}

/// The one function a driver was given.
pub struct Function(Channel);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Identity {
    pub vendor: u16,
    pub device: u16,
    /// Class, subclass, programming interface and revision, from the top.
    pub class: u32,
    pub subsystem: u32,
}

/// Memory that the function can reach, page by page.
pub struct Buffer<'a> {
    pub mapping: Mapping<'a>,
    pub memory: Memory,
    number: u64,
}

/// The offset of a capability in configuration space.
pub type Offset = u8;

impl Function {
    pub fn new(channel: Channel) -> Self {
        Self(channel)
    }

    fn ask(&self, words: [u64; 4]) -> Result<[u64; 3]> {
        let [status, a, b, c] = self.0.call(words)?;
        check(status)?;
        Ok([a, b, c])
    }

    pub fn identity(&self) -> Result<Identity> {
        let [name, class, subsystem] = self.ask([IDENTITY, 0, 0, 0])?;
        Ok(Identity {
            vendor: name as u16,
            device: (name >> 16) as u16,
            class: class as u32,
            subsystem: subsystem as u32,
        })
    }

    /// Read a 32-bit word of configuration space. `offset` is rounded down.
    pub fn configuration(&self, offset: u8) -> Result<u32> {
        let [word, ..] = self.ask([CONFIGURATION, offset.into(), 0, 0])?;
        Ok(word as u32)
    }

    /// Every capability with the given identifier.
    pub fn capabilities(&self, wanted: u8) -> impl Iterator<Item = Offset> + '_ {
        let mut next = self.configuration(0x34).unwrap_or(0) as u8 & !3;
        // A faulty device could link its list of capabilities into a loop, so
        // stop after 48. More do not fit into its configuration space.
        let all = (0..48).map_while(move |_| {
            let at = next;
            if at < 0x40 {
                return None;
            }
            let header = self.configuration(at).ok()?;
            next = (header >> 8) as u8 & !3;
            Some((at, header as u8))
        });
        all.filter(move |(_, kind)| *kind == wanted)
            .map(|(at, _)| at)
    }

    /// The registers behind a base address, not mapped yet.
    pub fn registers(&self, index: u8) -> Result<Memory> {
        let words = [REGISTERS, index.into(), 0, 0];
        let ([status, ..], memory) = self.0.call_with(0, words)?;
        check(status)?;
        let memory = memory.ok_or(Error::Invalid)?;
        Ok(Memory::from_raw(memory.into_raw()))
    }

    /// Signal `bits` on `channel` whenever the function raises `vector`. Ask
    /// for every interrupt before [`Function::start`], because the service
    /// briefly turns the function off to find its table.
    pub fn interrupt(&self, vector: u16, channel: &Channel, bits: u64) -> Result<Interrupt> {
        let signal = channel.duplicate(rights::SIGNAL)?.into_raw();
        let words = [INTERRUPT, vector.into(), bits, 0];
        let ([status, ..], interrupt) = self.0.call_with(signal, words)?;
        check(status)?;
        let interrupt = interrupt.ok_or(Error::Invalid)?;
        Ok(Interrupt::from_raw(interrupt.into_raw()))
    }

    /// Zeroed memory that the function may read and write.
    pub fn buffer<'a>(&self, space: &'a Space, pages: u64) -> Result<Buffer<'a>> {
        let ([status, number, ..], memory) = self.0.call_with(0, [BUFFER, pages, 0, 0])?;
        check(status)?;
        let memory = Memory::from_raw(memory.ok_or(Error::Invalid)?.into_raw());
        Ok(Buffer {
            mapping: Mapping::new(space, &memory, true)?,
            memory,
            number,
        })
    }

    /// The address that the function has to use for a byte of a buffer. The
    /// pages of a buffer can be anywhere in memory, so ask for each page.
    pub fn address(&self, buffer: &Buffer<'_>, offset: usize) -> Result<u64> {
        let (page, rest) = (offset as u64 / PAGE, offset as u64 % PAGE);
        let [address, ..] = self.ask([ADDRESS, buffer.number, page, 0])?;
        Ok(address + rest)
    }

    /// Allow the function to read and write its buffers. Set up its registers
    /// first, because it may begin at once.
    pub fn start(&self) -> Result<()> {
        self.ask([START, 0, 0, 0]).map(|_| ())
    }
}

/// Ask the service to stop a function whose driver has ended.
pub fn reset(service: &Channel, badge: u64) -> Result<()> {
    check(service.call([RESET, badge, 0, 0])?[0])
}

fn check(status: u64) -> Result<()> {
    match status {
        0 => Ok(()),
        error => Err(Error::from_raw(error).unwrap_or(Error::Invalid)),
    }
}

#[cfg(test)]
#[test]
fn addresses_are_read_as_lspci_prints_them() {
    assert_eq!(parse_address("00:00.0"), Some(1));
    assert_eq!(parse_address("00:05.0"), Some(41));
    assert_eq!(parse_address("0a:1f.7"), Some(0xa00 + 0xff + 1));
    for bad in ["", "00:20.0", "00:05.8", "00:05", "5.0", "100:00.0"] {
        assert_eq!(parse_address(bad), None, "{bad}");
    }
}
