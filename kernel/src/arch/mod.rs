//! Architecture support. Kest supports x86-64 only.

#[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
compile_error!("build kest-kernel with --target x86_64-unknown-none (use `cargo xtask build`)");

mod x86_64;

pub(crate) use x86_64::*;
