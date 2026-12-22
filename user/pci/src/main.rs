//! Finds PCI functions and lends each to one driver.
//!
//! This is the only program besides the first that holds the machine. It is
//! as trusted as the kernel: a function that may transfer memory can reach
//! all of it. The service therefore enables transfers only for a driver that
//! asked, and keeps every buffer until the function has been stopped.
#![no_std]
#![no_main]

use kest::map::Mapping;
use kest::object::{Budget, Channel, Machine, Memory, Message, Ports, Space};
use kest::pci::{ADDRESS, BUFFER, CONFIGURATION, IDENTITY, INTERRUPT, REGISTERS, RESET, START};
use kest::startup::Own;
use kest::{Error, FOREVER, PAGE, Result, rights, startup};

kest::main!(main);

// The two ports that reach the first 256 bytes of every function.
const PORTS: u16 = 0xcf8;
const ENABLE: u32 = 1 << 31;

// Offsets in configuration space.
const COMMAND: u8 = 0x04;
const CLASS: u8 = 0x08;
const HEADER: u8 = 0x0c;
const FIRST_BASE: u8 = 0x10;
const SUBSYSTEM: u8 = 0x2c;
const CAPABILITIES: u8 = 0x34;

// Bits of the command register. Writing zeroes to the status half above
// them changes nothing.
const MEMORY: u32 = 1 << 1;
const MASTER: u32 = 1 << 2;
const NO_LINE_INTERRUPT: u32 = 1 << 10;

const MSIX: u8 = 0x11;
const MSIX_ENABLE: u32 = 1 << 31;
const MSIX_MASK_ALL: u32 = 1 << 30;
const EXPRESS: u8 = 0x10;

/// Functions that can be lent at the same time, and buffers for each.
const LOANS: usize = 16;
const BUFFERS: usize = 16;
/// Pages that all buffers of one function may use together.
const BUFFER_PAGES: u64 = 1024;
const VECTORS: usize = 16;

struct Service {
    space: Own<Space>,
    budget: Own<Budget>,
    machine: Machine,
    ports: Ports,
    loans: [Option<Loan>; LOANS],
}

/// What one driver has received so far.
struct Loan {
    function: u64,
    buffers: [Option<Memory>; BUFFERS],
    pages: u64,
}

fn main() -> u64 {
    let listen = Channel::from_raw(startup::require(startup::LISTEN));
    let machine = Machine::from_raw(startup::require("machine"));
    let Ok(ports) = machine.ports(PORTS, 8) else {
        return 1;
    };
    let mut service = Service {
        space: startup::space(),
        budget: startup::budget(),
        machine,
        ports,
        loans: [const { None }; LOANS],
    };
    loop {
        match listen.receive(FOREVER) {
            Ok(Message::Call {
                badge,
                words,
                handle,
                token,
            }) => {
                let signal = handle.map(|handle| Channel::from_raw(handle.into_raw()));
                let _ = match service.serve(badge, words, signal) {
                    Ok(Answer(handle, words)) => {
                        token.reply_with(handle, [0, words[0], words[1], words[2]])
                    }
                    Err(error) => token.reply([error as u64, 0, 0, 0]),
                };
            }
            Ok(_) => {}
            Err(_) => return 1,
        }
    }
}

/// A handle or zero, and three words.
struct Answer(u64, [u64; 3]);

impl From<[u64; 3]> for Answer {
    fn from(words: [u64; 3]) -> Self {
        Self(0, words)
    }
}

impl Service {
    fn serve(&mut self, badge: u64, words: [u64; 4], signal: Option<Channel>) -> Result<Answer> {
        let [request, a, b, _] = words;
        // The launcher talks about functions, a driver only about its own.
        if badge == 0 {
            if request != RESET {
                return Err(Error::Denied);
            }
            self.reset(a.checked_sub(1).ok_or(Error::Invalid)?)?;
            return Ok([0; 3].into());
        }
        let function = badge - 1;
        if self.read(function, 0) as u16 == 0xffff {
            return Err(Error::Gone);
        }
        match request {
            IDENTITY => Ok([
                self.read(function, 0).into(),
                self.read(function, CLASS).into(),
                self.read(function, SUBSYSTEM).into(),
            ]
            .into()),
            CONFIGURATION => {
                let offset = u8::try_from(a).map_err(|_| Error::Invalid)?;
                Ok([self.read(function, offset).into(), 0, 0].into())
            }
            REGISTERS => {
                let (address, bytes) = self.base(function, a)?;
                self.change(function, COMMAND, |command| {
                    (command & 0xffff) | MEMORY | NO_LINE_INTERRUPT
                });
                let memory = self.registers(address, bytes)?;
                Ok(Answer(memory.into_raw(), [bytes, 0, 0]))
            }
            INTERRUPT => self.interrupt(function, a, b, &signal.ok_or(Error::Invalid)?),
            BUFFER => self.buffer(function, a),
            ADDRESS => {
                let machine = &self.machine;
                let loan = self
                    .loans
                    .iter()
                    .flatten()
                    .find(|loan| loan.function == function);
                let buffers = &loan.ok_or(Error::Invalid)?.buffers;
                let number = usize::try_from(a).map_err(|_| Error::Invalid)?;
                let memory = buffers.get(number).and_then(Option::as_ref);
                let address = machine.address(memory.ok_or(Error::Invalid)?, b)?;
                Ok([address, 0, 0].into())
            }
            START => {
                self.loan(function)?;
                self.change(function, COMMAND, |command| {
                    (command & 0xffff) | MEMORY | MASTER | NO_LINE_INTERRUPT
                });
                Ok([0; 3].into())
            }
            _ => Err(Error::UnknownCall),
        }
    }

    fn select(&self, function: u64, offset: u8) {
        let address = ENABLE | (function as u32) << 8 | u32::from(offset & !3);
        let _ = self.ports.write_wide(0, address);
    }

    fn read(&self, function: u64, offset: u8) -> u32 {
        self.select(function, offset);
        self.ports.read_wide(4).unwrap_or(u32::MAX)
    }

    fn write(&self, function: u64, offset: u8, value: u32) {
        self.select(function, offset);
        let _ = self.ports.write_wide(4, value);
    }

    fn change(&self, function: u64, offset: u8, change: impl FnOnce(u32) -> u32) {
        self.write(function, offset, change(self.read(function, offset)));
    }

    fn capability(&self, function: u64, wanted: u8) -> Option<u8> {
        let mut at = self.read(function, CAPABILITIES) as u8 & !3;
        for _ in 0..48 {
            if at < 0x40 {
                return None;
            }
            let header = self.read(function, at);
            if header as u8 == wanted {
                return Some(at);
            }
            at = (header >> 8) as u8 & !3;
        }
        None
    }

    /// The physical range behind a memory base address.
    fn base(&self, function: u64, index: u64) -> Result<(u64, u64)> {
        const IO: u32 = 1;
        const WIDE: u32 = 0b100;
        const TYPE: u32 = 0b110;
        if index >= 6 || (self.read(function, HEADER) >> 16) & 0x7f != 0 {
            return Err(Error::Invalid);
        }
        let offset = FIRST_BASE + 4 * index as u8;
        let low = self.read(function, offset);
        let wide = low & TYPE == WIDE;
        if low & IO != 0 || wide && index == 5 {
            return Err(Error::Invalid);
        }
        // The size shows in the bits that cannot be set. The function must
        // not decode addresses meanwhile.
        let command = self.read(function, COMMAND) & 0xffff;
        self.write(function, COMMAND, command & !(MEMORY | MASTER));
        let probe = |offset: u8| {
            let before = self.read(function, offset);
            self.write(function, offset, u32::MAX);
            let mask = self.read(function, offset);
            self.write(function, offset, before);
            (before, mask)
        };
        let (_, mask) = probe(offset);
        let (mut address, mut size) = (u64::from(low & !0xf), u64::from(mask & !0xf));
        if wide {
            let (high, mask) = probe(offset + 4);
            address |= u64::from(high) << 32;
            size |= u64::from(mask) << 32;
        } else {
            size |= !0 << 32;
        }
        self.write(function, COMMAND, command);
        let bytes = size.wrapping_neg();
        if mask & !0xf == 0 || address == 0 {
            return Err(Error::Gone);
        }
        Ok((address, bytes))
    }

    /// Whole pages of device registers. Registers that share a page with
    /// another function cannot be lent to anyone.
    fn registers(&self, address: u64, bytes: u64) -> Result<Memory> {
        if !address.is_multiple_of(PAGE) {
            return Err(Error::Denied);
        }
        self.machine.device_memory(address, bytes.div_ceil(PAGE))
    }

    fn loan(&mut self, function: u64) -> Result<&mut Loan> {
        let known = self
            .loans
            .iter()
            .position(|loan| loan.as_ref().is_some_and(|l| l.function == function));
        let slot = known
            .or_else(|| self.loans.iter().position(Option::is_none))
            .ok_or(Error::Limit)?;
        Ok(self.loans[slot].get_or_insert(Loan {
            function,
            buffers: [const { None }; BUFFERS],
            pages: 0,
        }))
    }

    /// Route one vector of the function to a channel. The table lies in the
    /// function's own registers. The driver could overwrite it there, which
    /// lets it raise interrupts that belong to others but reach no memory.
    fn interrupt(
        &mut self,
        function: u64,
        vector: u64,
        bits: u64,
        channel: &Channel,
    ) -> Result<Answer> {
        let at = self.capability(function, MSIX).ok_or(Error::Gone)?;
        let control = self.read(function, at);
        let entries = u64::from((control >> 16) & 0x7ff) + 1;
        if vector >= entries.min(VECTORS as u64) {
            return Err(Error::Invalid);
        }
        let place = self.read(function, at + 4);
        let (address, _) = self.base(function, u64::from(place & 7))?;
        let table = address + u64::from(place & !7);
        self.loan(function)?;
        self.change(function, COMMAND, |command| {
            (command & 0xffff) | MEMORY | NO_LINE_INTERRUPT
        });
        let (interrupt, target, value) = self.machine.message(channel, bits)?;

        let entry = (table % PAGE) as usize + vector as usize * 16;
        let page = self.machine.device_memory(table & !(PAGE - 1), 1)?;
        let registers = Mapping::new(&self.space, &page, true)?;
        registers.write(entry, target as u32);
        registers.write(entry + 4, (target >> 32) as u32);
        registers.write(entry + 8, value);
        registers.write(entry + 12, 0_u32); // not masked
        self.write(function, at, (control | MSIX_ENABLE) & !MSIX_MASK_ALL);
        Ok(Answer(interrupt.into_raw(), [0; 3]))
    }

    fn buffer(&mut self, function: u64, pages: u64) -> Result<Answer> {
        let loan = self.loan(function)?;
        let number = loan
            .buffers
            .iter()
            .position(Option::is_none)
            .ok_or(Error::Limit)?;
        if pages > BUFFER_PAGES - loan.pages {
            return Err(Error::Limit);
        }
        let memory = self.budget.memory(pages)?;
        let lent = memory.duplicate(rights::READ | rights::WRITE)?;
        let loan = self.loan(function)?;
        loan.pages += pages;
        loan.buffers[number] = Some(memory);
        Ok(Answer(lent.into_raw(), [number as u64, 0, 0]))
    }

    /// Stop a function. Its buffers are given back only if that worked.
    fn reset(&mut self, function: u64) -> Result<()> {
        const RESET_ABLE: u32 = 1 << 28;
        const START_RESET: u32 = 1 << 15;
        /// Long enough for transfers that have already started.
        const SETTLE: u64 = 100_000_000;
        self.change(function, COMMAND, |command| {
            (command & 0xffff & !(MASTER | MEMORY)) | NO_LINE_INTERRUPT
        });
        if self.read(function, COMMAND) & MASTER != 0 {
            return Err(Error::Denied);
        }
        if let Some(at) = self.capability(function, MSIX) {
            self.change(function, at, |control| control & !MSIX_ENABLE);
        }
        if let Some(at) = self.capability(function, EXPRESS)
            && self.read(function, at + 4) & RESET_ABLE != 0
        {
            // A function reset forgets its base addresses.
            let bases: [u32; 6] =
                core::array::from_fn(|i| self.read(function, FIRST_BASE + 4 * i as u8));
            self.change(function, at + 8, |control| (control & 0xffff) | START_RESET);
            let wait = self.budget.channel()?;
            kest::object::sleep(&wait, SETTLE);
            for (index, base) in bases.into_iter().enumerate() {
                self.write(function, FIRST_BASE + 4 * index as u8, base);
            }
        }
        for slot in &mut self.loans {
            if slot.as_ref().is_some_and(|loan| loan.function == function) {
                *slot = None;
            }
        }
        Ok(())
    }
}
