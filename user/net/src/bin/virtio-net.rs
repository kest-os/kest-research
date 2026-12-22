//! The driver for a VirtIO network card.
//!
//! Each queue has a buffer divided into as many slots as it has entries. A
//! slot holds one frame, so the device only ever sees this program's own
//! copies. Every receiving slot is with the device or holds a frame that
//! nobody has taken yet.
#![no_std]
#![no_main]

use kest::map::Lent;
use kest::net::{Card, Description, Failure, HEADER, serve};
use kest::object::{Channel, Space};
use kest::pci::{self, Buffer, Function};
use kest::virtio::{Device, NETWORK, Piece, Queue};
use kest::{Error, PAGE, Result, startup};

kest::main!(main);

/// The device has an address of its own.
const HAS_ADDRESS: u64 = 1 << 5;

// The queues, which also number their interrupts, and the signal of both.
const RECEIVING: u16 = 0;
const SENDING: u16 = 1;
const USED: u64 = 1;

/// The largest frame without the features for longer ones.
const LARGEST: usize = 1514;
/// Precedes every frame. All zeroes when sending: nothing is left for the
/// device to do.
const DEVICE_HEADER: usize = 12;
/// Where a frame begins in its slot. A multiple of eight lets it be copied
/// by the word.
const FRAME: usize = 16;
/// Two slots fit a page. None crosses into the next, which the device may
/// find anywhere.
const SLOT: usize = PAGE as usize / 2;
/// The most slots, and the fewest that keep the frames that were promised.
const SLOTS: usize = 128;
const FEWEST: usize = 32;

fn main() -> u64 {
    let function = Function::new(Channel::from_raw(startup::require(pci::NAME)));
    let listen = Channel::from_raw(startup::require(startup::LISTEN));
    let space = startup::space();
    let error = match VirtioNet::open(&function, &space, &listen) {
        Ok(mut card) => serve(&listen, &mut card),
        Err(error) => error,
    };
    error as u64
}

/// One queue and its slots.
struct Slots<'a> {
    queue: Queue<'a>,
    buffer: Buffer<'a>,
    /// Where the device finds each slot.
    addresses: [u64; SLOTS],
    /// Which slot each chain in the queue stands for.
    chains: [usize; SLOTS],
}

impl<'a> Slots<'a> {
    fn new(
        device: &Device<'a>,
        function: &Function,
        space: &'a Space,
        index: u16,
        listen: &Channel,
    ) -> Result<Self> {
        let queue = device.queue(index, index, listen, USED)?;
        let count = usize::from(queue.entries());
        if !(FEWEST..=SLOTS).contains(&count) {
            return Err(Error::Limit);
        }
        let buffer = function.buffer(space, (count * SLOT) as u64 / PAGE)?;
        let mut addresses = [0; SLOTS];
        for (slot, address) in addresses[..count].iter_mut().enumerate() {
            *address = function.address(&buffer, slot * SLOT)?;
        }
        Ok(Self {
            queue,
            buffer,
            addresses,
            chains: [0; SLOTS],
        })
    }

    fn count(&self) -> usize {
        usize::from(self.queue.entries())
    }

    /// Let the device have a slot, with a frame to send or room for one.
    fn hand_over(&mut self, device: &Device<'_>, slot: usize, frame: usize, writable: bool) {
        let piece = Piece {
            address: self.addresses[slot] + (FRAME - DEVICE_HEADER) as u64,
            bytes: (DEVICE_HEADER + frame) as u32,
            writable,
        };
        let chain = self.queue.submit(&[piece]);
        let chain = chain.expect("the queue has an entry for every slot");
        self.chains[usize::from(chain)] = slot;
        device.notify(&self.queue);
    }

    /// A slot that the device is done with, and the bytes it wrote.
    fn take_back(&mut self) -> Option<(usize, usize)> {
        let (chain, bytes) = self.queue.finished()?;
        Some((self.chains[usize::from(chain)], bytes as usize))
    }
}

struct VirtioNet<'a> {
    device: Device<'a>,
    address: [u8; 6],
    receiving: Slots<'a>,
    /// The slot and length of the oldest frame. Later ones stay in the
    /// queue, which keeps them in order.
    oldest: Option<(usize, usize)>,
    sending: Slots<'a>,
    /// A bit for each slot that can take a frame to send.
    idle: u128,
}

impl<'a> VirtioNet<'a> {
    fn open(function: &'a Function, space: &'a Space, listen: &Channel) -> Result<Self> {
        let device = Device::open(function, space, NETWORK, HAS_ADDRESS)?;
        if device.features & HAS_ADDRESS == 0 {
            return Err(Error::Invalid);
        }
        let mut address = [0; 6];
        for (offset, byte) in address.iter_mut().enumerate() {
            *byte = device.specific(offset)?;
        }
        let receiving = Slots::new(&device, function, space, RECEIVING, listen)?;
        let sending = Slots::new(&device, function, space, SENDING, listen)?;
        device.run()?;
        let mut card = Self {
            device,
            address,
            receiving,
            oldest: None,
            idle: u128::MAX >> (SLOTS - sending.count()),
            sending,
        };
        for slot in 0..card.receiving.count() {
            card.offer(slot);
        }
        Ok(card)
    }

    /// Let the device fill a slot with the next frame.
    fn offer(&mut self, slot: usize) {
        self.receiving.hand_over(&self.device, slot, LARGEST, true);
    }
}

impl Card for VirtioNet<'_> {
    fn describe(&self) -> Description {
        Description {
            address: self.address,
            largest: LARGEST,
        }
    }

    fn send(&mut self, memory: &Lent, offset: usize, length: usize) -> kest::net::Result<()> {
        // Do not depend on the interrupt having been heard already.
        self.signal();
        if self.idle == 0 {
            return Err(Failure::Busy);
        }
        let slot = self.idle.trailing_zeros() as usize;
        // The slot stays idle if the client has taken its memory away.
        let to = slot * SLOT + FRAME;
        memory.get(offset, &self.sending.buffer.memory, to, length)?;
        self.idle &= !(1 << slot);
        self.sending.hand_over(&self.device, slot, length, false);
        Ok(())
    }

    fn waiting(&mut self) -> Option<usize> {
        while self.oldest.is_none() {
            let (slot, bytes) = self.receiving.take_back()?;
            match bytes.checked_sub(DEVICE_HEADER) {
                Some(length) if (HEADER..=LARGEST).contains(&length) => {
                    self.oldest = Some((slot, length));
                }
                // No frame has such a length.
                _ => self.offer(slot),
            }
        }
        self.oldest.map(|(_, length)| length)
    }

    fn take(&mut self, into: Option<(&Lent, usize)>) -> kest::net::Result<()> {
        let Some((slot, length)) = self.oldest.take() else {
            return Ok(());
        };
        let copied = into.map_or(Ok(()), |(memory, offset)| {
            let from = slot * SLOT + FRAME;
            memory.put(offset, &self.receiving.buffer.memory, from, length)
        });
        // The card gets its buffer back whatever became of the copy.
        self.offer(slot);
        Ok(copied?)
    }

    fn signal(&mut self) {
        // Received frames wait in the queue until `waiting` asks for them.
        while let Some((slot, _)) = self.sending.take_back() {
            self.idle |= 1 << slot;
        }
    }
}
