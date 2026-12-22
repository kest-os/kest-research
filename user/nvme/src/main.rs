//! The driver for an NVMe disk: namespace 1 of one controller.
//!
//! This follows the NVM Express base and NVM command set specifications:
//! <https://nvmexpress.org/specifications/>. The block service serves one
//! request at a time, so each queue only ever holds one command.
//!
//! With a number as its argument it moves at most that many pages with each
//! command, so that a scenario can show requests that take several.
#![no_std]
#![no_main]

use core::sync::atomic::{Ordering, fence};
use kest::block::{Description, Disk, Failure, Result, SECTOR, Transfer, serve};
use kest::map::{Lent, Mapping};
use kest::object::{Channel, Interrupt, Space, sleep};
use kest::pci::{self, Buffer, Function};
use kest::{Error, now, println, startup};

kest::main!(main);

const PAGE: usize = kest::PAGE as usize;
const MILLISECOND: u64 = 1_000_000;
/// How long a command may take, in nanoseconds.
const PATIENCE: u64 = 30_000 * MILLISECOND;

/// Mass storage, non-volatile memory, NVM Express.
const CLASS: u32 = 0x01_08_02;

// Offsets of the registers.
const CAPABILITIES: usize = 0x00;
const CONFIGURATION: usize = 0x14;
const STATUS: usize = 0x1c;
const ADMIN_ENTRIES: usize = 0x24;
const ADMIN_SUBMISSIONS: usize = 0x28;
const ADMIN_COMPLETIONS: usize = 0x30;
const DOORBELLS: usize = 0x1000;

const ENABLE: u32 = 1;
/// Submissions of 2^6 bytes, completions of 2^4 and pages of 4 KiB.
const SIZES: u32 = 6 << 16 | 4 << 20;
const READY: u32 = 1;
const FATAL: u32 = 1 << 1;

// Admin commands.
const CREATE_SUBMISSIONS: u8 = 0x01;
const CREATE_COMPLETIONS: u8 = 0x05;
const IDENTIFY: u8 = 0x06;
const SET_FEATURES: u8 = 0x09;

/// What to identify.
const NAMESPACE_DATA: u32 = 0;
const CONTROLLER_DATA: u32 = 1;
/// The feature that says how many queues there may be.
const QUEUE_COUNT: u32 = 7;

// I/O commands.
const FLUSH: u8 = 0x00;
const WRITE: u8 = 0x01;
const READ: u8 = 0x02;

const NAMESPACE: u32 = 1;

/// The two queues, by number.
const ADMIN: usize = 0;
const IO: usize = 1;
/// The fewest a queue can have. A full one holds one less.
const ENTRIES: usize = 2;

/// The only interrupt, which the admin queue always uses.
const VECTOR: u16 = 0;
const COMPLETED: u64 = 1;

// The buffer holds two pages for each queue, then a list of where the
// controller finds the data pages after the first, then the data.
const LIST: usize = 4 * PAGE;
const DATA: usize = 5 * PAGE;
const DATA_PAGES: usize = 64;

const fn submissions(queue: usize) -> usize {
    2 * queue * PAGE
}

const fn completions(queue: usize) -> usize {
    submissions(queue) + PAGE
}

/// Why the driver cannot begin.
struct Reason(&'static str);

impl From<Error> for Reason {
    fn from(_: Error) -> Self {
        Self("the PCI service or the kernel refused a request")
    }
}

impl From<Failure> for Reason {
    fn from(_: Failure) -> Self {
        Self("the controller refused a command")
    }
}

fn ensure(condition: bool, reason: &'static str) -> core::result::Result<(), Reason> {
    if condition {
        Ok(())
    } else {
        Err(Reason(reason))
    }
}

fn main() -> u64 {
    let function = Function::new(Channel::from_raw(startup::require(pci::NAME)));
    let listen = Channel::from_raw(startup::require(startup::LISTEN));
    let space = startup::space();
    let text = core::str::from_utf8(startup::arguments()).unwrap_or("");
    let pages = text.trim().parse().unwrap_or(DATA_PAGES);
    match Nvme::open(&function, &space, pages.clamp(1, DATA_PAGES)) {
        Ok(mut disk) => serve(&listen, &mut disk) as u64,
        Err(Reason(reason)) => {
            println!("nvme: {reason}");
            1
        }
    }
}

#[derive(Default)]
struct Command {
    operation: u8,
    namespace: u32,
    /// Where the data is: the first page, and the second or a list.
    data: [u64; 2],
    /// Words 10 to 12, which depend on the operation.
    words: [u32; 3],
}

struct Nvme<'a> {
    registers: Mapping<'a>,
    buffer: Buffer<'a>,
    /// Where the controller finds the data and the list.
    data: u64,
    list: u64,
    events: Channel,
    _interrupt: Interrupt,
    /// How many commands each queue has completed.
    completed: [usize; 2],
    /// Bytes from one doorbell to the next.
    stride: usize,
    /// The most pages that one command moves.
    pages: usize,
    description: Description,
}

impl<'a> Nvme<'a> {
    fn open(
        function: &Function,
        space: &'a Space,
        pages: usize,
    ) -> core::result::Result<Self, Reason> {
        ensure(
            function.identity()?.class >> 8 == CLASS,
            "this is not an NVMe controller",
        )?;
        let registers = Mapping::new(space, &function.registers(0)?, true)?;
        let events = startup::budget().channel()?;
        let capabilities: u64 = registers.read(CAPABILITIES);
        ensure(
            capabilities >> 37 & 1 != 0,
            "the controller lacks the NVM command set",
        )?;
        ensure(
            capabilities >> 48 & 0xf == 0,
            "the controller does not support pages of 4 KiB",
        )?;
        // The controller gives its limit in units of 500 ms.
        let limit = ((capabilities >> 24 & 0xff) + 1) * 500 * MILLISECOND;

        // Whoever used the controller before may have left it running. It
        // must not be stopped while it still starts.
        if registers.read::<u32>(CONFIGURATION) & ENABLE != 0 {
            let _ = wait(&registers, &events, true, limit);
            registers.write(CONFIGURATION, 0_u32);
        }
        wait(&registers, &events, false, limit)?;

        let buffer = function.buffer(space, (DATA / PAGE + DATA_PAGES) as u64)?;
        for page in 1..DATA_PAGES {
            let address = function.address(&buffer, DATA + page * PAGE)?;
            buffer.mapping.write(LIST + (page - 1) * 8, address);
        }
        let last = ENTRIES as u32 - 1;
        registers.write(ADMIN_ENTRIES, last << 16 | last);
        for (register, part) in [
            (ADMIN_SUBMISSIONS, submissions(ADMIN)),
            (ADMIN_COMPLETIONS, completions(ADMIN)),
        ] {
            registers.write(register, function.address(&buffer, part)?);
        }
        let interrupt = function.interrupt(VECTOR, &events, COMPLETED)?;
        function.start()?;
        registers.write(CONFIGURATION, SIZES | ENABLE);
        wait(&registers, &events, true, limit)?;

        let mut disk = Self {
            data: function.address(&buffer, DATA)?,
            list: function.address(&buffer, LIST)?,
            registers,
            buffer,
            events,
            _interrupt: interrupt,
            completed: [0; 2],
            stride: 4 << (capabilities >> 32 & 0xf),
            pages,
            description: Description {
                sectors: 0,
                read_only: false,
                volatile: false,
            },
        };
        disk.identify()?;
        disk.create_io_queue(function)?;
        Ok(disk)
    }

    /// Learn the limits of the controller and the shape of the namespace.
    fn identify(&mut self) -> core::result::Result<(), Reason> {
        let mut command = Command {
            operation: IDENTIFY,
            data: [self.data, 0],
            words: [CONTROLLER_DATA, 0, 0],
            ..Command::default()
        };
        self.run(ADMIN, &command)?;
        // The most pages for each command, as a power of two. Zero means
        // that there is no limit.
        let most: u8 = self.buffer.mapping.read(DATA + 77);
        if most != 0 {
            let most = 1_usize.checked_shl(most.into()).unwrap_or(usize::MAX);
            self.pages = self.pages.min(most);
        }

        command.namespace = NAMESPACE;
        command.words[0] = NAMESPACE_DATA;
        self.run(ADMIN, &command)?;
        let data = &self.buffer.mapping;
        // The number of the current format is split into two fields.
        let format = usize::from(data.read::<u8>(DATA + 26));
        let format = format & 0xf | (format >> 1) & 0x30;
        let format: u32 = data.read(DATA + 128 + 4 * format);
        let (metadata, sector) = (format & 0xffff, format >> 16 & 0xff);
        ensure(
            metadata == 0 && sector == SECTOR.ilog2(),
            "namespace 1 does not consist of plain sectors of 512 bytes",
        )?;
        self.description = Description {
            sectors: data.read(DATA),
            read_only: data.read::<u8>(DATA + 99) & 1 != 0,
            volatile: false,
        };
        Ok(())
    }

    fn create_io_queue(&mut self, function: &Function) -> core::result::Result<(), Reason> {
        const CONTIGUOUS: u32 = 1;
        const INTERRUPTS: u32 = 1 << 1;
        let queue = IO as u32;
        let size = (ENTRIES as u32 - 1) << 16 | queue;
        let completion_flags = CONTIGUOUS | INTERRUPTS | u32::from(VECTOR) << 16;
        let submission_flags = CONTIGUOUS | queue << 16;
        let completions = function.address(&self.buffer, completions(IO))?;
        let submissions = function.address(&self.buffer, submissions(IO))?;
        for (operation, address, words) in [
            // Zero asks for one queue of each kind.
            (SET_FEATURES, 0, [QUEUE_COUNT, 0, 0]),
            // Submissions name the queue that receives their completions.
            (CREATE_COMPLETIONS, completions, [size, completion_flags, 0]),
            (CREATE_SUBMISSIONS, submissions, [size, submission_flags, 0]),
        ] {
            let command = Command {
                operation,
                data: [address, 0],
                words,
                ..Command::default()
            };
            self.run(ADMIN, &command)?;
        }
        Ok(())
    }

    /// Tell the controller how far a ring has been used. Each queue has a
    /// doorbell for submissions and then one for completions.
    fn ring(&self, doorbell: usize, entry: usize) {
        // The controller must see the memory before it is told to look.
        fence(Ordering::SeqCst);
        let place = DOORBELLS + doorbell * self.stride;
        self.registers.write(place, entry as u32);
    }

    /// Give the controller one command and wait until it is complete.
    fn run(&mut self, queue: usize, command: &Command) -> Result<()> {
        // With one command at a time both rings are at the same entry.
        let entry = self.completed[queue] % ENTRIES;
        let next = (entry + 1) % ENTRIES;
        // The controller sets this bit in its first round through the ring,
        // clears it in the second and so on.
        let phase = (self.completed[queue] / ENTRIES).is_multiple_of(2);
        self.completed[queue] += 1;

        // The other fields, including the command's number, stay zero.
        let memory = &self.buffer.mapping;
        let submission = submissions(queue) + entry * 64;
        memory.write(submission, u32::from(command.operation));
        memory.write(submission + 4, command.namespace);
        for (index, address) in command.data.into_iter().enumerate() {
            memory.write(submission + 24 + index * 8, address);
        }
        for (index, word) in command.words.into_iter().enumerate() {
            memory.write(submission + 40 + index * 4, word);
        }
        self.ring(2 * queue, next);

        let deadline = now().saturating_add(PATIENCE);
        let status = loop {
            let word: u32 = memory.read(completions(queue) + entry * 16 + 12);
            if (word >> 16 & 1 != 0) == phase {
                break word >> 17;
            }
            // A command that is still running may use the buffer at any
            // time. Only a driver that starts over can trust it again.
            if self.events.receive(deadline).is_err() {
                panic!("the controller stopped answering");
            }
        };
        // Read what the command produced only after its completion.
        fence(Ordering::SeqCst);
        self.ring(2 * queue + 1, next);
        if status == 0 {
            Ok(())
        } else {
            Err(Failure::Device)
        }
    }

    /// Move sectors between the disk and the start of the data pages.
    fn transfer(&mut self, operation: u8, sector: u64, sectors: usize) -> Result<()> {
        let second = match (sectors * SECTOR).div_ceil(PAGE) {
            1 => 0,
            2 => self.buffer.mapping.read(LIST),
            _ => self.list,
        };
        let command = Command {
            operation,
            namespace: NAMESPACE,
            data: [self.data, second],
            words: [sector as u32, (sector >> 32) as u32, sectors as u32 - 1],
        };
        self.run(IO, &command)
    }

    /// Split a request into parts that one command can move. Each has its
    /// first sector, how many there are and their place in the memory.
    fn parts(&self, whole: Transfer) -> impl Iterator<Item = (u64, usize, usize)> + use<> {
        let most = self.pages * PAGE / SECTOR;
        (0..whole.sectors).step_by(most).map(move |done| {
            let sectors = most.min(whole.sectors - done);
            let place = whole.offset + done * SECTOR;
            (whole.sector + done as u64, sectors, place)
        })
    }
}

impl Disk for Nvme<'_> {
    fn describe(&self) -> Description {
        self.description
    }

    fn read(&mut self, transfer: Transfer, memory: &Lent) -> Result<()> {
        for (sector, sectors, place) in self.parts(transfer) {
            self.transfer(READ, sector, sectors)?;
            memory.put(place, &self.buffer.memory, DATA, sectors * SECTOR)?;
        }
        Ok(())
    }

    fn write(&mut self, transfer: Transfer, memory: &Lent) -> Result<()> {
        for (sector, sectors, place) in self.parts(transfer) {
            memory.get(place, &self.buffer.memory, DATA, sectors * SECTOR)?;
            self.transfer(WRITE, sector, sectors)?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        let command = Command {
            operation: FLUSH,
            namespace: NAMESPACE,
            ..Command::default()
        };
        self.run(IO, &command)
    }
}

/// Wait until the controller has started or stopped, for at most `limit`
/// nanoseconds.
fn wait(
    registers: &Mapping<'_>,
    events: &Channel,
    started: bool,
    limit: u64,
) -> core::result::Result<(), Reason> {
    let deadline = now().saturating_add(limit);
    loop {
        let status: u32 = registers.read(STATUS);
        ensure(
            !started || status & FATAL == 0,
            "the controller failed to start",
        )?;
        if (status & READY != 0) == started {
            return Ok(());
        }
        ensure(
            now() < deadline,
            "the controller did not start or stop in time",
        )?;
        sleep(events, MILLISECOND);
    }
}
