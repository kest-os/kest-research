# Kest

[![CI](https://github.com/kest-os/kest/actions/workflows/ci.yml/badge.svg)](https://github.com/kest-os/kest/actions/workflows/ci.yml)

Kest is an experimental operating system written from scratch in Rust. It aims to be a [general-purpose alternative to Linux](docs/design.md) that is small enough for one person to read.

The kernel only hands out memory, CPU time and access to devices. Drivers, the file store and the shell run as isolated user-space processes, like the programs you start. Each can use only what it has been given, so one that crashes does not damage the others. Most drivers and services can be restarted without a reboot, and Kest does so by itself when they crash.

## What works

- A shell in your terminal starts programs, several at once if you like. Each gets a limited share of memory and CPU time, and you can stop it whatever it is doing. The others go on.
- Files and directories are kept on a disk. Whatever was synced before a crash is still there after it.
- There are drivers for NVMe disks and for the virtual disks, network cards and random number devices of QEMU.
- Some Linux programs run unmodified, such as the shell of BusyBox. They must be built for x86-64 and need no shared libraries.

## What does not work yet

- Kest only runs in QEMU. It has never booted on a physical machine.
- The only way to use it is a text console. There are no graphics.
- TCP/IP has only begun. Programs can ping other machines, exchange UDP datagrams with them and open TCP connections to them. `lookup` finds the address of a name, and `get` prints a web page. But programs cannot accept connections. There is no encryption, so most web sites are out of reach, and `cargo xtask run` simulates a network that does not lead to the internet.
- The file store holds at most 1,024 files and directories.
- You need Linux to build Kest, because the Rust compiler does not run on Kest.
- A driver can make its device write to any memory, so a faulty driver can still damage everything.

The [known gaps](docs/architecture.md#known-gaps) say more. Nobody has reviewed the security of Kest independently, so do not keep anything on it that you cannot lose.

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

Your terminal is now connected to Kest. Try these at the prompt.

| Type | What happens |
| --- | --- |
| `hello` | A program prints a line and ends. |
| `crash` | A program reads memory it was never given. Only that program ends. |
| `spin`, then Ctrl-C | A program runs in an endless loop until you stop it. |
| `spin`, then Ctrl-\ and Ctrl-C | Ctrl-\ ends the console driver. Kest starts it again, so Ctrl-C still works. |
| `spin &`, then `jobs` | A program runs in the background, and `jobs` shows its number. Type `stop` and this number to stop it. |
| `restart random` | The driver for random numbers is stopped and started again. |
| `greedy` | A program takes all the memory it can get. That is half of what the shell has left, so the shell and the services keep running. |
| `lines < sample` | A program counts the lines, words and bytes of `sample`. It can read no other file. |
| `with bundle,random linux hello-linux` | A [Linux program](docs/architecture.md#linux-programs) asks for your name. |
| `with bundle,random,files linux notes-linux buy milk` | A Linux program adds a line to a file. Run it without `buy milk` to see all lines, even after the next boot. |
| `with inet ping 10.0.2.2` | Kest pings the router of the network that QEMU simulates, and says how long each answer took. |
| `exit` | Kest stops. The last lines show that all memory was given back: `held frames=0 objects=0`. |

A program can only use the console unless the command line gives it more. `with` does that: `bundle` stands for the files that were loaded with the kernel, `random` for the driver for random numbers, `files` for the file store and `inet` for the network. With `files=home` instead of `files`, the program only gets the directory `home` and takes it for the whole store.

Type `cargo xtask run --kvm` to run on your own CPU, which is faster than emulating one. The first boot downloads the loader [Limine](tools/xtask/src/limine.rs), and every boot verifies its checksum. If the runner cannot find UEFI firmware, set `KEST_OVMF_CODE` and `KEST_OVMF_VARS` to the firmware image and its variable template.

`cargo xtask test` runs all tests, and `cargo xtask` lists the other commands. The [testing guide](docs/testing.md) shows how to [write a program](docs/testing.md#write-a-program). The [architecture](docs/architecture.md) explains how Kest works and [where to find what](docs/architecture.md#where-the-code-is).

## Contributing

Read the [contributing guide](CONTRIBUTING.md) before proposing a change. Report [security issues](SECURITY.md) privately.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Kest by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
