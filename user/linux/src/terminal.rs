//! Input from a terminal, line by line.
//!
//! The console passes on what is typed. A Linux terminal shows it, lets the
//! user correct the line and hands it over when it is complete.

const LINE: usize = 1024;
const READY: usize = 4096;
const END_OF_INPUT: u8 = 4;
const BACKSPACE: u8 = 8;
const DELETE: u8 = 127;
const ERASE_LINE: u8 = 21;

pub struct Terminal {
    line: [u8; LINE],
    typed: usize,
    ready: [u8; READY],
    length: usize,
    /// The user ended the input. One read learns about it.
    ended: bool,
}

impl Terminal {
    pub const NEW: Self = Self {
        line: [0; LINE],
        typed: 0,
        ready: [0; READY],
        length: 0,
        ended: false,
    };

    /// Take one typed byte. `echo` shows text on the terminal.
    pub fn feed(&mut self, byte: u8, mut echo: impl FnMut(&[u8])) {
        const RUBOUT: &[u8] = b"\x08 \x08";
        match byte {
            b'\r' | b'\n' => {
                echo(b"\n");
                self.finish(true);
            }
            END_OF_INPUT if self.typed == 0 => self.ended = true,
            END_OF_INPUT => self.finish(false),
            BACKSPACE | DELETE if self.typed > 0 => {
                self.typed -= 1;
                echo(RUBOUT);
            }
            ERASE_LINE => {
                for _ in 0..core::mem::take(&mut self.typed) {
                    echo(RUBOUT);
                }
            }
            b' '..=b'~' | b'\t' | 0x80.. if self.typed < LINE => {
                self.line[self.typed] = byte;
                self.typed += 1;
                echo(&[byte]);
            }
            _ => {}
        }
    }

    /// Hand the line over. What does not fit is lost, as on Linux.
    fn finish(&mut self, whole: bool) {
        let end = whole.then_some(b'\n');
        for byte in self.line[..self.typed].iter().copied().chain(end) {
            if self.length < READY {
                self.ready[self.length] = byte;
                self.length += 1;
            }
        }
        self.typed = 0;
    }

    /// No more input will come.
    pub fn end(&mut self) {
        self.finish(false);
        self.ended = true;
    }

    pub fn is_ready(&self) -> bool {
        self.length > 0 || self.ended
    }

    /// Read at most one line. `None` means there is nothing yet, and zero
    /// bytes mean the end of the input.
    pub fn take(&mut self, buffer: &mut [u8]) -> Option<usize> {
        if buffer.is_empty() {
            return Some(0);
        }
        if self.length == 0 {
            return core::mem::take(&mut self.ended).then_some(0);
        }
        let ready = &self.ready[..self.length];
        let line = ready.iter().position(|&byte| byte == b'\n');
        let count = line.map_or(self.length, |at| at + 1).min(buffer.len());
        buffer[..count].copy_from_slice(&ready[..count]);
        self.ready.copy_within(count..self.length, 0);
        self.length -= count;
        Some(count)
    }
}

#[cfg(test)]
#[test]
fn lines_can_be_corrected_and_arrive_one_at_a_time() {
    let mut terminal = Terminal::NEW;
    let shown = core::cell::RefCell::new(std::vec::Vec::new());
    let mut buffer = [0; 16];
    let feed = |terminal: &mut Terminal, bytes: &[u8]| {
        for &byte in bytes {
            terminal.feed(byte, |text| shown.borrow_mut().extend_from_slice(text));
        }
    };
    feed(&mut terminal, b"helo\x7flo");
    assert_eq!(terminal.take(&mut buffer), None, "not complete");
    feed(&mut terminal, b"\rxx\x15two\n");
    assert_eq!(terminal.take(&mut buffer[..3]), Some(3));
    assert_eq!(&buffer[..3], b"hel");
    assert_eq!(terminal.take(&mut buffer), Some(3));
    assert_eq!(&buffer[..3], b"lo\n");
    assert_eq!(terminal.take(&mut buffer), Some(4));
    assert_eq!(&buffer[..4], b"two\n");
    assert_eq!(terminal.take(&mut buffer), None);

    // The end of the input is seen once, and also ends a started line.
    feed(&mut terminal, b"\x7f\x04");
    assert!(terminal.is_ready());
    assert_eq!(terminal.take(&mut buffer), Some(0));
    assert_eq!(terminal.take(&mut buffer), None);
    feed(&mut terminal, b"end\x04");
    assert_eq!(terminal.take(&mut buffer), Some(3));
    assert_eq!(terminal.take(&mut buffer), None);
    assert_eq!(
        *shown.borrow(),
        b"helo\x08 \x08lo\nxx\x08 \x08\x08 \x08two\nend".as_slice()
    );

    // Too much input is dropped without harm.
    feed(&mut terminal, &[b'a'; 3 * READY]);
    feed(&mut terminal, b"\n\n\n\n\n");
    let mut total = 0;
    while let Some(count) = terminal.take(&mut buffer) {
        total += count;
    }
    assert_eq!(total, LINE + 5);
}
