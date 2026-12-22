//! Reads an address that it was never given.
#![no_std]
#![no_main]

kest::main!(main);

fn main() -> u64 {
    let address = core::ptr::without_provenance::<u64>(0xdead_0000);
    // SAFETY: Nothing is mapped there, so the kernel ends this program
    // before the read returns.
    unsafe { address.read_volatile() }
}
