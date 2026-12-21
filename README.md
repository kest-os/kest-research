# Kest

[![CI](https://github.com/kest-os/kest/actions/workflows/ci.yml/badge.svg)](https://github.com/kest-os/kest/actions/workflows/ci.yml)

Kest is an experimental x86-64 operating system written from scratch in Rust. Its [microkernel design](docs/design.md) centres on explicit authority, resource ownership and recovery from failure.

The kernel boots on one [reference machine](docs/architecture.md#the-reference-machine) in QEMU. It takes ownership of physical memory and switches to its own stack and page tables. It can run a [single program](docs/architecture.md#programs) or a [command session](docs/architecture.md#interactive-prompt) in user mode. It reports each exit, fault or [forced stop](docs/architecture.md#forced-stops) and reclaims the program's memory.

## Quick start

Use x86-64 Linux with Git and [rustup](https://rustup.rs). The runner needs `cc` to assemble and link the examples, GNU `addr2line` and `readelf` to [locate faults](docs/architecture.md#fatal-reports), QEMU with the [VirtIO monitor commands](https://www.qemu.org/docs/master/interop/qemu-qmp-ref.html#virtio) (7.2 or newer), UEFI firmware, `curl` and `tar` with xz support.

| Distribution | Packages |
| --- | --- |
| Debian, Ubuntu | `gcc binutils qemu-system-x86 ovmf curl tar xz-utils` |
| Fedora, Arch | `gcc binutils qemu-system-x86 edk2-ovmf curl tar xz` |

For QEMU 11.1, use 11.1.4 or later in that series, or a package with the [VirtIO status fix](https://qemu.googlesource.com/qemu/+/b501f21312d88ce8bfce08d91e9b3206cefec0a7). Without it, QEMU can exit when the [storage scenarios](docs/architecture.md#reading-a-sector) ask for `x-query-virtio-status`. Run `cargo xtask test guest program-storage` to check your installation.

```sh
git clone https://github.com/kest-os/kest
cd kest
rustup toolchain install
cargo xtask run
cargo xtask run example
cargo xtask run rust
cargo xtask run recovery
cargo xtask test
```

`cargo xtask run` prints the original records through `kest: halt`. Once the runner [checks the counts](docs/architecture.md#records), it shows free, in-use and reserved memory in frames and KiB.

The first boot downloads [Limine](tools/xtask/src/limine.rs). The runner verifies its checksum on every use. If it cannot find UEFI firmware, set `KEST_OVMF_CODE` and `KEST_OVMF_VARS` to the firmware image and its variable template.

`cargo xtask build` shows each image's memory use and prints checksums to standard output. The total rounds each segment up to a 4 KiB page boundary and includes zero-filled data and stack guards.

The build also writes two programs to `target/kest/`. Both use the same [linker script](user/kex.ld) and [program header](docs/architecture.md#programs). Each command rebuilds the selected program, boots it in QEMU and reports its result and how much memory Kest reclaimed. A plain `cargo xtask run` loads the data bundle.

| Command | Program | Result |
| --- | --- | --- |
| `cargo xtask run example` | [Assembly](user/return-42.s) → `return-42.kex` | 42 |
| `cargo xtask run rust` | [Rust](user/fibonacci.rs) → `fibonacci.kex` | Fibonacci(10) = 55 |

Run a trusted [KEX1 program](docs/architecture.md#programs) you built yourself with `cargo xtask run program FILE`. For example, after `cargo xtask build`, run `cargo xtask run program target/kest/fibonacci.kex`. The regular image runs the supplied bytes with no grants. The runner reports the exit value, fault or deadline and checks that all six private frames were returned. A successful command means the runner verified the outcome, including a fault or deadline. Logs are in `target/kest/guests/run-program/`.

Try changing `N` in [the Rust example](user/fibonacci.rs) to `11` and running `cargo xtask run rust` again. The result should be `89`. Restore `N` to `10` before running the suite. The `program-rust` scenario checks for `55` in both QEMU's CPU trace and the kernel's exit record.

Run `cargo xtask test guest program` to see why each program stopped and how many private frames it still holds. Faults include the instruction address and CPU vector. The [memory limit check](docs/architecture.md#programs) shows a launch refused before it claimed any frames. The runner also checks malformed files. If it cannot verify a program’s result or reclamation, the scenario fails and reports the remaining count as unknown.

To run both examples in [one boot](docs/architecture.md#interactive-prompt), build them and choose their order at the prompt.

```sh
cargo xtask build
cargo xtask run prompt target/kest/return-42.kex target/kest/fibonacci.kex
```

Type `2` and press Enter to get 55, then `1` to get 42. Supply two or three trusted KEX1 files. Each adds one command to the session. You can repeat a choice. Each byte except a line ending counts as a command, including an unknown one. The prompt times out after 30 seconds without input.

Add `--input FILE` immediately after a program to grant that choice a [read-only snapshot](docs/architecture.md#command-input). For example, `cargo xtask run prompt A --input X A --input Y` runs the same program on X or Y by number. Programs, snapshots and headers together must fit in 4096 bytes.

With no files, `cargo xtask run prompt` runs the test image. Type `f` to see a fault, then `r` to return 42.

Run [`user/test-lines.sh`](user/test-lines.sh) to compare the [line counter](user/lines.rs) with `wc -l`, or [`user/test-words.sh`](user/test-words.sh) to compare the [word counter](user/words.rs) with `LC_ALL=C wc -w`. Both use the same [input loop](user/count.rs). The word counter splits on space and bytes `0x09` through `0x0d`. The boundary test sets `POSIXLY_CORRECT=1` for `wc` so GNU versions agree on byte `0xa0`.

Each script builds its counter once. After a fault in the same boot, the counter reads the [Rust sample](user/fibonacci.rs) and the [C sample](user/search/tree/t/a.c) through separate grants. The C sample ends without a newline, so its final word counts and its final line does not. A second boot checks a read boundary, an empty input and a denied read.

Run `cargo xtask test guest program-service` to see one [user-mode client read from another program](docs/architecture.md#reading-from-a-service). Three boots use the same client and different 64-byte inputs. The client counts 17, 29 and 0 newline bytes. An unrelated program runs while the client waits.

Run `cargo xtask test guest program-storage` to read [the same inputs from a read-only VirtIO disk](docs/architecture.md#reading-a-sector). The runner checks the sector, the unchanged client's answer and the frames returned after reset. It also tries an absent disk, a short disk and a stopped provider.

Run `cargo xtask test guest program-search` to [search a small project](docs/architecture.md#project-search) in user mode. The runner checks the selected paths, diagnostics and exit status, including a denied read followed by a match.

To compare the native program with [sbase grep](https://dl.suckless.org/sbase/) on Linux and its [source port](docs/architecture.md#search-comparison) on Kest, install `make` and use these commands. The optional comparison needs a writable temporary directory that permits running programs.

```sh
mkdir -p target
curl -fL https://dl.suckless.org/sbase/sbase-0.1.tar.gz -o target/sbase-0.1.tar.gz
cargo xtask search target/sbase-0.1.tar.gz
```

Run `cargo xtask test guest program-service-recovery` to see [a service fault partway through a read](docs/architecture.md#recovering-a-read). The waiting client gets an error, an unrelated client finishes and the replacement counts 29 newlines despite a delayed fragment and a duplicate reply.

Run `cargo xtask test guest program-service-workloads` to check [limits across client restarts](docs/architecture.md#workload-limits). The service still holds a read for a stopped client. Its replacement gets `busy` while another workload finishes. After the service gives up the old read, the replacement can ask again.

Run `cargo xtask run recovery` to see [forced recovery](docs/architecture.md#forced-stops) in one QEMU boot. The test image stops an infinite loop, reclaims its six frames and runs the assembly example. The runner verifies both launches before printing the summary.

Run `cargo xtask test guest program-resident` to keep [two programs in memory](docs/architecture.md#two-resident-programs) at once. The test image runs them to completion in both orders. The runner verifies that the first exit frees only its six frames and the second frees the remaining six.

Run `cargo xtask test guest program-switch` to see [two counters take turns on one CPU](docs/architecture.md#two-resident-programs). The runner checks that each resumes where it paused and keeps counting with its own state.

Run `cargo xtask test guest program-survives` to see a program finish a calculation after its peer crashes or runs out of time. The runner checks that it resumes with its partial sum and returns 42,500,000 on its last turn.

Run `cargo xtask test guest program-output` to see the same code run with and without an [output grant](docs/architecture.md#program-output). The runner checks each write and verifies that repeated requests leave the deadline in force.

Run `cargo xtask run test-image` to watch each check in one boot. The runner verifies the records and inspects memory at halt. A failed check or inspection makes the command fail even if the kernel halted cleanly.

`cargo xtask test` runs static checks, host tests and QEMU scenarios. It also rebuilds both images, both examples and the native search program in a second directory and compares them byte for byte.

Run `cargo xtask frames` to [compare frame searches](docs/frame-search.md) on the host. It saves each workload and the words read per allocation attempt. Use `cargo xtask frames replay TRACE` to check the same requests again or [reduce a failure](docs/frame-search.md#reducing-a-failure) to a shorter trace.

Run `cargo xtask frames bench` to compare [host timings and image code sizes](docs/frame-search.md#time-and-code-size) after both searches pass the QEMU scenarios.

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
