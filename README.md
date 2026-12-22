# Kest

[![CI](https://github.com/kest-os/kest/actions/workflows/ci.yml/badge.svg)](https://github.com/kest-os/kest/actions/workflows/ci.yml)

Kest is an experimental x86-64 operating system written from scratch in Rust. It aims to be a general-purpose alternative to Linux. Its [microkernel design](docs/design.md) keeps authority, resource ownership and recovery explicit so applications, services and drivers can evolve independently.

The kernel knows six kinds of objects and nothing about any particular program. The shell, the serial driver and the program that starts them are ordinary programs. When one crashes or runs away, Kest stops it, takes back everything it held and carries on.

## Quick start

Use x86-64 Linux with Git and [rustup](https://rustup.rs). Install the packages for your distribution with QEMU 7.2 or newer.

| Distribution | Packages |
| --- | --- |
| Debian, Ubuntu | `gcc binutils qemu-system-x86 ovmf curl tar xz-utils` |
| Fedora, Arch | `gcc binutils qemu-system-x86 edk2-ovmf curl tar xz` |

```sh
git clone https://github.com/kest-os/kest
cd kest
rustup toolchain install
cargo xtask run
```

Your terminal becomes the console. Try these at the prompt.

| Type | What happens |
| --- | --- |
| `hello` | A program prints a line and ends. |
| `crash` | A program reads memory it was never given. Only that program ends. |
| `spin`, then Ctrl-C | A program that never yields is stopped anyway. |
| `spin`, then Ctrl-\ and Ctrl-C | The console driver itself ends. Another one takes over, and Ctrl-C still works. |
| `restart random` | The driver for random numbers is replaced while the system runs. |
| `greedy` | A program takes all the memory it can get. Its budget runs out and nobody else notices. |
| `lines < sample` | A program counts the lines, words and bytes of the one file it was handed. |
| `with bundle,random linux hello-linux` | An unmodified [Linux program](docs/architecture.md#linux-programs) asks for your name. |
| `with bundle,random,files linux notes-linux buy milk` | Another one writes to a file. Leave out the text to read it back, also after the next start. |
| `exit` | The machine stops and reports that every frame and object was given back. |

Add `--kvm` to run on your own CPU instead of an emulated one. The first boot downloads [Limine](tools/xtask/src/limine.rs) and verifies its checksum on every use. If the runner cannot find UEFI firmware, set `KEST_OVMF_CODE` and `KEST_OVMF_VARS` to the firmware image and its variable template.

Run `cargo xtask test` for the whole suite and `cargo xtask` for all commands. The [testing guide](docs/testing.md) shows how to [write a program](docs/testing.md#write-a-program).

## How it fits together

Kest has no third-party dependencies in Cargo.

- [abi](abi) defines the calls between programs and the kernel.
- [kernel/core](kernel/core) makes every kernel decision in safe code. It runs on the host against a [simulated machine](kernel/core/src/kernel/tests/machine.rs) with several CPUs.
- [kernel](kernel/src) carries those decisions out on the real machine.
- [user](user) holds the [runtime library](user/kest/src/lib.rs), the [first program](user/init/src/main.rs), the [shell](user/shell/src/main.rs), the drivers and [services](docs/architecture.md#contracts), the [server for Linux programs](docs/architecture.md#linux-programs) and small programs to try.
- [linux](linux) holds programs for Linux that Kest runs unchanged, and [names others](linux/foreign.txt) that only the tests download.
- [tools/xtask](tools/xtask) builds everything, boots it in QEMU and checks the result.

Read the [architecture](docs/architecture.md) to follow a boot or the [engineering guide](AGENTS.md) to build, test and debug.

## Contributing

Read the [contributing guide](CONTRIBUTING.md) before proposing a change. Report [security issues](SECURITY.md) privately.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Kest by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
