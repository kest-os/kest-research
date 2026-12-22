//! Input from a terminal, line by line.
//!
//! The console passes on what is typed. A Linux terminal shows it, lets the
//! user correct the line and hands it over when it is complete. A program
//! that does this by itself, like a shell, asks for every byte at once.

const LINE: usize = 1024;
const READY: usize = 4096;
const END_OF_INPUT: u8 = 4;
const BACKSPACE: u8 = 8;
const DELETE: u8 = 127;
const ERASE_LINE: u8 = 21;

/// The flags of a terminal's input, as `termios` numbers them.
const LINES: u32 = 2;
const ECHO: u32 = 8;

/// `struct termios` as the calls use it: four words of flags, a byte that is
/// zero, and which characters are special.
pub const ATTRIBUTES: usize = 36;

pub struct Terminal {
    /// Hand over whole lines, which the user can correct.
    lines: bool,
    /// Show what is typed.
    echo: bool,
    line: [u8; LINE],
    typed: usize,
    ready: [u8; READY],
    length: usize,
    /// The user ended the input. One read learns about it.
    ended: bool,
}

impl Terminal {
    pub const NEW: Self = Self {
        lines: true,
        echo: true,
        line: [0; LINE],
        typed: 0,
        ready: [0; READY],
        length: 0,
        ended: false,
    };

    pub fn attributes(&self) -> [u8; ATTRIBUTES] {
        // Carriage returns turn into new lines and back.
        const INPUT: u32 = 0x100;
        const OUTPUT: u32 = 5;
        const LINE: u32 = 0xbf;
        const OTHERS: u32 = 0x8a3b & !LINES & !ECHO;
        // Ctrl-C, none, what corrects a line, what ends the input, no time
        // limit, and that one byte is enough to end a read.
        const SPECIAL: [u8; 7] = [3, 0, DELETE, ERASE_LINE, END_OF_INPUT, 0, 1];
        let mut own = OTHERS;
        for (on, flag) in [(self.lines, LINES), (self.echo, ECHO)] {
            own |= if on { flag } else { 0 };
        }
        let mut attributes = [0; ATTRIBUTES];
        for (field, value) in [INPUT, OUTPUT, LINE, own].iter().enumerate() {
            attributes[field * 4..][..4].copy_from_slice(&value.to_le_bytes());
        }
        attributes[17..][..SPECIAL.len()].copy_from_slice(&SPECIAL);
        attributes
    }

    /// Change what can be changed. As POSIX has it, the rest stays without an
    /// error, and who needs to know asks for the attributes afterwards.
    pub fn set_attributes(&mut self, attributes: &[u8; ATTRIBUTES]) {
        let [.., a, b, c, d] = *attributes.first_chunk::<16>().expect("it is longer");
        let own = u32::from_le_bytes([a, b, c, d]);
        self.echo = own & ECHO != 0;
        let lines = own & LINES != 0;
        if self.lines && !lines {
            // Nobody will complete a line that has begun.
            self.finish(false);
        }
        self.lines = lines;
    }

    /// Forget what was typed and not read. If the input is over for good, the
    /// next read finds out again.
    pub fn discard(&mut self) {
        self.typed = 0;
        self.length = 0;
        self.ended = false;
    }

    /// Take one typed byte. `show` puts text on the terminal.
    pub fn feed(&mut self, byte: u8, mut show: impl FnMut(&[u8])) {
        const RUBOUT: &[u8] = b"\x08 \x08";
        let shown = self.echo;
        let mut echo = |text: &[u8]| {
            if shown {
                show(text);
            }
        };
        if !self.lines {
            let byte = if byte == b'\r' { b'\n' } else { byte };
            self.hand_over(byte);
            return echo(&[byte]);
        }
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

    /// What does not fit is lost, as on Linux.
    fn hand_over(&mut self, byte: u8) {
        if self.length < READY {
            self.ready[self.length] = byte;
            self.length += 1;
        }
    }

    /// Hand the line over.
    fn finish(&mut self, whole: bool) {
        for at in 0..core::mem::take(&mut self.typed) {
            self.hand_over(self.line[at]);
        }
        if whole {
            self.hand_over(b'\n');
        }
    }

    /// No more input will come.
    pub fn end(&mut self) {
        self.finish(false);
        self.ended = true;
    }

    pub fn is_ready(&self) -> bool {
        self.length > 0 || self.ended
    }

    /// Read at most one line, or all there is if lines do not matter. `None`
    /// means there is nothing yet, and zero bytes mean the end of the input.
    pub fn take(&mut self, buffer: &mut [u8]) -> Option<usize> {
        if buffer.is_empty() {
            return Some(0);
        }
        if self.length == 0 {
            return core::mem::take(&mut self.ended).then_some(0);
        }
        let ready = &self.ready[..self.length];
        let line = ready.iter().position(|&byte| self.lines && byte == b'\n');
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

#[cfg(test)]
#[test]
fn a_program_can_take_every_byte_at_once() {
    fn feed(terminal: &mut Terminal, bytes: &[u8]) -> std::vec::Vec<u8> {
        let mut shown = std::vec::Vec::new();
        for &byte in bytes {
            terminal.feed(byte, |text| shown.extend_from_slice(text));
        }
        shown
    }
    let set = |terminal: &mut Terminal, clear: u32| {
        let mut wanted = Terminal::NEW.attributes();
        wanted[12] &= !(clear as u8);
        terminal.set_attributes(&wanted);
        assert_eq!(terminal.attributes(), wanted);
    };
    let mut terminal = Terminal::NEW;
    let usual = terminal.attributes();
    // Linux has the same ones for a new terminal.
    assert_eq!(usual[12..16], 0x8a3b_u32.to_le_bytes());
    let mut buffer = [0; 16];

    // A started line arrives as it is.
    assert_eq!(feed(&mut terminal, b"ab"), b"ab");
    set(&mut terminal, LINES | ECHO);
    assert_eq!(terminal.take(&mut buffer), Some(2));
    assert_eq!(&buffer[..2], b"ab");
    assert_eq!(feed(&mut terminal, b"x\x7f\r\x04\x1b[A"), b"");
    assert_eq!(terminal.take(&mut buffer), Some(7));
    assert_eq!(&buffer[..7], b"x\x7f\n\x04\x1b[A");
    assert_eq!(terminal.take(&mut buffer), None);

    // One goes without the other.
    set(&mut terminal, LINES);
    assert_eq!(feed(&mut terminal, b"y\x7f"), b"y\x7f");
    terminal.discard();
    assert_eq!(terminal.take(&mut buffer), None);
    set(&mut terminal, ECHO);
    assert_eq!(feed(&mut terminal, b"secrex\x7ft\r"), b"");
    assert_eq!(terminal.take(&mut buffer), Some(7));
    assert_eq!(&buffer[..7], b"secret\n");

    // What cannot change stays, and is not hidden.
    terminal.set_attributes(&[0; ATTRIBUTES]);
    assert_eq!(terminal.attributes()[12..16], 0x8a31_u32.to_le_bytes());
    terminal.set_attributes(&usual);
    assert_eq!(feed(&mut terminal, b"z\x7f"), b"z\x08 \x08");
    feed(&mut terminal, b"\x04q");
    terminal.discard();
    assert!(
        !terminal.is_ready(),
        "the end of the input is forgotten too"
    );
    feed(&mut terminal, b"\n");
    assert_eq!(terminal.take(&mut buffer), Some(1));
}
