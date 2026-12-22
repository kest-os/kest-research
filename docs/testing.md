# Testing Kest

Follow the [quick start](../README.md#quick-start) for setup. Run these commands from the repository root.

## Run the suite

`cargo xtask test` runs [static checks](../tools/xtask/src/check.rs), host tests and QEMU scenarios. It also rebuilds both images, both examples and the native search program in a second directory and compares them byte for byte.

The storage scenarios and VirtIO project runs need QEMU's [VirtIO monitor commands](https://www.qemu.org/docs/master/interop/qemu-qmp-ref.html#virtio). For QEMU 11.1, use 11.1.4 or later in that series, or a package with the [VirtIO status fix](https://qemu.googlesource.com/qemu/+/b501f21312d88ce8bfce08d91e9b3206cefec0a7). Without it, QEMU can exit when the runner asks for `x-query-virtio-status`. Run `cargo xtask test guest program-storage` to check your installation.

Run `cargo xtask` to list individual stages. See the [engineering guide](../AGENTS.md#testing) for base comparisons, stress runs and CI.

## Run a program

`cargo xtask build` writes both images and both examples to `target/kest/`. The examples use `cc` and the same [linker script](../user/kex.ld). The runner prints checksums on standard output and memory use on standard error. The total rounds each segment up to a 4 KiB page boundary and includes zero-filled data and stack guards.

| Command | [Image](architecture.md#what-each-image-runs) | What to expect |
| --- | --- | --- |
| `cargo xtask run` | Regular | Boot with the data bundle, print records through `kest: halt` and show the [memory counts](architecture.md#records). |
| `cargo xtask run example` | Regular | Rebuild and run the [assembly example](../user/return-42.s). It returns 42. |
| `cargo xtask run rust` | Regular | Rebuild and run the [Rust example](../user/fibonacci.rs). Fibonacci(10) returns 55. |
| `cargo xtask run native FILE` | Regular | Run one trusted [KEX2 program](architecture.md#native-working-memory) without grants. |
| `cargo xtask run program FILE` | Regular | Run one trusted [KEX1 program](architecture.md#programs) without grants. |
| `cargo xtask run prompt A B [C]` | Regular | [Choose supplied commands](#try-the-prompt) by number. |
| `cargo xtask run prompt` | Test | Type `f` to see a fault, then `r` to return 42. |
| `cargo xtask run recovery` | Test | [Stop an infinite loop](architecture.md#forced-stops), reclaim its six frames and run the assembly example. |
| `cargo xtask run test-image` | Test | Run the machine checks in one boot and inspect memory at halt. |

Try changing `N` in the Rust example to `11` and running `cargo xtask run rust` again. The result should be `89`. Restore `N` to `10` before running the suite. The `program-rust` scenario checks for `55` in both QEMU's CPU trace and the kernel's exit record.

To try `run program` after `cargo xtask build`, run `cargo xtask run program target/kest/fibonacci.kex`. Success means the runner verified how the program stopped and that it returned all six private frames. A fault or deadline can pass this check.

To try `run native`, use the full-size fixture built by the runner.

```sh
cargo xtask test guest native-full
cargo xtask run native target/kest/guests/native-full/esp/kest/bundle.bin
```

The program jumps into its second code page, adds a constant to initialised data, writes the sum through the second leaf table and returns 42. The [runner](../tools/xtask/src/observe/native.rs) compares all private bytes for fixtures. For a supplied file it checks immutable contents, mappings, the observed stop and the final pool bitmap. It also checks the bottom quarter of the boot stack for changes.

## Inspect a result handoff

Run `cargo xtask test guest result-` to exercise [result handoff](architecture.md#result-handoff) with a [synthetic producer and inspector](../tools/xtask/src/guest/result/fixture.rs) in the regular image. No external compiler input is required. The producer deliberately ignores failed writes.

In `result-retry`, both attempts are selected before boot. With 675 bytes available, ten writes succeed and the final 36-byte write fails. The producer returns zero with 640 bytes accepted. Only the second attempt, with room for all 676 bytes, can publish. The inspector checks the ELF header and the extent of the section table. The runner also rejects a damaged instruction, an early successful exit and stale or interrupted evidence. In `result-maximum` the bundle, producer and result slot reach their limits together.

## Compile a C function on Kest

This optional run needs GCC, GNU binutils, the host C headers, tar and bzip2. Supply the [TinyCC source archive](https://deb.debian.org/debian/pool/main/t/tcc/tcc_0.9.27+git20200814.62c30a4a.orig.tar.bz2) from Debian. The [runner](../tools/xtask/src/guest/result/tinycc.rs) checks the SHA-256 from the [source manifest](https://deb.debian.org/debian/pool/main/t/tcc/tcc_0.9.27+git20200814.62c30a4a-1.dsc) before extracting the checked bytes in a private directory. The ordinary suite needs no archive.

```sh
cargo xtask tinycc /path/to/tcc_0.9.27+git20200814.62c30a4a.orig.tar.bz2
```

The regular image runs the compiler and inspector through [result handoff](architecture.md#result-handoff). The valid boot passes the [50-byte source](../user/search/tree/src/a.c) unchanged. The syntax-error boot replaces the digit at byte 29 with a space. Each run reports elapsed host time from launch through QEMU verification, excluding the host build and subsequent host tests.

- The valid run must publish a 676-byte x86-64 ELF relocatable with seven sections and a global 23-byte function named `tick`. The runner checks the full digest measured with the same library on Linux using `-nostdinc -nostdlib`, `TCC_OUTPUT_OBJ` and `tcc_compile_string`.
- The syntax error must produce `<string>:1: error: identifier expected` followed by LF, exit 1, accept no result bytes and skip the inspector.

Three more boots each select two attempts before launch. The first must retire without handoff or publication. Only then can the second compile the unchanged source with a fresh tag and a 676-byte allowance. It must pass the same checks as the valid run.

| Boot | First attempt | Accepted bytes |
| --- | --- | --- |
| `tinycc-recover-syntax` | Repeat the syntax error and check the exact diagnostic. | 0 |
| `tinycc-recover-full` | Allow 675 bytes. Refuse the final 36-byte write in full. The compiler must exit 1 without requesting finish. | 640 |
| `tinycc-recover-deadline` | Accept finish, then stop the producer at its eighth timer interrupt before it can exit. | 676 |

The [host build](../user/tinycc/build.sh) links the same compiler and runtime with a second [entry stub](../user/tinycc/entry.S) for the deadline boot. Both attempts use this program. Only the first stalls after a successful finish. The runner checks the loop address on every turn and verifies the full object offered in both the full and deadline cases.

For each publication the Linux host runs two checks in a fresh private directory.

1. The [reader test](../user/tinycc/test-inspector.c) gives the inspector every strict prefix, an extra byte and objects with altered metadata. These inputs stay in the test process.
2. GCC compiles the same source snapshot as `gcc_tick` and links it alongside the published object and an [independent test program](../user/tinycc/test-tick.c). Only the Kest object supplies `tick`. The host executes both functions and checks each result against a fixed answer. The largest input is `INT_MAX - 1` because adding one to `INT_MAX` would overflow a signed `int`. The runner reports the reference build, link and execution time separately.

The runner removes the scratch directory, keeps the original release and notices under `target/kest/tinycc-notices/` and saves boot evidence under `target/kest/guests/` by boot name (`tinycc-valid`, `tinycc-syntax` and the three recovery boots above).

## Try the prompt

The regular [interactive prompt](architecture.md#interactive-prompt) accepts two or three trusted KEX1 files. Each adds one choice and one command to the session. You can repeat a choice. Each byte except a line ending counts as a command, including an unknown one.

Add `--input FILE` after a program to grant that choice a [read-only snapshot](architecture.md#command-input). For example, `cargo xtask run prompt A --input X A --input Y` runs the same program on X or Y by number. The [session limits](architecture.md#interactive-prompt) apply to all choices together.

Add `--output` after a program to grant it [up to 64 bytes of output](architecture.md#program-output) per launch. In `cargo xtask run prompt A --output A` only choice `1` can write. The runner shows accepted bytes on a separate line such as `Child output "hello\n"`. You can combine both options in either order.

## Build a Rust command

[`user/build.sh NAME`](../user/build.sh) compiles `user/NAME.rs` and prints the path to the KEX1 file. The build needs only the pinned Rust toolchain and `cc`. To run both counters on the same source file, choose `1` and then `2` at the prompt.

```sh
lines=$(user/build.sh lines)
words=$(user/build.sh words)
cargo xtask run prompt "$lines" --input user/fibonacci.rs "$words" --input user/fibonacci.rs
```

To get both counts in one pass, build [summary](../user/summary.rs) once and run it on two files. Choose `1` and then `2`.

```sh
summary=$(user/build.sh summary)
cargo xtask run prompt "$summary" --input user/fibonacci.rs --output \
    "$summary" --input user/search/tree/t/a.c --output
```

Each successful launch returns zero and prints `lines=N words=M` as [command output](architecture.md#program-output). A denied read returns `u32::MAX` before the first write. A failed write returns the append error.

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

Run [`user/test-counters.sh`](../user/test-counters.sh) for the same formatting checks and comparisons that [CI](../.github/workflows/ci.yml) runs after the suite. Each script builds its command once and reads the [Rust sample](../user/fibonacci.rs) and the [C sample](../user/search/tree/t/a.c) through separate grants. The C sample ends without a newline, so its final word counts and its final line does not.

- [`user/test-lines.sh`](../user/test-lines.sh) compares the [line counter](../user/lines.rs) with `wc -l`.
- [`user/test-words.sh`](../user/test-words.sh) compares the [word counter](../user/words.rs) with `LC_ALL=C wc -w`. It also reads [the kernel entry point](../kernel/src/main.rs) after a child fault and checks that a fresh launch without input gets a denial. The [word boundary rule](../user/word.rs) splits on space and bytes `0x09` through `0x0d`. The boundary test sets `POSIXLY_CORRECT=1` so GNU versions agree on byte `0xa0`.
- [`user/test-summary.sh`](../user/test-summary.sh) compares the exact output text with both counts from `wc` and checks denial of each grant separately.

All three tests cover a read boundary, an empty snapshot and a denied read. The individual counters also run after a fault in the same boot.

### Check every tracked Rust file

Run [`user/test-sources.sh`](../user/test-sources.sh) from the root of a Git checkout with Bash and GNU `wc`. This longer check builds each counter once. For every tracked `.rs` file it gives the counter and `wc` the same working tree bytes, with `LC_ALL=C` and `POSIXLY_CORRECT=1` on the host. Each eligible comparison boots the regular image, faults the first command on vector 6, then runs the counter and checks both releases.

The script subtracts the two KEX1 files and the input header from the [session limit](architecture.md#interactive-prompt) for each counter. It reports a size exclusion only when the runner also refuses the input for size. A mismatch or an unexpected refusal fails the check.

## Inspect a scenario

Use `cargo xtask test guest FILTER` to run every scenario whose name contains `FILTER`. For example, `cargo xtask test guest program-access` runs the stack and page permission scenarios. The runner always boots the test image for `checks` to discover the available faults.

| Filter | Image | What to look for |
| --- | --- | --- |
| `checks` | Test | Kest refuses the [example](architecture.md#programs) at a limit of five frames and claims none. With six the example returns 42, even after a fault with an unusable stack or a forced stop. |
| `entry` | Test | Both [entry stack](architecture.md#entry-from-user-mode) guards fault. The first user instruction fetch faults with a zero stack pointer. |
| `serial-numbers` | Test | The [serial writer](architecture.md#records) prints zero, both sides of every decimal width change, the largest unsigned 64-bit value and zero-padded hexadecimal bytes. |
| `program` | Both | [Stops, faults and refusals](architecture.md#programs), including malformed files and a launch refused before it claims any frames. |
| `native-` | Both | Check the full [KEX2 layout](architecture.md#native-working-memory), malformed and oversized inputs, protection faults and timeout. In `native-cancel` the test image cancels a counter at the first tick. A fresh launch must increment the zeroed word to one again and finish after a pause. |
| `program-access` | Regular | A push to the [bottom of the stack](architecture.md#program-address-space) succeeds and the program returns 42. A push eight bytes lower, a kernel read, a code write and a stack instruction fetch each fault. |
| `program-fault` | Regular | Kest reclaims all six frames after [faults](architecture.md#running-a-program) with and without a hardware error code, even with an unusable stack. |
| `program-forced-stop` | Regular | The [timer](architecture.md#forced-stops) stops an infinite loop. A host timeout fails the scenario. |
| `project-` | Regular | Check [project input](architecture.md#project-input) at zero, short and maximum lengths, a read across offset 512, denial, EOF, an excessive length, a deadline at the read gate, prefixed gates, a refused interrupt and an interrupted transfer. The `project-virtio-` scenarios also check missing and undersized disks. |
| `project-recovery-` | Regular | Exercise [supervised project reads](architecture.md#supervised-project-reads) over serial and VirtIO with identical programs. Check the busy replacement, peer progress, retained charges, service loss and denials of late replies and releases. |
| `program-session` | Regular | The [prompt](architecture.md#interactive-prompt) accepts either order and repeated choices. An unknown choice launches nothing. Kest rejects a truncated file. |
| `program-session-recovery` | Regular | A fault, a timer deadline and a return of 42 in one boot. |
| `program-session-input` | Regular | [Snapshot reads](architecture.md#command-input) cover empty input and a snapshot spanning four pages. Kest rejects a truncated snapshot and denies a later read without a grant. |
| `program-session-input-boundaries` | Regular | Check full and short reads across page boundaries, including zero padding and a zero-byte read at the exact end of the second snapshot. |
| `program-session-input-limit` | Regular | Check the [session limit](architecture.md#command-input) and the frames held at halt. Compare a session one byte over the limit with an input one byte short. |
| `program-session-input-restart` | Regular | After exit, fault and deadline, check the same reader with a different [snapshot](architecture.md#command-input) and then without a grant. Verify frame charges between launches and at halt. |
| `program-session-output` | Regular | After exit, fault or deadline, the same writer runs without permission and must receive a denial. A fresh grant reports only the new byte. |
| `program-session-output-full` | Regular | The [writer](architecture.md#program-output) retries after filling its buffer. Both a full buffer and a missing grant leave the original deadline in force. |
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

## Diagnose a failed boot

Start with the reason under `FAIL`. A failed check or inspection fails the run even if the kernel halted cleanly. If the runner cannot verify a program's result or reclamation, it reports the remaining frame count as unknown.

Save `target/kest/guests/NAME/` before retrying. The runner replaces the directory on the next boot with that name. Tests use the scenario name. Manual boots use `run` except for a supplied program (`run-program`), a prompt with files (`run-prompt`), a project command (`run-project`), the fixed prompt (`program-prompt`) and recovery (`program-recovery`).

- Read `serial.log` for the last [kernel record](architecture.md#records). A [rejection](architecture.md#rejections) names the failed condition.
- Check `qemu.log` for emulator errors, especially if no records appeared.
- If `program.log` is present, compare the final interrupt or exception in QEMU's trace with the reported exit, fault or deadline.

### Locate a fatal report

Keep `serial.log` with the unstripped image from the same boot. The boot directory contains the exact copy in `esp/kest/kernel.elf` for either image. To reproduce a [fatal report](architecture.md#fatal-reports), pass a fault name to `run test-image`. For example, trigger a write to read-only code and locate the saved instruction.

```sh
cargo xtask run test-image write-to-code
cargo xtask locate target/kest/guests/run/serial.log target/kest/test-image.elf
```

Expect a page fault (vector 14) and a source line in [faults.rs](../kernel/src/selftest/faults.rs). The [runner](../tools/xtask/src/guest/locate.rs) reads both files without rebuilding. It requires one fatal report, matching build IDs and a saved address in the image's code. A build ID mismatch means the log and image came from different builds.

The runner uses GNU `addr2line`. If it misses an assembly instruction, the runner can retry after loading line tables using the code ranges from `readelf`. It fails if the file or line for the exact address is unknown.

## Prepare a search input

Use Python 3 on the host to pack a literal and an ordered list of source files into one [prompt input](#try-the-prompt). The first argument selects the directory where the [packer](../user/search/pack.py) looks up names. Only the relative names appear in the snapshot.

```sh
mkdir -p target/kest
python3 user/search/pack.py user 'count::bytes(' words.rs fibonacci.rs lines.rs > target/kest/query
python3 user/search/pack.py user 'count::bytes(' words.rs --missing missing.rs lines.rs > target/kest/partial
```

Use `--missing NAME` to include a name without looking it up, even if the file exists. Other operands must name regular files below the selected directory. The packer rejects symbolic links in those names, absolute paths, empty components, `.` and `..`. An unreadable file fails the command before it writes any snapshot bytes.

The snapshot can use 12 KiB, leaving a full page for programs and headers. The runner checks the [total session size](architecture.md#interactive-prompt), including any other inputs. The kernel treats the snapshot as opaque bytes. The [test image search](architecture.md#project-search) uses its own fixed inputs.

The first NUL-terminated field holds a nonempty single-line literal. Each following field holds a relative name, a newline and the exact file bytes. A missing file has only the name. An empty file still has the newline. An empty field ends the snapshot. Names cannot contain newlines and source text cannot contain NUL.

Run [`python3 -B user/search/test_pack.py`](../user/search/test_pack.py) to check the format, selection and size limit. The first example places the match in `lines.rs` across two 64-byte reads.

## Search at the prompt

Build [search](../user/search.rs) once. Give it the [first snapshot above](#prepare-a-search-input) and a second one with a different literal. Choose `1` and then `2`.

```sh
search=$(user/build.sh search)
python3 user/search/pack.py user 'count::Bytes(' words.rs fibonacci.rs lines.rs > target/kest/miss
cargo xtask run prompt "$search" --input target/kest/query --output \
    "$search" --input target/kest/miss --output
```

The first launch returns 0 and prints `Child output "words.rs\nlines.rs\n"`. Each matching operand appears once, in order. Matching is case-sensitive, so the second launch returns 1 and prints `Child output ""`.

A missing operand produces a diagnostic and search continues with the next name. A leading NUL (shown as `\x00`) distinguishes each diagnostic line from a path in the single [output buffer](architecture.md#program-output).

| Exit | Search result |
| --- | --- |
| 0 | At least one operand matched and all matching paths were printed. |
| 1 | No operand matched. |
| 2 | An operand was missing or the snapshot framing was invalid. |
| 3 | Output is incomplete. An append was denied or the buffer was full. |
| 4294967295 | Input was denied (`u32::MAX`). |

Filling the buffer exactly can succeed. The first failed append stops search with exit 3 even after a missing operand. The accepted prefix stays visible and may end in the middle of a path or diagnostic. For example, adding `summary.rs` to the [missing-file example](#prepare-a-search-input) leaves room for only the first `s` of that last path.

The command shares the [input gate](../user/input.rs) with the counters and the [append gate](../user/output.rs) with summary.

## Search a project

Use the same command and [source selection rules](#prepare-a-search-input) for a larger query. The [project service](architecture.md#project-input) supplies bytes on demand. The input limit includes names and framing.

```sh
search=$(user/build.sh search)
python3 user/search/pack.py --project . ptr kernel/src/arch/x86_64/image.rs \
    kernel/src/memory/direct.rs kernel/src/memory/window.rs > target/kest/project
cargo xtask run project "$search" target/kest/project --output
cargo xtask run project "$search" target/kest/project --output --virtio
```

The first boot reads over serial. The second uses a dedicated read-only VirtIO disk. In both runs expect `direct.rs` and `window.rs` with their repository-relative paths in that order and exit 0. Omit `--output` to withhold the output grant. No keyboard input is needed. Search returns a read error as the low 32 bits of the gate status, even after a match. Treat any earlier output as incomplete. For example, exhausting the read budget returns 4294967290.

`user/test-search.sh` also runs the [project comparison](../user/search/project.py). It compares the command bytes and read sequence across providers, checks the ordered paths against Linux, fills the maximum object and forces a failure after an earlier hit. Each run reports host bytes, device storage, pool usage, reserved module storage and the kernel footprint.

Run `cargo xtask test guest project-recovery` to inspect both transports under interruption. The [runner](../tools/xtask/src/observe/project/recovery.rs) checks every user interrupt and the remaining ticks. The peer reads 64 bytes across a sector boundary, loses its next read and explicitly requests the final seven bytes. The replacement provider presents the correct data with old generations before the valid reply. Only the fresh reply may succeed.

## Compare prompt search with Linux

Run [`user/test-search.sh`](../user/test-search.sh) with GNU `grep` and `wc` on Linux for the same checks as CI. To check another KEX1 command too, keep it outside the build directory and pass its path to the script. Both programs must fit the [session limits](architecture.md#interactive-prompt) when used twice in one boot.

```sh
mkdir -p target/kest
user/test-search.sh --save target/kest/queries path/to/other.kex > target/kest/results
```

The [comparison](../user/search/compare.py) prepares the inputs and expected results once, then runs every session for each program. Each must agree independently with the expected stops, ordered output including diagnostics, and [frame release](architecture.md#interactive-prompt) after each command and at halt. The transcript lists the command and input paths. A mismatch prints the program path and a diff. Use `--save` with a new directory to keep the inputs. Otherwise they are temporary.

The packer and `LC_ALL=C grep -Fl -- LITERAL FILE...` read the same copies of the sources. The comparison checks Linux paths, diagnostics and exit status against known answers. Cases cover both operand orders, a case-sensitive miss, a missing operand between hits, a match on a final line without a newline and repeated hits in one file. The missing name stays absent even if it exists in the checkout. The match in the packed `lines.rs` must span two reads.

The [faulting command](../user/echo_fault.rs) echoes its one-byte input `!` and faults on vector 6. In the same boot, search lists the counters from its own snapshot and summary counts a separate copy of [the kernel entry point](../kernel/src/main.rs) against `wc -lw`. Two more boots repeat this sequence with repository-relative paths. Ending the list with `user/word.rs` fills the 64-byte buffer exactly. With `user/words.rs` the final newline no longer fits and search must return 3.

Fixed cases also check denied grants, truncated diagnostics, malformed inputs and difficult matches. A [test of the comparison](../user/search/test_compare.py) removes the second matching path from a successful transcript. The diff must identify the lost path even when the exit and frame counts are correct.

## Compare search programs

To compare [sbase](https://dl.suckless.org/sbase/) grep and wc on Linux with their [source ports](architecture.md#search-comparison) in the test image, install `make` and use these commands. The optional comparison needs a writable temporary directory that permits running programs.

```sh
mkdir -p target
curl -fL https://dl.suckless.org/sbase/sbase-0.1.tar.gz -o target/sbase-0.1.tar.gz
cargo xtask search target/sbase-0.1.tar.gz
```

The [release checksum](https://dl.suckless.org/sbase/sha256sums.txt) and the [upstream Git revision](https://git.suckless.org/sbase/commit/52f075d1fbaea818ae220cf90f800cde38d7fe44.html) are pinned in the [runner](../tools/xtask/src/search.rs). To replay the same cases with that revision, create an uncompressed archive from the commit. The prefix, file modes and commit metadata are part of the checksum.

```sh
git clone --no-checkout https://git.suckless.org/sbase target/sbase
git -C target/sbase -c tar.umask=0002 archive --format=tar --prefix=sbase-replay/ \
    52f075d1fbaea818ae220cf90f800cde38d7fe44 > target/sbase-replay.tar
cargo xtask search target/sbase-replay.tar
```

The runner builds each program once per invocation. Linux uses `LC_ALL=C` and real files. When running as root the runner drops privileges for both commands so the mode-000 file remains unreadable. The [cases](../tools/xtask/src/guest/search.rs) check stdout, stderr and exit status against independent expectations. Linux timings include process launch and collection. Kest timings include firmware, boot and verification, so they cannot establish relative command speed.

* Seven `grep -Fl` cases also run on the native Kest search program.
* Eight `wc -lw` cases check counts, repeated operands, open errors and totals. With `t/a.c` followed by a missing name, changing that name from `x.c` to `xx.c` to `xxx.c` takes combined output from 63 to 64 to 65 bytes. The first two must match Linux exactly. For the last the runner checks the full Linux output, the exact 64 bytes accepted on Kest, the refused final newline and exit 3.

Each Linux child must be reaped. Each Kest boot checks the register trace, output, cleared stack, mappings and return of all six private frames.

## Compare frame searches

The [frame search guide](frame-search.md) covers [timings and image code sizes](frame-search.md#time-and-code-size), [replaying requests](frame-search.md#saved-requests) and [reducing a failure](frame-search.md#reducing-a-failure) to a shorter trace.
