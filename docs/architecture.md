# Architecture

This document explains how the kernel in this repository works and why it is shaped the way it is. For exact formats, limits and lists it links to the code that defines them.

## At a glance

Kest boots on one emulated machine, takes ownership of physical memory, moves onto its own stack and page tables, reports what it found and halts.

```text
UEFI firmware
  └─ Limine                    loads the image and the bundle
       └─ _start               first instruction, on the loader's stack and page tables
            └─ enter           serial port, exception handlers, memory bootstrap
                 └─ switch     pivot to the kernel's stack, load the kernel's root table
                      └─ run   check the new address space from the inside, report, halt
```

The kernel runs on a single CPU with hardware interrupts masked (disabled). Nothing runs concurrently, and nothing ever returns to an interrupted context.

The loader hands the kernel one file besides the image: the **bundle**. Its contents do not matter to the kernel. What matters is that the kernel receives it, verifies it and maps its own copy read-only.

## Decide, then act

The kernel is two crates, split by one rule. **Decisions are made in safe, portable code. The image only carries them out.**

| | `kest-kernel-core` | `kest-kernel` |
| --- | --- | --- |
| Contains | Pure calculations over plain values | Entry code, CPU and device access |
| `unsafe` | Forbidden | Allowed, with a stated reason for every use |
| Runs on | The host and the reference machine | The reference machine only |
| Tested by | Unit tests on the host | Scenarios in QEMU |

Each decision has a counterpart that acts on it:

| Core decides | The image acts |
| --- | --- |
| [`limine`](../kernel/core/src/limine.rs): is the loader's handoff acceptable, and which pointer may be followed next | [`limine`](../kernel/src/limine.rs): read the words out of loader memory |
| [`inventory`](../kernel/core/src/inventory.rs): which frames may be used | [`memory`](../kernel/src/memory.rs): hold the memory map and the extents in static storage |
| [`frames`](../kernel/core/src/frames.rs): which frame an allocation takes, and who owns it | [`memory/window`](../kernel/src/memory/window.rs): clear that frame |
| [`paging`](../kernel/core/src/paging.rs): every entry of every page table | [`memory/space`](../kernel/src/memory/space.rs): write the entries and read them back |
| [`paging::transition`](../kernel/core/src/paging/transition.rs): is it safe to leave the loader's address space | [`arch`](../kernel/src/arch/x86_64/mod.rs): sample the CPU, pivot the stack, load CR3 (the root-table register) |

A result from core grants nothing by itself. The image must still establish what no calculation can: that the memory it is about to touch exists, is mapped and is exclusively owned. Every `unsafe` block states how it knows.

The split also makes the suite fast and thorough. Host tests check those decisions exhaustively against naive models in milliseconds, including each way the kernel can reject a loader's handoff. The QEMU scenarios only have to confirm that the image applies them on the reference machine.

## Boot

**`enter`** runs on the loader's stack and page tables. It initialises the serial port, installs the kernel's segment, task-state and exception tables, and writes the first record. From then on any fault produces a [fatal report](#fatal-reports).

**Memory bootstrap** then takes ownership of memory. Any failure in it is a [rejection](#rejections).

1. Read the handoff. Core checks the protocol revision and CPU state first, and approves each loader pointer before the image follows it. The image copies the memory map into static storage so nothing kept borrows from loader memory.
2. Compute the inventory. Core validates the whole map and turns its usable RAM into a list of extents.
3. Create the pool over those extents.
4. Build the address space. The image claims eight frames from the pool, all or none. It copies the bundle into one and writes seven page tables into the others. It then reads every entry back, and core compares the plan with the loader's active mappings: every page that stays mapped must point to the same frame with matching permissions under both root tables. On any mismatch, all eight frames return to the pool.

**`switch`** moves to the boot stack inside the image and loads the new root table. Nothing from the loader's stack or address space is used again.

**`run`** checks that the CPU is on the expected root table and boot stack, and that the window is empty. It also checks that the bundle reads back through its new mapping with the checksum computed before the switch. It then allocates and releases one frame to prove that clearing through the window works, reports and halts.

## Memory

### Frames

The [pool](../kernel/core/src/frames.rs) keeps one bit per frame it manages and gives three guarantees.

- **Unique ownership.** An allocation returns a token that cannot be copied. Releasing consumes it, so a frame cannot be freed twice, or freed by someone who does not own it.
- **Zero on allocation.** The pool marks a frame allocated, has the image clear it, and only then creates the token. No owner ever sees a previous owner's bytes.
- **All or nothing.** A request for several frames returns all of them, or releases every frame it had taken before it reports that the pool is exhausted.

The pool only keeps records. It never touches frame contents, which is why it lives in core and is tested on the host.

### The address space

The kernel address space holds three regions and nothing else: the image, the kernel's copy of the bundle and the window. [`paging`](../kernel/core/src/paging.rs) defines where they are and what every page-table entry contains. Three rules hold for every mapping.

- **Writable or executable, never both.** The [linker script](../kernel/src/arch/x86_64/kernel.ld) separates code, constants and data at page boundaries, and data is never executable.
- **No direct map.** The kernel does not map all of physical memory. A frame is reachable only while something maps it on purpose, so there is no second, writable path to the kernel's own code.
- **Guards stay unmapped.** Each stack lies between pages that are absent from the page tables, so running off either end faults immediately.

The last pages of the image, the tail, hold the kernel's memory state, the window's page table and three stacks, each between guards. The linker script and core both describe this layout, and the kernel refuses to continue at boot if the two disagree.

### The window

Clearing a new frame requires mapping it, and mapping must never need another frame. The window's page table therefore lives inside the image. In [one assembly routine](../kernel/src/memory/window.rs), the kernel writes one entry, flushes the CPU's cached translation, zeroes the page, clears the entry and flushes again. No pointer into the window survives.

Before the switch, bootstrap clears frames through the loader's direct map, using a value that exists only until the switch.

## When things go wrong

The kernel stops in one of two ways. Both end with the CPU halted.

### Rejections

The kernel supports exactly one machine and one loader protocol revision. If the handoff does not match, it writes a `reject` record that names the first mismatch and halts before it uses any memory it could not account for. It never guesses and never continues with partial information. [`reject.rs`](../kernel/core/src/reject.rs) lists every reason.

### Fatal reports

A panic or a CPU exception is fatal. The kernel writes one record and halts:

```text
kest: fatal build=541d19544c13fc84 phase=ready panic at kernel/src/selftest/faults.rs:101:28
kest: fatal build=541d19544c13fc84 phase=ready exception vector=14 rip=ffffffff800002c0 error=00000003 cr2=ffffffff80000000
```

[`fatal.rs`](../kernel/src/fatal.rs) is built so that a report is still possible when little else works.

- **One report only.** The panic handler and the exception entry claim the reporter with a single atomic exchange. Whoever comes second halts silently, so a fault inside the fatal path cannot loop or interleave output.
- **No formatting machinery.** A panic prints its location and never its message, which could run arbitrary code.
- **Dedicated stacks.** Double faults (faults during fault delivery, such as stack overflow) and non-maskable interrupts switch to their own stacks, so a report still works when the interrupted stack is unusable.
- **A bounded serial port.** Every record has a fixed budget of polls. If the port stops accepting bytes, the kernel halts.

## Records

Everything the kernel says is a line on the serial port that starts with `kest: `. The runner judges a boot by these records, so their format is an interface. Its definition is the code that accepts them, [`guest.rs`](../tools/xtask/src/guest.rs).

Three records are final: `halt`, `reject` and `fatal`. After each of them the kernel does nothing but halt, and the runner asks the emulator to confirm that it did.

## The reference machine

Kest supports one machine and refuses to boot on anything else. [`qemu.rs`](../tools/xtask/src/qemu.rs) defines it: QEMU's `q35` board under software emulation, one CPU, 256 MiB of RAM, UEFI firmware and a serial port, started by the Limine loader.

Supporting exactly one machine is a choice. Every limit the kernel has is checked, not assumed: a different CPU state, more memory or an unexpected answer from the loader is a rejection with a name, never a code path that nobody has tested. [`machine.rs`](../kernel/core/src/machine.rs) holds the CPU state the kernel requires.
