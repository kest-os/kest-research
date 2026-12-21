# Testing Kest

Follow the [quick start](../README.md#quick-start) for setup. Run these commands from the repository root.

## Run the suite

`cargo xtask test` runs static checks, host tests and QEMU scenarios. It also rebuilds both images, both examples and the native search program in a second directory and compares them byte for byte.

The storage scenarios need QEMU's [VirtIO monitor commands](https://www.qemu.org/docs/master/interop/qemu-qmp-ref.html#virtio). For QEMU 11.1, use 11.1.4 or later in that series, or a package with the [VirtIO status fix](https://qemu.googlesource.com/qemu/+/b501f21312d88ce8bfce08d91e9b3206cefec0a7). Without it, QEMU can exit when the runner asks for `x-query-virtio-status`. Run `cargo xtask test guest program-storage` to check your installation.

Run `cargo xtask` to list individual stages. See the [engineering guide](../AGENTS.md#testing) for base comparisons, stress runs and CI.

## Run a program

`cargo xtask build` writes both images and both examples to `target/kest/`. The examples use `cc` and the same [linker script](../user/kex.ld). The runner prints checksums on standard output and memory use on standard error. The total rounds each segment up to a 4 KiB page boundary and includes zero-filled data and stack guards.

| Command | [Image](architecture.md#what-each-image-runs) | What to expect |
| --- | --- | --- |
| `cargo xtask run` | Regular | Boot with the data bundle, print records through `kest: halt` and show the [memory counts](architecture.md#records). |
| `cargo xtask run example` | Regular | Rebuild and run the [assembly example](../user/return-42.s). It returns 42. |
| `cargo xtask run rust` | Regular | Rebuild and run the [Rust example](../user/fibonacci.rs). Fibonacci(10) returns 55. |
| `cargo xtask run program FILE` | Regular | Run one trusted [KEX1 program](architecture.md#programs) without grants. |
| `cargo xtask run prompt A B [C]` | Regular | [Choose supplied commands](#try-the-prompt) by number. |
| `cargo xtask run prompt` | Test | Type `f` to see a fault, then `r` to return 42. |
| `cargo xtask run recovery` | Test | [Stop an infinite loop](architecture.md#forced-stops), reclaim its six frames and run the assembly example. |
| `cargo xtask run test-image` | Test | Run the machine checks in one boot and inspect memory at halt. |

Try changing `N` in the Rust example to `11` and running `cargo xtask run rust` again. The result should be `89`. Restore `N` to `10` before running the suite. The `program-rust` scenario checks for `55` in both QEMU's CPU trace and the kernel's exit record.

To try `run program` after `cargo xtask build`, run `cargo xtask run program target/kest/fibonacci.kex`. Success means the runner verified how the program stopped and that it returned all six private frames. A fault or deadline can pass this check. Logs are in `target/kest/guests/run-program/`.

## Try the prompt

The regular [interactive prompt](architecture.md#interactive-prompt) accepts two or three trusted KEX1 files. Each adds one choice and one command to the session. You can repeat a choice. Each byte except a line ending counts as a command, including an unknown one.

Add `--input FILE` immediately after a program to grant that choice a [read-only snapshot](architecture.md#command-input). For example, `cargo xtask run prompt A --input X A --input Y` runs the same program on X or Y by number. Programs, snapshots and headers together must fit in 4096 bytes.

## Build a Rust command

[`user/build.sh NAME`](../user/build.sh) compiles `user/NAME.rs` and prints the path to the KEX1 file. The build needs only the pinned Rust toolchain and `cc`. To run both counters on the same source file, choose `1` and then `2` at the prompt.

```sh
lines=$(user/build.sh lines)
words=$(user/build.sh words)
cargo xtask run prompt "$lines" --input user/fibonacci.rs "$words" --input user/fibonacci.rs
```

## Write a Rust command

Write a command that counts ASCII digits in its own source. Create `user/digits.rs` alongside [`count.rs`](../user/count.rs), which supplies the entry point and input loop.

```rust
#![no_std]

mod count;

extern "C" fn main() -> u32 {
    count::bytes(|byte| byte.is_ascii_digit())
}
```

Build the command once. Give the first two choices a [read-only snapshot](architecture.md#command-input) and leave the third without a grant.

```sh
digits=$(user/build.sh digits)
cargo xtask run prompt "$digits" --input user/digits.rs "$digits" --input /dev/null "$digits"
```

Type `1`, `2`, then `3`, pressing Enter after each. Check the values printed after `Child returned` against the table.

| Choice | Input | Result |
| --- | --- | --- |
| 1 | The source above | `2` for the two digits in `u32` |
| 2 | An empty snapshot from `/dev/null` | `0` because the read succeeded and found no bytes |
| 3 | No input grant | `4294967295` (`u32::MAX`), the value `count::bytes` returns on denial |

The runner verifies how each command stopped and reports `Verified three commands in one boot. All private frames reclaimed.`

## Compare the counters with wc

Run [`user/test-counters.sh`](../user/test-counters.sh) for the same formatting checks and comparisons that [CI](../.github/workflows/ci.yml) runs after the suite. To repeat one comparison, use [`user/test-lines.sh`](../user/test-lines.sh) for `wc -l` or [`user/test-words.sh`](../user/test-words.sh) for `LC_ALL=C wc -w`.

The [line counter](../user/lines.rs) and [word counter](../user/words.rs) share an [input loop](../user/count.rs). The word counter splits on space and bytes `0x09` through `0x0d`. The boundary test sets `POSIXLY_CORRECT=1` for `wc` so GNU versions agree on byte `0xa0`.

Each script builds its counter once. After a fault in the same boot, the counter reads the [Rust sample](../user/fibonacci.rs) and the [C sample](../user/search/tree/t/a.c) through separate grants. The C sample ends without a newline, so its final word counts and its final line does not. A second boot checks a read boundary, an empty input and a denied read.

## Inspect a scenario

Use `cargo xtask test guest FILTER` to select scenarios by name. The table identifies the image for the matching scenarios. The runner also boots the test image for `checks` to discover the available faults.

| Filter | Image | What to look for |
| --- | --- | --- |
| `program` | Both | [Stops, faults and refusals](architecture.md#programs), including malformed files and a launch refused before it claims any frames. |
| `program-session` | Regular | The [prompt](architecture.md#interactive-prompt) runs supplied commands and survives a fault and a deadline. |
| `program-session-input` | Regular | A child reads its [snapshot](architecture.md#command-input). The same program launched without a grant gets a denial. |
| `program-prompt` | Test | The fixed prompt runs a successful command after a fault or an unknown choice. |
| `program-resident` | Test | [Two programs](architecture.md#two-resident-programs) each release six frames, in either order. |
| `program-switch` | Test | Two counters take turns and resume with their own state. |
| `program-survives` | Test | One program returns 42,500,000 after its peer faults or runs out of time. |
| `program-output` | Test | [Granted and denied writes](architecture.md#program-output) leave the deadline in force. |
| `program-service` | Test | A [client](architecture.md#reading-from-a-service) counts 17, 29 and 0 newlines while another program runs during the wait. |
| `program-service-recovery` | Test | A [replacement service](architecture.md#recovering-a-read) completes a read despite a delayed fragment and a duplicate reply. |
| `program-service-workloads` | Test | A [restarted client](architecture.md#workload-limits) gets `busy` until the service gives up its old read. |
| `program-storage` | Test | The same client reads from a [read-only VirtIO disk](architecture.md#reading-a-sector). Other boots exercise a missing disk, a short disk and a stopped provider. |
| `program-search` | Test | A [project search](architecture.md#project-search) reports a denied read and still finds a later match. |

A failed check or inspection fails the run even if the kernel halted cleanly. If the runner cannot verify a program's result or reclamation, it reports the remaining frame count as unknown. To [locate a fatal report](architecture.md#fatal-reports), keep the serial log and matching image and use GNU `addr2line` and `readelf` through `cargo xtask locate`.

## Compare search programs

To compare the native program with [sbase grep](https://dl.suckless.org/sbase/) on Linux and its [source port](architecture.md#search-comparison) in the test image, install `make` and use these commands. The optional comparison needs a writable temporary directory that permits running programs.

```sh
mkdir -p target
curl -fL https://dl.suckless.org/sbase/sbase-0.1.tar.gz -o target/sbase-0.1.tar.gz
cargo xtask search target/sbase-0.1.tar.gz
```

## Compare frame searches

Run `cargo xtask frames` to [compare frame searches](frame-search.md) on the host. Use `cargo xtask frames replay TRACE` to repeat the same requests or [reduce a failure](frame-search.md#reducing-a-failure) to a shorter trace.

Run `cargo xtask frames bench` to compare [timings and image code sizes](frame-search.md#time-and-code-size) after both searches pass the QEMU scenarios.
