#![no_std]

const N: u32 = 10;

extern "C" fn fibonacci(n: u32) -> u32 {
    let (mut a, mut b) = (0u32, 1u32);
    for _ in 0..n {
        (a, b) = (b, a.wrapping_add(b));
    }
    a
}

// Pass N here so the compiler cannot fold the loop into a constant.
// CALL pushes the return address Rust expects on Kest's 16-byte aligned
// stack. The result in EAX is already in place for Kest.
core::arch::global_asm!(
    ".global _start",
    "_start:",
    "mov edi, {n}",
    "call {fibonacci}",
    "int 0x80",
    n = const N,
    fibonacci = sym fibonacci,
);
