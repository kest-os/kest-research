//! Polled 16550 UART serial driver at COM1.
//!
//! Every kernel output is one [`Record`]: a single line with a fixed poll
//! budget. If the port stops accepting bytes, the kernel halts instead of
//! hanging or re-entering the fatal path. The boot CPU owns the port alone
//! with maskable interrupts disabled.

use super::{halt, timer};
use core::arch::asm;

const COM1: u16 = 0x3f8;

// Register offsets from the port base.
pub(crate) const DATA: u16 = 0;
/// Low baud-rate divisor byte when the divisor latch bit is set.
const DIVISOR_LOW: u16 = 0;
/// Interrupt enables, or the high divisor byte while the latch is open.
const INTERRUPTS: u16 = 1;
const FIFO_CONTROL: u16 = 2;
const LINE_CONTROL: u16 = 3;
const MODEM_CONTROL: u16 = 4;
pub(crate) const LINE_STATUS: u16 = 5;

/// Eight data bits, no parity, one stop bit.
const FRAME_8N1: u8 = 0x03;
/// Opens the divisor latch.
const DIVISOR_LATCH: u8 = 0x80;
/// Divisor one: 115200 baud.
const DIVISOR: u8 = 1;
/// Enable and clear both hardware FIFOs (transmit and receive queues).
const FIFOS_ON_AND_CLEAR: u8 = 0x07;
/// Assert data-terminal-ready and request-to-send, with loopback off.
const READY: u8 = 0x03;

// Line status bits.
const CAN_ACCEPT_BYTE: u8 = 1 << 5;
const ALL_BYTES_SENT: u8 = 1 << 6;
/// Value read from an unpopulated I/O port (floating bus).
const NO_DEVICE: u8 = 0xff;

/// How many status polls one record may spend in total.
const POLLS: usize = 65_536;

fn write(register: u16, byte: u8) {
    // SAFETY: Every caller names one of the COM1 registers above. At CPL 0
    // a byte write there affects only the serial port, with no memory or
    // stack access.
    unsafe {
        asm!("out dx, al", in("dx") COM1 + register, in("al") byte,
            options(nomem, nostack, preserves_flags));
    }
}

pub(crate) fn read(register: u16) -> u8 {
    assert!(matches!(register, DATA | LINE_STATUS));
    let byte;
    // SAFETY: COM1 belongs to Kest and the divisor latch is closed. IN writes AL
    // only and neither accesses memory nor changes flags.
    unsafe {
        asm!("in al, dx", in("dx") COM1 + register, out("al") byte,
            options(nomem, nostack, preserves_flags));
    }
    byte
}

pub(crate) fn init() {
    // Close the divisor latch first so the next write disables interrupts
    // instead of changing the baud divisor.
    write(LINE_CONTROL, FRAME_8N1);
    write(INTERRUPTS, 0);
    write(LINE_CONTROL, FRAME_8N1 | DIVISOR_LATCH);
    write(DIVISOR_LOW, DIVISOR);
    write(INTERRUPTS, 0);
    write(LINE_CONTROL, FRAME_8N1);
    write(FIFO_CONTROL, FIFOS_ON_AND_CLEAR);
    write(MODEM_CONTROL, READY);
}

/// Write one complete record.
pub(crate) fn line(bytes: &[u8]) {
    let mut line = record();
    line.bytes(bytes);
    line.finish();
}

pub(crate) fn record() -> Record {
    Record { remaining: POLLS }
}

/// One record in progress. A single poll budget covers every field, the
/// line ending and the final drain.
#[must_use = "a record is only complete once it is finished"]
pub(crate) struct Record {
    remaining: usize,
}

// Keep one copy of each routine. At call sites with known field lengths
// the compiler can otherwise unroll the output loops for every record.
impl Record {
    #[inline(never)]
    fn wait(&mut self, ready: u8) {
        while self.remaining > 0 {
            self.remaining -= 1;
            let state = read(LINE_STATUS);
            if state == NO_DEVICE {
                break; // A missing port reads all ones, with ready bits set.
            }
            if state & ready != 0 {
                return;
            }
            core::hint::spin_loop();
        }
        // A failing serial port cannot be reported through itself.
        halt()
    }

    #[inline(never)]
    pub(crate) fn bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.wait(CAN_ACCEPT_BYTE);
            write(DATA, byte);
        }
    }

    /// Lowercase hexadecimal, two digits per byte, in the order given.
    #[inline(never)]
    pub(crate) fn hex(&mut self, bytes: &[u8]) {
        const DIGITS: &[u8] = b"0123456789abcdef";
        for &byte in bytes {
            self.bytes(&[
                DIGITS[usize::from(byte >> 4)],
                DIGITS[usize::from(byte & 15)],
            ]);
        }
    }

    #[inline(never)]
    pub(crate) fn decimal(&mut self, mut value: u64) {
        let mut digits = [0; u64::MAX.ilog10() as usize + 1];
        let mut start = digits.len();
        while start > 0 {
            start -= 1;
            digits[start] = b'0' + (value % 10) as u8;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        self.bytes(&digits[start..]);
    }

    #[inline(never)]
    pub(crate) fn finish(mut self) {
        self.bytes(b"\r\n");
        self.wait(ALL_BYTES_SENT);
    }
}

// Idle on the only CPU with delivery masked. No other program is
// runnable during the wait. Each interval uses a fresh PIT countdown.
pub(crate) fn receive<const N: usize>(intervals: usize) -> Result<Option<[u8; N]>, &'static str> {
    const DATA_READY: u8 = 1;
    // Overrun, parity, framing or break.
    const INPUT_ERRORS: u8 = 0x1e;
    const POLLS_PER_INTERVAL: usize = 1_000_000;
    let mut bytes = [0; N];
    let mut dest = bytes.iter_mut();
    for _ in 0..intervals {
        timer::arm();
        assert_eq!(timer::retire(), 0);
        for poll in 0..POLLS_PER_INTERVAL {
            // Multi-byte frames share one deadline. Check in batches to
            // drain the FIFO and bound the volume of PIT observations.
            if (N == 1 || poll % 128 == 0) && timer::remaining() == 0 {
                break;
            }
            let status = read(LINE_STATUS);
            if status & INPUT_ERRORS != 0 {
                return Err("serial input failed");
            }
            if status & DATA_READY != 0 {
                *dest.next().unwrap() = read(DATA);
                if dest.len() == 0 {
                    return Ok(Some(bytes));
                }
            }
            core::hint::spin_loop();
        }
        if timer::remaining() != 0 {
            return Err("idle timer failed");
        }
    }
    Ok(None)
}
