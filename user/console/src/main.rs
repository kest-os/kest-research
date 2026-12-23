//! The driver for a 16550 serial port and the console service on top.
//!
//! One loop serves interrupts and clients, so nothing here needs a lock.
//!
//! Text arrives in small pieces from programs that run at the same time. To
//! keep lines whole, whoever has begun one finishes it before others write,
//! unless that takes too long.
#![no_std]
#![no_main]

use kest::console::{CHUNK, INTERRUPT, READ, READER, WRITE, pack, unpack};
use kest::object::{Channel, Interrupt, Message, Ports, Token};
use kest::{Error, FOREVER, Result, now, startup};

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
/// Writers that wait for the end of another's line. Any more do not wait.
const HELD: usize = 16;
/// How long a line may keep others waiting, in nanoseconds. A busy machine
/// can need a while for an ordinary one.
const PATIENCE: u64 = 200_000_000;
/// A wait that began less than this long ago is recent, in nanoseconds.
const RECENT: u64 = 10_000_000;
const CTRL_C: u8 = 3;
/// Ends this driver, to show that another takes over.
const CTRL_BACKSLASH: u8 = 0x1c;
const ASKED_TO_END: u64 = 1;

/// A line that has begun and not ended.
struct Line {
    badge: u64,
    until: u64,
}

struct Text {
    badge: u64,
    words: [u64; 4],
    token: Token,
}

struct Driver {
    ports: Ports,
    interrupt: Interrupt,
    queue: [u8; QUEUE],
    first: usize,
    length: usize,
    ending: bool,
    readers: [Option<Wait>; READERS],
    line: Option<Line>,
    /// The first to come is the first entry.
    held: [Option<Text>; HELD],
    /// Those who wait for Ctrl-C.
    waiting: [Option<Wait>; WAITING],
}

fn main() -> u64 {
    let listen = Channel::from_raw(startup::require(startup::LISTEN));
    let mut driver = Driver {
        ports: Ports::from_raw(startup::require("ports")),
        interrupt: Interrupt::from_raw(startup::require("irq")),
        queue: [0; QUEUE],
        first: 0,
        length: 0,
        ending: false,
        readers: [const { None }; READERS],
        waiting: [const { None }; WAITING],
        line: None,
        held: [const { None }; HELD],
    };
    match driver.serve(&listen) {
        Ok(()) => ASKED_TO_END,
        Err(error) => error as u64,
    }
}

/// Whether the client with this badge may ask for this.
fn allowed(badge: u64, request: u64) -> bool {
    match request {
        READ => badge == 0 || badge & READER != 0,
        INTERRUPT => badge == 0,
        _ => true,
    }
}

/// Someone who waits, and since when.
struct Wait {
    since: u64,
    token: Token,
}

/// Remember who asked. If there is no room, let the longest wait go, because
/// nobody says when a program that waits has ended. One that goes on asks
/// again at once, so refuse if even the longest wait has just begun.
fn keep(slots: &mut [Option<Wait>], token: Token) {
    let since = now();
    let oldest = slots
        .iter_mut()
        .min_by_key(|slot| slot.as_ref().map_or(0, |wait| wait.since));
    let Some(slot) = oldest else { return };
    let new = match slot.take_if(|wait| since < wait.since.saturating_add(RECENT)) {
        Some(recent) => {
            *slot = Some(recent);
            let _ = token.reply([Error::Limit as u64, 0, 0, 0]);
            return;
        }
        None => Wait { since, token },
    };
    if let Some(longest) = slot.replace(new) {
        let _ = longest.token.reply([Error::Lost as u64, 0, 0, 0]);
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
            let deadline = match &self.line {
                Some(line) if self.held[0].is_some() => line.until,
                _ => FOREVER,
            };
            let message = match listen.receive(deadline) {
                Err(Error::TimedOut) => {
                    self.write_held()?;
                    continue;
                }
                message => message?,
            };
            match message {
                Message::Signal(_) => {
                    self.collect()?;
                    self.interrupt.acknowledge()?;
                    // The line does not fire again for a byte that arrived
                    // between the two steps above.
                    self.collect()?;
                }
                Message::Call {
                    badge,
                    words,
                    token,
                    ..
                } => match words[0] {
                    request if !allowed(badge, request) => {
                        let _ = token.reply([Error::Denied as u64, 0, 0, 0]);
                    }
                    WRITE => {
                        let text = Text {
                            badge,
                            words,
                            token,
                        };
                        let free = self.held.iter().position(Option::is_none);
                        match free.filter(|_| !self.may_write(badge)) {
                            Some(last) => self.held[last] = Some(text),
                            None => self.write(text)?,
                        }
                        self.write_held()?;
                    }
                    READ => {
                        // A prompt ends without a new line.
                        self.line.take_if(|line| line.badge == badge);
                        self.write_held()?;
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

    fn may_write(&self, badge: u64) -> bool {
        let line = self.line.as_ref();
        line.is_none_or(|line| line.badge == badge || now() >= line.until)
    }

    fn write(&mut self, text: Text) -> Result<()> {
        let length = (text.words[1] as usize).min(CHUNK);
        let bytes = unpack([text.words[2], text.words[3]]);
        for &byte in &bytes[..length] {
            if byte == b'\n' {
                self.send(b'\r')?;
            }
            self.send(byte)?;
        }
        if bytes[..length].last() == Some(&b'\n') {
            self.line = None;
        } else if self
            .line
            .as_ref()
            .is_none_or(|line| line.badge != text.badge)
        {
            self.line = Some(Line {
                badge: text.badge,
                until: now() + PATIENCE,
            });
        }
        let _ = text.token.reply([0; 4]);
        Ok(())
    }

    /// Write what no longer has to wait.
    fn write_held(&mut self) -> Result<()> {
        while let Some(text) = self.held[0].take() {
            if !self.may_write(text.badge) {
                self.held[0] = Some(text);
                break;
            }
            self.held.rotate_left(1);
            self.write(text)?;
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
                    for wait in self.waiting.iter_mut().filter_map(Option::take) {
                        let _ = wait.token.reply([0; 4]);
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
            && let Some(wait) = slot.take()
        {
            let count = self.length.min(CHUNK);
            let mut bytes = [0; CHUNK];
            for (index, byte) in bytes[..count].iter_mut().enumerate() {
                *byte = self.queue[(self.first + index) % QUEUE];
            }
            let [a, b] = pack(&bytes);
            // A reader that has ended leaves the bytes for the next one.
            if wait.token.reply([0, count as u64, a, b]).is_ok() {
                self.first = (self.first + count) % QUEUE;
                self.length -= count;
            }
        }
    }
}
