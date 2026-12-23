# Testing Kest

Follow the [quick start](../README.md#quick-start) for setup. Run these commands from the repository root.

## Run the suite

`cargo xtask test` runs four stages. Name one to run it alone, as in `cargo xtask test host`.

| Stage | What it checks |
| --- | --- |
| `check` | Formatting, lints, documentation and [repository rules](../tools/xtask/src/rules.rs), such as the terms of the glossary. |
| `host` | The tests that run on your computer: of the kernel on a simulated machine, of the libraries for programs and of the runner. The checks for Linux programs run here too, to show that Linux itself passes them. |
| `guest` | Boots Kest in QEMU many times and checks what it does on the [reference machine](architecture.md#the-reference-machine). |
| `repro` | Builds everything again in another directory and compares the files, which must be identical. |

While you work on the kernel, `cargo xtask test host` is usually enough. It covers every decision that the kernel makes.

## Simulate the kernel

The [simulated machine](../kernel/core/src/kernel/tests/machine.rs) runs the [decisions of the kernel](architecture.md#inside-the-kernel) on your computer, with several CPUs. These tests are fast, so they can try many more situations than a real boot.

- [calls.rs](../kernel/core/src/kernel/tests/calls.rs) checks one behaviour at a time. Start here when you add a call.
- [random.rs](../kernel/core/src/kernel/tests/random.rs) lets programs on up to five CPUs make any call with likely and unlikely arguments. It follows every message from its sender to its outcome and checks that a refused call changed nothing.
- [audit.rs](../kernel/core/src/kernel/tests/audit.rs) runs after every event. It works out from the objects what every count, list and page table should contain, and compares.

If a random test fails, it prints a seed. Set `KEST_SEED` to this seed to repeat the failure. Set `KEST_EVENTS` to run for longer.

```sh
KEST_SEED=1234 cargo test -p kest-kernel-core random
KEST_SEED=5000 KEST_EVENTS=1000000 cargo test -p kest-kernel-core random
```

The simulation handles one event after the other, and its clock stands still during each of them. So it cannot find mistakes in the kernel's lock, in the assembly code that enters the kernel, in how CPUs order their memory accesses or in the use of real devices, and it cannot show how long something takes.

## Prove that the tests notice

`cargo xtask stress` checks the tests themselves by breaking Kest on purpose. It makes each of a list of [mistakes](../tools/xtask/src/stress.rs) in a copy of the source, one at a time, and requires that the tests notice it. For example, one mistake makes the file store skip flushing the disk. Then the test of the file store must report that a promise is broken. Before that, `stress` runs the whole suite and a longer simulation, whose seed you can set with `KEST_SEED`.

When you add a rule to the kernel or a promise to a contract, add the mistake that would break it. Mistakes in the kernel are listed in the runner. Mistakes in a service or driver live beside it in `user/*/mistakes`, with [one file for each](../user/files/mistakes/never-flush-the-disk.txt). The file names what must fail: a promise in a boot scenario, or a [test on the host](../user/inet/mistakes/believe-every-answer.txt). `cargo xtask stress user/files` makes only the mistakes in files whose path contains `user/files`.

## Boot scenarios

A [scenario](../tools/xtask/src/scenario.rs) boots Kest, types commands at its console and checks the output. If Kest stops in an orderly way, the runner also requires that all memory was given back. Then it reads the [page tables](../tools/xtask/src/observe.rs) of the halted machine and compares them with the ELF file of the kernel.

`cargo xtask test guest files` runs only the scenarios whose name contains `files`. It builds only the programs that these scenarios need, so it works while others do not compile. The logs of the last run are in `target/kest/guests/NAME`.

- `checks` runs [a program](../user/check/src/bin/check.rs) that tests what the simulation cannot show, for example that a program crashes if it reads memory of the kernel, and that an interrupt does not change its registers. It also prints how long common operations take. `one-cpu` runs the same checks with a single CPU.
- The `fault-*` scenarios [crash the kernel](../kernel/src/selftest/faults.rs) on purpose and check its [fatal report](architecture.md#fatal-reports). They use the test image, a kernel that is built with extra code for this.

A scenario can add a disk with `device virtio-disk` or `device nvme-disk`. With `4k` after it, the disk only accepts transfers of 4 KiB. With `flush-error`, writes succeed but flushes fail. This finds drivers that report success without flushing. A VirtIO disk can also be `read-only`.

## Compare costs

Passing the test of a contract says nothing about how much work a component does. A scenario with the line `clock counted` starts a machine with one emulated CPU and a clock that advances by one nanosecond with every instruction. So a duration is an amount of work and does not depend on the host. Two runs differ by a few millionths, because the kernel finds out at boot how fast its clock is.

[check-files-cost](../user/files/src/bin/check-files-cost.rs) does the same work with any file store and limits what each part may cost. A store that needs more fails like one that breaks a promise. If a change is worth a higher cost, raise the limit in the same change and say why. `cargo xtask test --against DIR` also shows every cost that changed by a thousandth or more.

A counted cost is good for comparing two versions of the same work, not for predicting time. A real CPU executes several instructions at once, waits for memory and copies long ranges faster than this count suggests. Work that several CPUs could share counts in full, because there is only one CPU. Devices answer in their own time, so such a scenario cannot have any. Measure the time that a change saves with `cargo xtask run --kvm`.

## Write a program

1. Add `user/demos/src/bin/count.rs`.

   ```rust
   //! Counts to its argument.
   #![no_std]
   #![no_main]

   use kest::{println, startup};

   kest::main!(main);

   fn main() -> u64 {
       let text = core::str::from_utf8(startup::arguments()).unwrap_or("");
       let last: u64 = text.parse().unwrap_or(3);
       for number in 1..=last {
           println!("{number}");
       }
       0
   }
   ```

2. Run `cargo xtask run` and type `count 5`, or run it in place of the shell with `cargo xtask run count`.

Neither the kernel nor the runner changes. `cargo xtask run` offers every program but the tests, which are those whose names start with `check`. A bundle holds at most [48 files](../abi/src/bundle.rs). The [runtime library](../user/kest/src/lib.rs) wraps every kernel object. The [`lines` program](../user/demos/src/bin/lines.rs) shows how to use a granted file and the [console driver](../user/console/src/main.rs) how to serve clients.

## Run a Linux program

`linux` holds ordinary Rust programs that the runner builds for Linux and puts into the bundle. Run `cargo xtask run` and type `with bundle,random linux hello-linux`. `with` names what the shell passes on. After `linux -v` the server reports every call that it does not know.

A program named `check-*` also runs on the host during `cargo xtask test host`. What it expects of Kest must therefore be true of Linux. Give each case a unique name within its program. The full suite requires the same cases on Linux and Kest.

Extend [check-linux](../linux/src/bin/check-linux.rs), [check-linux-files](../linux/src/bin/check-linux-files.rs), [check-linux-processes](../linux/src/bin/check-linux-processes.rs) or [check-linux-fork](../linux/src/bin/check-linux-fork.rs) when you add a call, and see it pass on the host first.

[foreign.txt](../linux/foreign.txt) lists programs that others have built. The tests download each once, verify its SHA-256 on every use and run it unchanged. Kest does not contain them, so `cargo xtask run` does not offer them. [check-linux-shell](../linux/src/bin/check-linux-shell.rs) runs scripts with the shell of BusyBox and expects the same text and exit codes on the host and on Kest.

`cargo xtask run` keeps its disk in `target/kest/disk.raw`. Delete that file to start with an empty one. Tests always use fresh disks.

## Write a driver or service

1. Pick a [contract](architecture.md#contracts) and implement its trait: `Disk` for block, `Card` for net, `Network` for inet, `Store` for files or `Source` for random. The contract's `serve` function answers clients and has checked every request before your code sees it.
2. Add the program to a crate in `user`. A driver starts from its [PCI function](../user/kest/src/pci.rs). [`virtio.rs`](../user/kest/src/virtio.rs) helps with any VirtIO device, and [virtio-random](../user/random/src/bin/virtio-random.rs) is the smallest complete driver.
3. Put a scenario beside it that runs the contract's test. The [runner](../tools/xtask/src/scenario.rs) finds every file in `user/*/scenarios` and describes the format. It can attach [these devices](../tools/xtask/src/qemu.rs).

   ```text
   # The reference provider keeps every promise of the block service.
   main check-block 2048
   service block ramdisk - 2048
   expect checks passed=
   code 0
   ```

   A file store also gets a scenario that [limits its cost](../user/files/scenarios/files-treefs-cost.txt), and a host test that opens a [saved disk](../user/files/src/treefs/saved-disk.txt). People keep their disks when the store changes, so each version has to read what the ones before it wrote. When you introduce a new format, save a disk of it and keep the old one.

4. Run it with `cargo xtask test guest NAME`. If the crate has a library, `cargo xtask test host` also runs its tests on the host. A test that uses random requests prints a seed when it fails. Add the seed to the arguments of `check-files` or `check-block` to repeat them.

Compare your provider with each promise in the contract as well, because the test [may not catch every broken one](architecture.md#known-gaps).

Outside its own directory the change touches at most `Cargo.lock`. To have `cargo xtask run` start the service too, change [services.txt](../user/init/services.txt). That machine has a VirtIO disk, a VirtIO network card and a device for random numbers. A device that the runner cannot attach yet is a change to the reference machine, so ask first. If anything else seems to be needed, the contract is missing something. Raise that instead of working around it.

## Diagnose a failed boot

A failing scenario prints the console text and the emulator's own messages. If the boot did not end, it also prints where each CPU was. An address from `0xffffffff80000000` up is in the image, and any other is in the firmware, the loader or a program. Save `serial.log`, `registers.json` and the matching image from `target/kest` before you retry.

### Locate a fatal report

```sh
cargo xtask locate target/kest/guests/NAME/serial.log target/kest/kernel.elf
```

For a `fault-*` scenario the image is `target/kest/test-image.elf`. The command compares the build ID in the report with the image and prints the source line of the saved instruction. Panics already name their location. Double faults and machine checks save no usable address.

### Use a debugger

`cargo xtask debug` boots paused and prints the GDB command for another terminal. Set `break kest_kernel::run` and enter `continue` to stop after the switch.
