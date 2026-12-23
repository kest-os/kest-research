//! The driver for a VirtIO block device.
//!
//! Two numbers as arguments let a scenario show what is rare otherwise. The
//! driver moves at most as many pages with each request as the first says.
//! It finishes as many requests as the second says and ends while the device
//! works on the next one, so that another driver takes over the same device.
#![no_std]
#![no_main]

use kest::block::{self, Description, Disk, Failure, SECTOR, Transfer};
use kest::map::Lent;
use kest::object::{Channel, Space};
use kest::pci::{self, Buffer, Function};
use kest::virtio::{BLOCK, Device, Piece, Queue};
use kest::{Error, FOREVER, Result, startup};

kest::main!(main);

const PAGE: usize = kest::PAGE as usize;

// Features.
const SIZE_MAX: u64 = 1 << 1;
const SEG_MAX: u64 = 1 << 2;
const READ_ONLY: u64 = 1 << 5;
const BLOCK_SIZE: u64 = 1 << 6;
const FLUSH: u64 = 1 << 9;

// Offsets in the device's own configuration.
const CAPACITY: usize = 0;
const PIECE_BYTES: usize = 8;
const PIECES: usize = 12;
const BLOCK_BYTES: usize = 20;

// Kinds of requests.
const FROM_DEVICE: u32 = 0;
const TO_DEVICE: u32 = 1;
const MAKE_STABLE: u32 = 4;

// The first page of the buffer holds a request's header and status, the
// others its data.
const KIND: usize = 0;
const RESERVED: usize = 4;
const FIRST_SECTOR: usize = 8;
const HEADER_BYTES: u32 = 16;
const STATUS: usize = 16;
const DATA: usize = PAGE;
const DATA_PAGES: usize = 64;

const DONE: u8 = 0;
/// No device answers this, so a status that was never written is no success.
const UNWRITTEN: u8 = 0xff;

const USED: u64 = 1;

struct VirtioDisk<'a> {
    device: Device<'a>,
    queue: Queue<'a>,
    events: Channel,
    buffer: Buffer<'a>,
    /// Where the device finds each page of the buffer.
    addresses: [u64; 1 + DATA_PAGES],
    /// Bytes of data that one request can move.
    most: usize,
    description: Description,
    /// Requests to finish before ending.
    left: u64,
}

fn main() -> u64 {
    let function = Function::new(Channel::from_raw(startup::require(pci::NAME)));
    let listen = Channel::from_raw(startup::require(startup::LISTEN));
    let space = startup::space();
    let text = core::str::from_utf8(startup::arguments()).unwrap_or("");
    let mut numbers = text.split_whitespace().map(str::parse);
    let mut next = || numbers.next().and_then(core::result::Result::ok);
    let pages = next().map_or(DATA_PAGES, |pages: u64| {
        pages.clamp(1, DATA_PAGES as u64) as usize
    });
    match VirtioDisk::open(&function, &space, pages, next()) {
        Ok(mut disk) => block::serve(&listen, &mut disk) as u64,
        Err(error) => error as u64,
    }
}

impl<'a> VirtioDisk<'a> {
    fn open(
        function: &'a Function,
        space: &'a Space,
        pages: usize,
        left: Option<u64>,
    ) -> Result<Self> {
        let device = Device::open(
            function,
            space,
            BLOCK,
            SIZE_MAX | SEG_MAX | READ_ONLY | BLOCK_SIZE | FLUSH,
        )?;
        let has = |feature| device.features & feature != 0;
        // Clients can ask for a single sector at any sector boundary.
        if has(BLOCK_SIZE) {
            let bytes = device.specific::<u32>(BLOCK_BYTES)?;
            if bytes != SECTOR as u32 {
                kest::println!("virtio-block: logical block size {bytes} is unsupported");
                return Err(Error::Invalid);
            }
        }
        // Every piece of data is a page or the start of one.
        if has(SIZE_MAX) && device.specific::<u32>(PIECE_BYTES)? < PAGE as u32 {
            return Err(Error::Invalid);
        }
        // A device that names no limit promises no more than one piece.
        let pieces = if has(SEG_MAX) {
            device.specific::<u32>(PIECES)? as usize
        } else {
            1
        };
        // Wider fields than 32 bits must be read in halves.
        let [low, high] = [CAPACITY, CAPACITY + 4].map(|half| device.specific::<u32>(half));
        let description = Description {
            sectors: u64::from(low?) | u64::from(high?) << 32,
            read_only: has(READ_ONLY),
            volatile: false,
        };

        let events = startup::budget().channel()?;
        let queue = device.queue(0, 0, &events, USED)?;
        // The header and the status take a piece each.
        let room = usize::from(queue.entries()).saturating_sub(2);
        if room == 0 {
            return Err(Error::Limit);
        }
        let buffer = function.buffer(space, 1 + DATA_PAGES as u64)?;
        let mut addresses = [0; 1 + DATA_PAGES];
        for (page, address) in addresses.iter_mut().enumerate() {
            *address = function.address(&buffer, page * PAGE)?;
        }
        device.run()?;
        Ok(Self {
            device,
            queue,
            events,
            buffer,
            addresses,
            most: pages.min(room).min(pieces.max(1)) * PAGE,
            description,
            left: left.unwrap_or(u64::MAX),
        })
    }

    /// Let the device carry out one request on the first `bytes` of data.
    fn request(&mut self, kind: u32, sector: u64, bytes: usize) -> block::Result<()> {
        let memory = &self.buffer.mapping;
        memory.write(KIND, kind);
        memory.write(RESERVED, 0_u32);
        memory.write(FIRST_SECTOR, sector);
        memory.write(STATUS, UNWRITTEN);

        let [control, data @ ..] = self.addresses;
        let header = Piece {
            address: control,
            bytes: HEADER_BYTES,
            writable: false,
        };
        let mut pieces = [header; 2 + DATA_PAGES];
        let pages = bytes.div_ceil(PAGE);
        for (page, address) in data.into_iter().enumerate().take(pages) {
            pieces[1 + page] = Piece {
                address,
                bytes: (bytes - page * PAGE).min(PAGE) as u32,
                writable: kind == FROM_DEVICE,
            };
        }
        pieces[1 + pages] = Piece {
            address: control + STATUS as u64,
            bytes: 1,
            writable: true,
        };
        self.queue
            .submit(&pieces[..2 + pages])
            .expect("the queue has room for the only request");
        self.device.notify(&self.queue);
        if self.left == 0 {
            kest::exit(0);
        }
        self.left -= 1;
        // The buffer belongs to the device until the request comes back, so
        // there is no way on without an answer.
        while self.queue.finished().is_none() {
            self.events
                .receive(FOREVER)
                .expect("the channel lives as long as this program");
        }
        match self.buffer.mapping.read(STATUS) {
            DONE => Ok(()),
            _ => Err(Failure::Device),
        }
    }

    /// Split a transfer into requests: where each starts, and its bytes.
    fn requests(&self, transfer: Transfer) -> impl Iterator<Item = (u64, usize, usize)> + use<> {
        let (total, most) = (transfer.sectors * SECTOR, self.most);
        (0..total).step_by(most).map(move |done| {
            let sector = transfer.sector + (done / SECTOR) as u64;
            (sector, transfer.offset + done, most.min(total - done))
        })
    }
}

impl Disk for VirtioDisk<'_> {
    fn describe(&self) -> Description {
        self.description
    }

    fn read(&mut self, transfer: Transfer, memory: &Lent) -> block::Result<()> {
        for (sector, offset, bytes) in self.requests(transfer) {
            self.request(FROM_DEVICE, sector, bytes)?;
            memory.put(offset, &self.buffer.memory, DATA, bytes)?;
        }
        Ok(())
    }

    fn write(&mut self, transfer: Transfer, memory: &Lent) -> block::Result<()> {
        for (sector, offset, bytes) in self.requests(transfer) {
            memory.get(offset, &self.buffer.memory, DATA, bytes)?;
            self.request(TO_DEVICE, sector, bytes)?;
        }
        Ok(())
    }

    fn flush(&mut self) -> block::Result<()> {
        // A device without this feature finishes a write only once it is
        // stable.
        if self.device.features & FLUSH == 0 {
            return Ok(());
        }
        self.request(MAKE_STABLE, 0, 0)
    }
}
