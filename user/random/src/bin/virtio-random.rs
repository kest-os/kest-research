//! The driver for a VirtIO entropy device.
//!
//! With a number as its argument it ends after that many answers, so that
//! a scenario can show another driver taking over the same device.
#![no_std]
#![no_main]

use kest::object::{Channel, Message, Space};
use kest::pci::{self, Function};
use kest::random::FILL;
use kest::virtio::{Device, Piece};
use kest::{Error, FOREVER, Result, startup};

kest::main!(main);

const USED: u64 = 1;
const BYTES: u32 = 24;

fn main() -> u64 {
    let function = Function::new(Channel::from_raw(startup::require(pci::NAME)));
    let listen = Channel::from_raw(startup::require("listen"));
    match serve(&function, &listen, &startup::space()) {
        Ok(()) => 0,
        Err(error) => error as u64,
    }
}

fn serve(function: &Function, listen: &Channel, space: &Space) -> Result<()> {
    let events = startup::budget().channel()?;
    let device = Device::open(function, space, 0)?;
    let mut queue = device.queue(0, 0, &events, USED)?;
    let buffer = function.buffer(space, 1)?;
    let address = function.address(&buffer, 0)?;
    device.run()?;
    let text = core::str::from_utf8(startup::arguments()).unwrap_or("");
    let last: u64 = text.trim().parse().unwrap_or(u64::MAX);
    for _ in 0..last {
        let Message::Call { words, token, .. } = listen.receive(FOREVER)? else {
            continue;
        };
        if words[0] != FILL {
            let _ = token.reply([Error::UnknownCall as u64, 0, 0, 0]);
            continue;
        }
        // The device may return fewer bytes than asked for, but never none.
        let mut answer = [0; 3];
        let mut have = 0;
        while have < BYTES {
            let piece = Piece {
                address,
                bytes: BYTES - have,
                writable: true,
            };
            queue.submit(&[piece]).ok_or(Error::Limit)?;
            device.notify(&queue);
            let bytes = loop {
                if let Some((_, bytes)) = queue.finished() {
                    break bytes.min(BYTES - have);
                }
                events.receive(FOREVER)?;
            };
            for index in 0..bytes {
                let byte: u8 = buffer.mapping.read(index as usize);
                let place = (have + index) as usize;
                answer[place / 8] |= u64::from(byte) << (place % 8 * 8);
            }
            have += bytes;
        }
        let _ = token.reply([0, answer[0], answer[1], answer[2]]);
    }
    Ok(())
}
