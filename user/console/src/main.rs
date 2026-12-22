//! The driver for a 16550 serial port and the console service on top.
//!
//! One loop serves interrupts and clients, so nothing here needs a lock.
#![no_std]
#![no_main]

use kest::console::{CHUNK, INTERRUPT, READ, WRITE, pack, unpack};
use kest::object::{Channel, Interrupt, Message, Ports, Token};
use kest::{Error, FOREVER, Result, startup};

kest::main!(main);

// Registers.
const DATA: u16 = 0;
const INTERRUPTS: u16 = 1;
const FIFO_CONTROL: u16 = 2;
const LINE_CONTROL: u16 = 3;
const MODEM_CONTROL: u16 = 4;
const LINE_STATUS: u16 = 5;

const RECEIVED: u8 = 1;
const CAN_SEND: u8 = 1 << 5;
/// Eight data bits, no parity, one stop bit.
const FRAME_8N1: u8 = 0x03;
/// Keep both queues and what is in them.
const FIFOS_ON: u8 = 0x01;
/// Data terminal ready, request to send, and OUT2, which connects the
/// port's interrupt to the line.
const READY: u8 = 0x0b;

/// Bytes typed ahead of any reader. More are dropped.
const QUEUE: usize = 1024;
const READERS: usize = 8;
const WAITING: usize = 8;
const CTRL_C: u8 = 3;
/// Ends this driver, to show that another takes over.
const CTRL_BACKSLASH: u8 = 0x1c;
const ASKED_TO_END: u64 = 1;

struct Driver {
    ports: Ports,
    interrupt: Interrupt,
    queue: [u8; QUEUE],
    first: usize,
    length: usize,
    ending: bool,
    readers: [Option<Token>; READERS],
    /// Those who wait for Ctrl-C.
    waiting: [Option<Token>; WAITING],
}

fn main() -> u64 {
    let listen = Channel::from_raw(startup::require("listen"));
    let mut driver = Driver {
        ports: Ports::from_raw(startup::require("ports")),
        interrupt: Interrupt::from_raw(startup::require("irq")),
        queue: [0; QUEUE],
        first: 0,
        length: 0,
        ending: false,
        readers: [const { None }; READERS],
        waiting: [const { None }; WAITING],
    };
    match driver.serve(&listen) {
        Ok(()) => ASKED_TO_END,
        Err(error) => error as u64,
    }
}

/// Remember who asked, or refuse if there are too many.
fn keep(slots: &mut [Option<Token>], token: Token) {
    match slots.iter_mut().find(|slot| slot.is_none()) {
        Some(slot) => *slot = Some(token),
        None => {
            let _ = token.reply([Error::Limit as u64, 0, 0, 0]);
        }
    }
}

impl Driver {
    fn serve(&mut self, listen: &Channel) -> Result<()> {
        // The kernel has already set the speed.
        self.ports.write(LINE_CONTROL, FRAME_8N1)?;
        self.ports.write(FIFO_CONTROL, FIFOS_ON)?;
        self.ports.write(MODEM_CONTROL, READY)?;
        self.ports.write(INTERRUPTS, RECEIVED)?;
        // Input may have arrived before the interrupt was enabled.
        self.collect()?;
        while !self.ending {
            match listen.receive(FOREVER)? {
                Message::Signal(_) => {
                    self.collect()?;
                    self.interrupt.acknowledge()?;
                    // The line does not fire again for a byte that arrived
                    // between the two steps above.
                    self.collect()?;
                }
                Message::Call { words, token, .. } => match words[0] {
                    WRITE => {
                        let length = (words[1] as usize).min(CHUNK);
                        for &byte in &unpack([words[2], words[3]])[..length] {
                            if byte == b'\n' {
                                self.send(b'\r')?;
                            }
                            self.send(byte)?;
                        }
                        let _ = token.reply([0; 4]);
                    }
                    READ => {
                        keep(&mut self.readers, token);
                        self.answer();
                    }
                    INTERRUPT => keep(&mut self.waiting, token),
                    _ => {
                        let _ = token.reply([Error::UnknownCall as u64, 0, 0, 0]);
                    }
                },
                _ => {}
            }
        }
        Ok(())
    }

    fn send(&self, byte: u8) -> Result<()> {
        while self.ports.read(LINE_STATUS)? & CAN_SEND == 0 {
            core::hint::spin_loop();
        }
        self.ports.write(DATA, byte)
    }

    /// Take every byte the port has received.
    fn collect(&mut self) -> Result<()> {
        while self.ports.read(LINE_STATUS)? & RECEIVED != 0 {
            let byte = self.ports.read(DATA)?;
            match byte {
                CTRL_C => {
                    for token in self.waiting.iter_mut().filter_map(Option::take) {
                        let _ = token.reply([0; 4]);
                    }
                }
                CTRL_BACKSLASH => self.ending = true,
                _ if self.length < QUEUE => {
                    self.queue[(self.first + self.length) % QUEUE] = byte;
                    self.length += 1;
                }
                _ => {}
            }
        }
        self.answer();
        Ok(())
    }

    /// Give waiting readers what has arrived.
    fn answer(&mut self) {
        while self.length > 0
            && let Some(slot) = self.readers.iter_mut().find(|slot| slot.is_some())
            && let Some(token) = slot.take()
        {
            let count = self.length.min(CHUNK);
            let mut bytes = [0; CHUNK];
            for (index, byte) in bytes[..count].iter_mut().enumerate() {
                *byte = self.queue[(self.first + index) % QUEUE];
            }
            let [a, b] = pack(&bytes);
            // A reader that has ended leaves the bytes for the next one.
            if token.reply([count as u64, a, b, 0]).is_ok() {
                self.first = (self.first + count) % QUEUE;
                self.length -= count;
            }
        }
    }
}
