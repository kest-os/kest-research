# Kest

[![CI](https://github.com/kest-os/kest/actions/workflows/ci.yml/badge.svg)](https://github.com/kest-os/kest/actions/workflows/ci.yml)

Kest is an experimental x86-64 operating system written from scratch in Rust. Its [design](docs/design.md) centres on explicit authority, resource ownership and recovery from failure.

The kernel boots on one [reference machine](docs/architecture.md#the-reference-machine) in QEMU. It takes ownership of physical memory and switches to its own stack and page tables. It can run one [selected program](docs/architecture.md#programs) in user mode, report its exit, fault or [forced stop](docs/architecture.md#forced-stops) and reclaim its memory before halting.

## Quick start

Use x86-64 Linux with Git and [rustup](https://rustup.rs). The runner needs `cc` to assemble and link the example, QEMU, UEFI firmware, `curl` and `tar` with xz support.

| Distribution | Packages |
| --- | --- |
| Debian, Ubuntu | `gcc qemu-system-x86 ovmf curl tar xz-utils` |
| Fedora, Arch | `gcc qemu-system-x86 edk2-ovmf curl tar xz` |

```sh
git clone https://github.com/kest-os/kest
cd kest
rustup toolchain install
cargo xtask run
cargo xtask run example
cargo xtask run recovery
cargo xtask test
```

A successful `cargo xtask run` prints the bundle checksum and memory counts, then `kest: halt`. The first boot downloads [Limine](tools/xtask/src/limine.rs). The runner verifies its checksum on every use. If it cannot find UEFI firmware, set `KEST_OVMF_CODE` and `KEST_OVMF_VARS` to the firmware image and its variable template.

`cargo xtask build` shows each image's memory use and prints checksums to standard output. The total rounds each segment up to a 4 KiB page boundary and includes zero-filled data and stack guards.

The build also writes the [example program](user/return-42.s) to `target/kest/return-42.kex`. Its [linker script](user/kex.ld) adds the [program header](docs/architecture.md#programs). Run `cargo xtask run example` to boot the example, see its result (`42`) and see how much memory Kest reclaimed before halting. A normal `cargo xtask run` loads the data bundle.

Run `cargo xtask test guest program` to see why each program stopped and how many private frames it still holds. Faults include the instruction address and CPU vector. The [memory limit check](docs/architecture.md#programs) shows a launch refused before it claimed any frames. The runner also checks malformed files. If it cannot verify a program’s result or reclamation, the scenario fails and reports the remaining count as unknown.

Run `cargo xtask run recovery` to see [forced recovery](docs/architecture.md#forced-stops) in one QEMU boot. The test image stops an infinite loop, reclaims its six frames and runs the example. The runner verifies both launches before printing the summary.

`cargo xtask test` runs static checks, host tests and QEMU scenarios. It also rebuilds both images and the example in a second directory and compares them byte for byte.

## How Kest works

Kest has three crates and no third-party dependencies in Cargo.

- [Core](kernel/core) validates the loader's handoff, tracks frame ownership and plans mappings. It forbids `unsafe`.
- The [kernel image](kernel/src) applies those decisions on the machine and checks the result.
- The [runner](tools/xtask) builds both images and independently inspects registers, page tables and memory in QEMU.

Read the [architecture](docs/architecture.md) to follow a boot or the [engineering guide](AGENTS.md) to build, test and debug.

## Contributing

Read the [contributing guide](CONTRIBUTING.md) before proposing a change. Report [security issues](SECURITY.md) privately.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Kest by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
