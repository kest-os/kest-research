# Kest research

This repository preserves the original Rust implementation of Kest for research. Active development continues in [kest-os/kest](https://github.com/kest-os/kest) on a FreeBSD base.

If you already have the Rust tree, check `git remote -v` before fetching. If `origin` still points to `kest-os/kest`, run `git remote set-url origin https://github.com/kest-os/kest-research.git` in the Rust checkout. Clone the FreeBSD project separately.

The [Rust system](docs/design.md) boots to a text shell on an x86-64 PC emulated by QEMU.

The shell, drivers and file store run as separate programs. You can stop a runaway job or restart the file store from the prompt.

Only use data you can afford to lose. Kest has never booted on physical hardware, and a faulty driver can overwrite any memory. See [what can go wrong](docs/architecture.md#known-gaps).

## Quick start

On x86-64 Linux, install Git, [rustup](https://rustup.rs) and the packages below. Use QEMU 7.2 or newer.

| Distribution | Packages |
| --- | --- |
| Debian, Ubuntu | `gcc binutils qemu-system-x86 ovmf curl tar xz-utils` |
| Fedora, Arch | `gcc binutils qemu-system-x86 edk2-ovmf curl tar xz` |

```sh
git clone https://github.com/kest-os/kest-research
cd kest-research
rustup toolchain install
cargo xtask run
```

The first run downloads [Limine](tools/xtask/src/limine.rs), which loads Kest. If the runner can't find the firmware, set `KEST_OVMF_CODE` to the UEFI image and `KEST_OVMF_VARS` to its variable template.

At `kest>`, type `crash`. The program tries to read an address it can't use. The shell reports a fault and gives you another prompt. Type `hello` and you should see `Hello from user space.`

### Save a note

Try saving a note with a Linux program. The `with` command gives it access to the programs loaded at boot, random numbers and the file store.

```text
with bundle,random,files linux notes-linux buy milk
restart files
with bundle,random,files linux notes-linux
```

The first command saves the note. The second restarts the file store. On a fresh disk the last command prints `1. buy milk`.

Type `help` for shell commands or `exit` to shut down. The note survives the next boot because QEMU keeps the disk in `target/kest/disk.raw`.

## What else works

- Run `spin &` and type `jobs`. Use `stop` followed by the job number to end it.
- Try `with inet ping 10.0.2.2` to reach QEMU's router. The simulated network has no route to the internet.
- Kest runs some [statically linked Linux programs](docs/architecture.md#linux-programs). You still need Linux to build Kest.

Run `cargo xtask test` to check your build. See [where the code is](docs/architecture.md#where-the-code-is) or [write a program](docs/testing.md#write-a-program).

## Contributing

This repository is a research reference. See [the active project](https://github.com/kest-os/kest) to contribute. Report [security issues](SECURITY.md) privately.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Kest by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
