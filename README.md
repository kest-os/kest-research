# Kest

[![CI](https://github.com/kest-os/kest/actions/workflows/ci.yml/badge.svg)](https://github.com/kest-os/kest/actions/workflows/ci.yml)

Kest is an operating system written from scratch in Rust. It is built on three ideas: authority is always explicit, components are isolated from each other by default, and every claim the system makes about itself can be checked.

Today Kest is a kernel for one emulated machine. It boots, takes ownership of physical memory, switches to its own page tables, reports what it found and halts. There is no user mode.

## Quick start

You need x86-64 Linux with [rustup](https://rustup.rs), a C linker, QEMU, UEFI firmware, `curl` and `tar`.

| Distribution | Packages |
| --- | --- |
| Debian, Ubuntu | `gcc qemu-system-x86 ovmf curl xz-utils` |
| Fedora | `gcc qemu-system-x86 edk2-ovmf curl xz` |
| Arch | `gcc qemu-system-x86 edk2-ovmf curl xz` |

```sh
git clone https://github.com/kest-os/kest && cd kest
rustup toolchain install   # the compiler pinned in rust-toolchain.toml
cargo xtask run            # build the kernel and boot it in QEMU
cargo xtask test           # run every check
```

`cargo xtask run` prints what the kernel writes to its serial port:

```text
kest: boot
kest: bundle bytes=17 crc32=2a2504d9
kest: memory managed=53024 allocated=8 reserved=10923 extents=10
kest: halt
```

The first boot downloads the Limine loader, pinned by SHA-256, into `~/.cache/kest`. Nothing else is ever fetched: Kest has no third-party crates.

If the runner cannot find UEFI firmware, set `KEST_OVMF_CODE` and `KEST_OVMF_VARS` to the firmware image and its variable template.

## How it is built

The kernel is two crates, split by one rule: **decide in safe code, act in unsafe code.**

- [`kest-kernel-core`](kernel/core) makes every decision as a pure calculation: whether the loader's handoff is valid, which physical frames are usable and what each page-table entry must hold. It forbids `unsafe` and runs its tests on the host.
- [`kest-kernel`](kernel) is the image. It carries those decisions out on the machine and holds all `unsafe` code.

[`cargo xtask`](tools/xtask) is the only developer interface, locally and in CI. One command checks formatting and lints, runs host tests and boots every QEMU scenario, including faults the kernel must stop. The runner reads the halted machine's registers, page tables and bundle through QEMU, then confirms that a second checkout builds byte-identical images.

## Documentation

- [Architecture](docs/architecture.md): how the kernel works.
- [Design](docs/design.md): the principles Kest is built to.
- [Engineering guide](AGENTS.md): the rules every change follows, and how to test, build and debug.

## Contributing

Read the [engineering guide](AGENTS.md), then [CONTRIBUTING.md](CONTRIBUTING.md). Security problems go through [SECURITY.md](SECURITY.md).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Kest by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
