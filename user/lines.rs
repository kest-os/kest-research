#![no_std]

extern "C" fn lines() -> u32 {
    // Keep the compiler from counting the embedded bytes at build time.
    let input = core::hint::black_box(include_bytes!(env!("KEST_INPUT")).as_slice());
    input.iter().filter(|&&byte| byte == b'\n').count() as u32
}

core::arch::global_asm!(
    ".global _start",
    "_start:",
    "call {lines}",
    "int 0x80",
    lines = sym lines,
);
