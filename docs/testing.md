# Testing Kest

[Boot Kest](../README.md#quick-start) once to check your setup. Run the commands below from the repository root on Linux.

## Run the suite

Run `cargo xtask test` before every commit. While editing, choose the smallest test that exercises your change.

| To check | Run |
| --- | --- |
| Formatting, lints, docs and [repository rules](../tools/xtask/src/rules.rs) | `cargo xtask check` |
| The simulated kernel, libraries, Linux programs and runner | `cargo xtask test host` |
| Boots whose names contain `files` | `cargo xtask test guest files` |

The full suite boots every scenario in QEMU and compares two builds byte for byte. When you select a few scenarios, the runner builds only the components they need.

## Write a program

Put this in `user/demos/src/bin/count.rs`.

```rust
//! Prints the numbers from one to three.
#![no_std]
#![no_main]

use kest::println;

kest::main!(main);

fn main() -> u64 {
    for n in 1..=3 {
        println!("{n}");
    }
    0
}
```

Run `cargo xtask run count`. Kest prints three numbers on separate lines and shuts down. To try it from the shell, run `cargo xtask run` and type `count` at `kest>`.

Build programs through the runner. It uses a separate profile, [linker script](../user/program.ld) and target directory. The [bundle](../abi/src/bundle.rs) holds up to 48 files. For interactive boots the runner leaves out programs whose names start with `check`.

## Write a driver or service

To try a new service, start with a copy of the [RAM disk](../user/blocks/src/bin/ramdisk.rs). You can test it without changing the kernel, the runner or the services that start on a normal boot.

1. Create `user/trial/src/bin`. Copy [the block crate's manifest](../user/blocks/Cargo.toml) to `user/trial/Cargo.toml`. Change the package name to `kest-trial` and remove the old description.
2. Copy `user/blocks/src/bin/ramdisk.rs` to `user/trial/src/bin/trial-disk.rs`.
3. Run `cargo generate-lockfile --offline`. The [workspace](../Cargo.toml) picks up crates under `user/` automatically, but the runner refuses to change `Cargo.lock`. Check that only your crate was added.
4. Create `user/trial/scenarios/trial-disk.txt` with these lines.

   ```text
   main check-block 2048
   service block trial-disk - 2048
   expect checks passed=
   code 0
   ```

5. Run `cargo xtask test guest trial-disk`. The runner boots your service as `block`. The dash means it needs no PCI device. The client, `check-block`, expects a disk with 2,048 sectors. The scenario requires its success message and exit code zero.

### Limits and contracts

[init](../user/init/src/main.rs) gives each listed service a [budget](architecture.md#budgets) of 4,096 frames (16 MiB), 512 objects and [50 CPU shares](architecture.md#time). The [initial stack](../user/kest/src/launch.rs) is 64 KiB. Each thread started with [`spawn`](../user/kest/src/thread.rs) gets 32 KiB. Its stack stays allocated until the program ends.

Choose a [contract](architecture.md#contracts) and implement its trait. For example, the RAM disk implements `Disk` and calls `serve` to handle requests. For a PCI driver, follow [virtio-random](../user/random/src/bin/virtio-random.rs). If you need a device the [reference machine](architecture.md#the-reference-machine) lacks, ask the maintainer first.

Read every promise even if the tests pass. If a promise changes, update its test and [show that the test can fail](#prove-that-the-tests-notice). For a file store, also check [cost](#compare-costs) and read a [saved disk](../user/files/src/treefs/saved-disk.txt) in a host test. Keep old disks when adding a new format.

For interactive boots, [services.txt](../user/init/services.txt) lists one service per line. Use the same fields as in a scenario, omitting the word `service`.

To let a service call another, put the names it needs after its own name, separated by commas. For example, these lines let the file store call the disk driver. The driver gets no other listed service.

```text
service files:block treefs -
service block ramdisk - 16384
```

Use a unique name of one to eight bytes. Avoid whitespace, `:`, `,`, `=` and the reserved names `space`, `budget`, `console`, `listen`, `pci`, `bundle`, `system` and `input`. Init rejects empty, repeated or missing dependencies and cycles. [Access survives reordering and restarts](architecture.md#services).

## Run a Linux program

The runner builds the programs in [linux](../linux) for Linux. At `kest>`, type `with bundle,random linux hello-linux` and answer the prompt.

For a new system call, add a case to the appropriate [Linux check](../linux/src/bin). Use a unique name within that program. The host stage runs Linux programs whose names start with `check-`. The full suite requires the same cases on Kest.

Tests can also download [external programs](../linux/foreign.txt) such as BusyBox. The runner verifies each download's SHA-256 on every use. These programs are absent from the interactive bundle.

## Boot scenarios

A [scenario](../tools/xtask/src/scenario.rs) describes one boot and its expected result. Keep component scenarios in `user/*/scenarios`. Tests use fresh disks.

- Put checks that need a CPU in [check.rs](../user/check/src/bin/check.rs). The `checks` and `one-cpu` scenarios run them.
- Use a [fault](../kernel/src/selftest/faults.rs) to provoke a specific [fatal report](architecture.md#fatal-reports) in the test image.
- For a disk, use `device virtio-disk` or `device nvme-disk`. Add `4k` to require 4 KiB transfers or `flush-error` to make flushes fail after successful writes. VirtIO also accepts `read-only`.

After an orderly shutdown the runner checks for unreleased memory and compares the [halted machine's page tables](../tools/xtask/src/observe.rs) with the kernel image.

## Simulate the kernel

The [simulator](../kernel/core/src/kernel/tests/machine.rs) runs the same [core](architecture.md#inside-the-kernel) as Kest. Test each decision in [calls.rs](../kernel/core/src/kernel/tests/calls.rs). Add new calls to the [random programs](../kernel/core/src/kernel/tests/random.rs) and new state to the [audit](../kernel/core/src/kernel/tests/audit.rs). After each event the audit reconstructs the expected counts, lists and page tables from the objects.

Events run one at a time with the clock stopped. The simulator can't check the kernel lock, assembly, memory ordering across CPUs, hardware or elapsed time.

### Replay a failure

For a random kernel test, substitute the printed seed in `KEST_SEED=1234 cargo test -p kest-kernel-core random`. Set `KEST_EVENTS` to run longer.

The file and block checks choose their own seeds. To repeat one, append its printed seed to the `main` line in the scenario, after the store name or sector count.

## Prove that the tests notice

`cargo xtask stress` runs the suite and a longer simulation. It then introduces one mistake at a time in a copy of Kest. Each mistake must fail the intended check. The printed `KEST_SEED` controls the simulation.

For each new kernel rule, add a mistake in [stress.rs](../tools/xtask/src/stress.rs). For a service or driver, add a file in its `mistakes` directory. For example, [skip a disk flush](../user/files/mistakes/never-flush-the-disk.txt) and name the promise that should fail. Run `cargo xtask stress user/files` to try only mistakes matching that path.

## Compare costs

A scenario with `clock counted` runs one emulated CPU. Each instruction advances the clock by one nanosecond. [check-files-cost](../user/files/src/bin/check-files-cost.rs) limits the work for each operation. Boot calibration causes small differences between runs. Devices use host time, so counted scenarios exclude them.

To measure elapsed time on your CPU, use `cargo xtask run --kvm`. Explain any justified increase in a cost limit in the same change.

## Diagnose a failed boot

Before retrying, save `target/kest/guests/NAME/` and the matching image from `target/kest/`. Keep `serial.log` and `registers.json`. For a hang, the runner also prints where each CPU stopped.

### Locate a fatal report

For example, run `cargo xtask test guest fault-invalid-opcode`, then locate the saved instruction.

```sh
cargo xtask locate target/kest/guests/fault-invalid-opcode/serial.log target/kest/test-image.elf
```

Use `test-image.elf` for `fault-*` and `kernel.elf` for ordinary boots. The runner checks the build ID and prints a source file and line number. Panics already name their source location. Double faults and machine checks have no usable instruction address.

### Use a debugger

Run `cargo xtask debug` and paste the printed GDB command into another terminal. In GDB, enter `break kest_kernel::run` and then `continue` to stop after the kernel switches stacks and page tables.

## Continuous integration

[PR checks](../.github/workflows/ci.yml) run `cargo xtask test --against DIR` with the base checkout. Keep every existing test, scenario and check by name. A rename removes the old name. The runner reports cost changes of at least 0.1%. CI also runs `python3 -B .github/test_review.py` to check the review policy.

Scheduled and manual runs add stress tests and an independent build on another distribution release. Run manual CI on every release candidate before publication.
