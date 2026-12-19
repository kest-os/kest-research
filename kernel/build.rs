//! Passes the linker script and layout flags to the kernel image only.

use std::env;
use std::path::Path;

fn main() {
    if env::var("TARGET").as_deref() != Ok("x86_64-unknown-none") {
        return;
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/arch/x86_64/kernel.ld");
    println!("cargo::rerun-if-changed={}", script.display());
    println!(
        "cargo::rustc-link-arg-bin=kest-kernel=-T{}",
        script.display()
    );
    println!("cargo::rustc-link-arg-bin=kest-kernel=-zmax-page-size=4096");
    println!("cargo::rustc-link-arg-bin=kest-kernel=--build-id=fast");
}
