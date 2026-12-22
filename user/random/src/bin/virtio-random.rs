//! The driver for a VirtIO entropy device.
//!
//! With a number as its argument it ends after that many answers, so that
//! a scenario can show another driver taking over the same device.
#![no_std]
#![no_main]

use kest::object::{Channel, Space};
use kest::pci::{self, Buffer, Function};
use kest::random::{Source, serve};
use kest::virtio::{Device, ENTROPY, Piece, Queue};
use kest::{Error, FOREVER, Result, startup};

kest::main!(main);

const USED: u64 = 1;
const BYTES: u32 = 24;

struct VirtioRandom<'a> {
    device: Device<'a>,
    queue: Queue<'a>,
    events: Channel,
    buffer: Buffer<'a>,
    /// Where the device finds the buffer.
    address: u64,
    /// Answers to give before ending.
    left: u64,
}

fn main() -> u64 {
    let function = Function::new(Channel::from_raw(startup::require(pci::NAME)));
    let listen = Channel::from_raw(startup::require(startup::LISTEN));
    let space = startup::space();
    match VirtioRandom::open(&function, &space) {
        Ok(mut source) => serve(&listen, &mut source) as u64,
        Err(error) => error as u64,
    }
}

impl<'a> VirtioRandom<'a> {
    fn open(function: &'a Function, space: &'a Space) -> Result<Self> {
        let events = startup::budget().channel()?;
        let device = Device::open(function, space, ENTROPY, 0)?;
        let queue = device.queue(0, 0, &events, USED)?;
        let buffer = function.buffer(space, 1)?;
        let address = function.address(&buffer, 0)?;
        device.run()?;
        let text = core::str::from_utf8(startup::arguments()).unwrap_or("");
        Ok(Self {
            device,
            queue,
            events,
            buffer,
            address,
            left: text.trim().parse().unwrap_or(u64::MAX),
        })
    }
}

impl Source for VirtioRandom<'_> {
    fn fill(&mut self) -> Result<[u64; 3]> {
        self.left = self.left.checked_sub(1).ok_or(Error::Limit)?;
        // The device may return fewer bytes than asked for, but never none.
        let mut answer = [0; 3];
        let mut have = 0;
        while have < BYTES {
            let piece = Piece {
                address: self.address,
                bytes: BYTES - have,
                writable: true,
            };
            self.queue.submit(&[piece]).ok_or(Error::Limit)?;
            self.device.notify(&self.queue);
            let bytes = loop {
                if let Some((_, bytes)) = self.queue.finished() {
                    break bytes.min(BYTES - have);
                }
                self.events.receive(FOREVER)?;
            };
            for index in 0..bytes {
                let byte: u8 = self.buffer.mapping.read(index as usize);
                let place = (have + index) as usize;
                answer[place / 8] |= u64::from(byte) << (place % 8 * 8);
            }
            have += bytes;
        }
        Ok(answer)
    }
}
