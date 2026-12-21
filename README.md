# Kest

[![CI](https://github.com/kest-os/kest/actions/workflows/ci.yml/badge.svg)](https://github.com/kest-os/kest/actions/workflows/ci.yml)

Kest is an experimental x86-64 operating system written from scratch in Rust. It aims to be a general-purpose alternative to Linux. Its [microkernel design](docs/design.md) keeps authority, resource ownership and recovery explicit so applications, services and drivers can evolve independently.

Kest runs [trusted programs](docs/design.md#what-is-trusted) in user mode on one [reference machine](docs/architecture.md#the-reference-machine) in QEMU. When a program exits, faults or runs out of time, Kest reports what happened and reclaims its memory before the next launch.

## Quick start

Use x86-64 Linux with Git and [rustup](https://rustup.rs). Install the packages for your distribution with [QEMU 7.2 or newer](docs/testing.md#run-the-suite).

| Distribution | Packages |
| --- | --- |
| Debian, Ubuntu | `gcc binutils qemu-system-x86 ovmf curl tar xz-utils` |
| Fedora, Arch | `gcc binutils qemu-system-x86 edk2-ovmf curl tar xz` |

Build the [assembly](user/return-42.s) and [Rust](user/fibonacci.rs) examples and run them in one boot.

```sh
git clone https://github.com/kest-os/kest
cd kest
rustup toolchain install
cargo xtask build
cargo xtask run prompt target/kest/return-42.kex target/kest/fibonacci.kex
```

At `kest>`, type `2` and press Enter. The Rust program returns 55. Then type `1` and press Enter. The assembly program returns 42. The runner verifies both commands and reports that Kest reclaimed all private frames. The [prompt](docs/architecture.md#interactive-prompt) times out after 30 seconds without input.

The first boot downloads [Limine](tools/xtask/src/limine.rs). The runner verifies its checksum on every use. If it cannot find UEFI firmware, set `KEST_OVMF_CODE` and `KEST_OVMF_VARS` to the firmware image and its variable template.

Run `cargo xtask test` for the kernel and runner, then [check the counters](docs/testing.md#compare-the-counters-with-wc). The [testing guide](docs/testing.md) covers QEMU compatibility, individual scenarios and [writing a Rust command](docs/testing.md#write-a-rust-command). Run `cargo xtask` to list all commands.

## How Kest works

Kest has three crates and no third-party dependencies in Cargo.

- [Core](kernel/core) validates the loader's handoff, tracks frame ownership and plans mappings. It forbids `unsafe`.
- The [kernel image](kernel/src) applies those decisions on the machine and checks the result.
- The [runner](tools/xtask) builds [both images](docs/architecture.md#what-each-image-runs) and independently inspects registers, page tables and memory in QEMU.

Read the [architecture](docs/architecture.md) to follow a boot or the [engineering guide](AGENTS.md) to build, test and debug.

## Contributing

Read the [contributing guide](CONTRIBUTING.md) before proposing a change. Report [security issues](SECURITY.md) privately.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Kest by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
