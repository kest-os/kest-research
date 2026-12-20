//! Which isolated check or fault the host asked for.
//!
//! The host passes the name through QEMU's firmware configuration device
//! under `opt/kest/check` or `opt/kest/fault`, so selecting a test changes
//! neither the image nor the bundle nor the loader's configuration.

use core::arch::asm;
use core::array::from_fn;

pub(super) const MAX_NAME: usize = 48;

const SELECTOR_PORT: u16 = 0x510;
const DATA_PORT: u16 = 0x511;
const SIGNATURE: u16 = 0x0000;
const DIRECTORY: u16 = 0x0019;
/// More files than QEMU ever lists, so a corrupt count cannot stall boot.
const MAX_FILES: u32 = 256;

fn select(item: u16) {
    // SAFETY: At CPL 0 a word write to the selector port only changes which
    // item the device returns next. It touches no memory.
    unsafe {
        asm!("out dx, ax", in("dx") SELECTOR_PORT, in("ax") item,
            options(nomem, nostack, preserves_flags));
    }
}

fn read() -> u8 {
    let byte;
    // SAFETY: A byte read from the data port returns the next byte of the
    // selected item, or all ones where no such device exists.
    unsafe {
        asm!("in al, dx", in("dx") DATA_PORT, out("al") byte,
            options(nomem, nostack, preserves_flags));
    }
    byte
}

pub(super) enum Test<'a> {
    Check(&'a [u8]),
    Fault(&'a [u8]),
}

/// Copy the requested test name into `buffer`, if the host supplied one.
pub(super) fn requested(buffer: &mut [u8; MAX_NAME]) -> Option<Test<'_>> {
    select(SIGNATURE);
    if from_fn::<u8, 4, _>(|_| read()) != *b"QEMU" {
        return None;
    }
    select(DIRECTORY);
    let count = u32::from_be_bytes(from_fn(|_| read()));
    for _ in 0..count.min(MAX_FILES) {
        let size = u32::from_be_bytes(from_fn(|_| read()));
        let key = u16::from_be_bytes(from_fn(|_| read()));
        let _reserved: [u8; 2] = from_fn(|_| read());
        let name: [u8; 56] = from_fn(|_| read());
        let Some(end) = name.iter().position(|&b| b == 0) else {
            continue;
        };
        let test = match &name[..end] {
            b"opt/kest/check" => Test::Check,
            b"opt/kest/fault" => Test::Fault,
            _ => continue,
        };
        // An overlong name is cut short and then matches no test.
        let length = (size as usize).min(MAX_NAME);
        select(key);
        for byte in &mut buffer[..length] {
            *byte = read();
        }
        return Some(test(&buffer[..length]));
    }
    None
}
