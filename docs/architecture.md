# Architecture

The kernel owns memory, page tables, interrupts and the choice of who runs. Everything else happens in programs. This describes what works today, measured against the [design](design.md). The [known gaps](#known-gaps) are listed at the end.

## Where the code is

| Directory | What it holds |
| --- | --- |
| [abi](../abi) | The numbers and layouts that programs and the kernel share, such as the [calls](#objects). |
| [kernel/core](../kernel/core) | Every decision of the kernel, in Rust without `unsafe`. The tests run it on the host with a [simulated machine](../kernel/core/src/kernel/tests/machine.rs). |
| [kernel](../kernel/src) | The rest of the kernel, which carries out those decisions on the CPU. |
| [user](../user) | The [library](../user/kest/src/lib.rs) for programs, the [first program](#the-first-program), the shell, the drivers and [services](#contracts), the [server for Linux programs](#linux-programs) and small programs to try. |
| [linux](../linux) | Programs built for Linux, which Kest runs unchanged. The tests also [download others](../linux/foreign.txt). |
| [tools/xtask](../tools/xtask) | `cargo xtask`, which builds everything, boots it in QEMU and checks the result. |

Kest uses no crates from other people.

## Objects

Programs act on kernel objects through handles. A handle belongs to one space, names one object and carries [rights](../abi/src/lib.rs) that only ever shrink. Its badge tells a receiver which client is calling. [Calls](../abi/src/lib.rs) use the `syscall` instruction. A refused call changes nothing.

| Object | What it is |
| --- | --- |
| Budget | A part of the frames, objects and CPU time of a parent. |
| Space | An address space and the handles its threads may use. |
| Thread | One flow of execution in a space. |
| Channel | Where calls and signals arrive. |
| Memory | Pages that can be mapped into several spaces, or the registers of a device. |
| Device | A port range, an interrupt, or the machine handle that claims these and device registers. |

### Budgets

Every object, page, page table and saved register belongs to exactly one [budget](../kernel/core/src/kernel/budgets.rs). Creating a budget moves its whole limit out of the parent. A charge that fits therefore never fails because another program used the memory, and the kernel never has to choose a victim.

A budget can also have a share of the [CPU](#time), which moves out of the parent in the same way. Destroying a budget stops everything in it, including child budgets, and returns all of it. That works without help from the programs inside. Memory that such a program shared with others disappears from their spaces too, because its payer is gone.

### Channels

A [call](../kernel/core/src/kernel/channels.rs) carries four words and at most one handle, which moves to the receiver. The caller holds its own message while it waits, so the kernel stores none and cannot run out of room for them. Larger data goes through shared memory.

Only the space that took a call can answer it, and only once. The reply token stops working after use, even if the same thread calls again. A caller always learns how its call ended.

| Result | What it means |
| --- | --- |
| Success | The receiver answered. |
| `Lost` | The receiver took the call and ended without answering. It may have acted. |
| Any other error | The receiver never saw the call. |

Signals are bits that accumulate until someone receives them. Interrupts arrive as signals. The end of a program and its faults arrive as messages to its supervisor. One receive therefore covers everything a program can wait for, with an optional deadline.

### Memory

[Memory](../kernel/core/src/kernel/spaces.rs) is allocated and cleared when it is created. An access to a mapped page never waits, and fails only once the budget that pays for the page has ended. No memory object is writable and executable at the same time, in one mapping or across several. A launcher writes code first, removes that mapping and then maps it for execution.

One call copies between two memory objects without mapping either. Services use it to move their clients' data. Whoever created the memory can destroy it at any time, which takes it back from everyone. The copy then fails and the service carries on.

### Time

The CPU time of the machine is divided into 1000 shares. Budgets that have some take [turns](../kernel/core/src/kernel/schedule.rs) of 20 microseconds for each share, so everyone has had a turn after at most 20 ms on one CPU. A budget without a share runs on the turns of the one that it was taken from. More threads or budgets therefore never add up to more time. A share that nobody uses goes to all others in proportion. If a budget ends, the one it was taken from can use its share from the next round of turns on. Threads of one turn change every 5 ms. A budget can use its turn in pieces, so an interrupted thread later gets the rest of it. A thread woken by an interrupt or the clock runs at once on the turn of its own budget, or waits for the next one if that is used up. A caller lends its turn to the receiver until the answer comes. There are no priorities. Work in the kernel and waiting for it are [not charged](#known-gaps) to whoever causes them.

Any CPU may run any thread. One that leaves threads waiting wakes an idle CPU, which wakes the next while more are left. A thread that was just woken first waits [up to 20 microseconds](../kernel/core/src/kernel.rs) for the CPU that woke it, because a client and its service usually take turns and changing CPUs costs more than a call.

### Programs for other systems

A space can be created as foreign. Its threads cannot call the kernel. When one executes `syscall`, it stops, and its supervisor receives a message with the call's number and first arguments. The answer sets the result and lets the thread go on. Together with [registers](../abi/src/registers.rs) and memory that it maps into the space, a supervisor can stand in for another system's kernel. That needs no privilege. The kernel knows nothing about the other system, and a mistake in the supervisor harms only the programs it runs.

### Linux programs

[`linux`](../user/linux/src/main.rs) runs executables built for Linux on x86-64 that need no shared libraries. It is an ordinary program that gets a console, the bundle and the [random service](#contracts), and the file service if its programs may keep files. It never passes these on, so a Linux program can only reach what a [call](../user/linux/src/calls.rs) allows.

- **Memory** is taken when a program first touches it, 256 KiB at a time. The [table of regions](../user/linux/src/regions.rs) is the truth and the kernel's mappings are a cache of it. No page is ever writable and executable.
- **Threads** are kernel threads. The server answers one call at a time, which makes sleeping on a value and waking others safe without further locks.
- **Signals** reach a thread at its next call or fault. A thread that only computes cannot be interrupted.
- **Processes** start others from `/bin`, wait for them, send them signals and talk to them through pipes. With `fork` a new one starts with a copy of its parent's memory. Both use the [same pieces](../user/linux/src/regions.rs) until one of them writes, which copies only the piece that it writes to. With `posix_spawn` and Rust's library it [borrows the memory](../user/linux/src/process.rs) of its parent, which waits until the other has started a program or ended. All of them share one budget and end when the first one does. One that finds no memory left ends alone.
- **The terminal** shows what is typed and hands over whole lines. A program can [turn off either](../user/linux/src/terminal.rs), as a shell does to edit the line itself. Ctrl-C always stops all of them. There is no job control.
- **Files** and directories in `/` are those of the [file service](#contracts), so what a program syncs survives whatever ends afterwards. `/bin` shows the bundle and `/dev` a few devices such as `null`. If the store is replaced, open files and directories fail with an I/O error. If that lost changes, the next `fsync` of every open file [says so](../user/linux/src/losses.rs). A private mapping is a copy of the file at that moment, whatever happens to the file later, even if it shrinks. Shared mappings are refused.

Programs cannot create links or use a network. Kest does not know how much CPU time a single process used, so the clock for that counts all of them. Removing or replacing an open file fails with `EBUSY`. Kest does not know the date, so the clock that should tell it starts in 1970 at each boot. A call that the server does not know fails with `ENOSYS`. A known one refuses options that it does not know, because ignoring one could lose data. Every program is `root`, so changing a file's permissions succeeds and has no effect.

## Core and the image

[Core](../kernel/core/src/kernel.rs) is a state machine in safe code. The image reports what happened on a CPU, asks what to do next and does it.

```text
Next::Run    -> run a thread until something happens or the deadline passes
Next::Idle   -> wait for an interrupt or the deadline
Next::Stop   -> nothing will ever run again
```

Core reaches the machine only through the [hardware interface](../kernel/core/src/hardware.rs): reach the memory of frames and of devices, read the clock, control interrupts, use ports, and wake or quiesce other CPUs. The image implements it with [real memory](../kernel/src/machine.rs). The host tests implement it with a [simulated machine](../kernel/core/src/kernel/tests/machine.rs). Both run the same decisions.

One event is handled at a time. The kernel runs with interrupts masked and never blocks. Every event, and every question about what to do next, names its CPU.

A [lock](../kernel/src/lock.rs) lets one CPU at a time into core, in the order they arrive. Programs run outside it. The kernel uses up to 32 CPUs. Clearing memory takes far longer than anything else the kernel does, so an event clears at most 64 pages. If more are needed, core tells the CPU to rest until now. Others then have their turn and interrupts are served before it goes on, as part of the turn of the thread that asked. Memory has no handle until all of it is clear.

### Reusing a frame

A CPU can hold a translation after its table entry is gone. Before core gives back a frame that a CPU might still use, it asks the hardware to quiesce: every CPU leaves user page tables, forgets their translations and stays in the kernel until the event ends. The image [interrupts](../kernel/src/arch/x86_64/cpus.rs) each CPU that uses a program's root. That CPU loads the kernel's own root and then waits for the lock. The simulator keeps stale translations until then and fails if one is ever still in use.

## Boot

At `_start` the loader's stack and page tables are active. [`enter`](../kernel/src/main.rs) sets up the serial port and exception handlers. [Preparation](../kernel/src/boot.rs) then builds everything the kernel needs while the loader's mappings last.

1. Check the protocol revision, CPU state and loader pointers. Copy the memory map.
2. Validate the whole map and turn usable RAM into [extents](../kernel/core/src/inventory.rs). RAM may reach up to 64 GiB.
3. Set aside one run of frames for page tables, the pool's bitmap and the object table. The table has room for one object per 16 KiB of RAM.
4. Build the kernel's page tables. Check that both roots back every page of the image with the same frame.
5. Clear the rest of the bundle's last page.
6. Take the other CPUs from the loader. They wait for the kernel's root.

The switch moves execution onto the kernel's own stack and root. [`run`](../kernel/src/main.rs) measures the clocks, gives every remaining frame to the root budget, starts the first program and then lets the other CPUs in. Each sets up its own tables, interrupt controller and stacks. The kernel refuses to go on if one does not arrive. CPUs past the thirty-second stay in the loader's memory, which the kernel never uses.

### The first program

The [bundle](../abi/src/bundle.rs) is one file that the loader places in memory next to the kernel. Its first page describes the first program and lists the other files. The kernel maps that program directly from the bundle and copies only its initial data. It understands no other executable format.

[init](../user/init/src/main.rs) receives handles to its space, the root budget, the machine and the bundle. It gives each driver and service a share of the CPU and the main program most of what is left. It gives the [console driver](../user/console/src/main.rs) the serial port, its interrupt and the receiving end of the console channel, and no other device or service. If the driver ends, init starts another one on the same channel. What was typed but not read is lost with it. Clients can ask for everything else again. The [shell](../user/shell/src/main.rs) receives a console, the bundle, every [service](#services), a way to have init restart one and most of the memory. When it ends, init stops the machine with its exit code.

### Services

The bundle can name [services](../user/init/src/main.rs) for init to start before the main program. Each gets the receiving end of a channel and a client's end of every service before it. If a service ends, init starts another one on the same channel. Calls that wait in the channel reach the new one. A call that the old one had taken fails with `Lost`, so a client knows that its effect is uncertain. If a service ends nine times and never runs for a minute in between, init gives up on it, and its clients then get `Gone`. The console driver has the same limit, but init stops the machine when it gives up on the console. It also stops the machine if the [PCI service](#pci) or the main program ends.

Some services end because a service that they call has ended. The file store does so when its disk driver is replaced, because the last writes may be lost. init does not count such an end, so the file store survives any number of driver replacements.

init never waits for a service, not even to print. Otherwise it could not restart the one it waits for.

A program finds its handles by name in a read-only [startup page](../abi/src/startup.rs). What is not listed there was not granted.

## Address spaces

The lower half of each address space belongs to the program. The upper half is the same everywhere and closed to programs.

| Address | Contents |
| --- | --- |
| `0xffff800000000000` | The direct map: every managed frame, writable and never executable. The bundle appears read-only. |
| `0xffffffff00000000` | Uncached registers of the two interrupt controllers. |
| `0xffffffff00200000` | The stacks of every CPU but the first. |
| `0xffffffff80000000` | The image, with separate code, constants and data. |

The [direct map](../kernel/core/src/layout.rs) leaves out the image and the memory the loader used, so it is no second way to reach the kernel. The image's [tail](../kernel/src/arch/x86_64/kernel.ld) holds the first CPU's three stacks with unmapped guards on both sides: one for ordinary work, one for double faults and one for non-maskable interrupts and machine checks. Every other CPU has the same three.

## Entering and leaving the kernel

While a thread runs, the CPU's entry stack points at the end of the register area in that thread's own frame. An interrupt, a fault or a `syscall` therefore saves the registers [directly into it](../kernel/src/arch/x86_64/entry.s), and the kernel continues on its own stack as if a function had returned. [Core reads arguments](../kernel/core/src/context.rs) from that frame and writes results to it.

Floating-point and vector registers move only when a different thread runs or the CPU has nothing to do, because the thread may continue on another CPU. Loading a selector has no lasting effect: the kernel clears the data selectors on such a switch.

A fault in a program goes to its supervisor, which can end the thread or let it retry. Without a supervisor the thread ends. The supervisor can also read and set the registers of the waiting thread. [The kernel](../kernel/core/src/kernel/registers.rs) clears the bits that a program may not set. A fault in the kernel is [fatal](#fatal-reports).

## Devices

A program with the machine handle can claim port ranges, interrupt lines and device registers and pass them on. Each interrupt line has one holder. The kernel blocks the line when it fires and opens it again when the driver acknowledges it. Device registers can never overlap RAM or the interrupt controllers.

### PCI

Besides init, one [program](../user/pci/src/main.rs) holds the machine. It lends each PCI function to one driver. The [driver](../user/kest/src/pci.rs) receives the function's registers, message interrupts and buffers that the device may write to. It can claim no other device.

The buffers belong to the PCI service, because the kernel cannot stop a device. When a driver ends, init first asks the service to stop the function. Only then are the buffers given back and another driver started. A crashed driver therefore never leaves a device writing to memory that someone else now owns. If the PCI service itself ends, that promise is lost, so the machine stops.

A driver chooses the addresses it gives its device. Without an IOMMU a hostile driver could reach all memory and raise the interrupts of others. It is [trusted](design.md#what-is-trusted) not to.

## Contracts

A contract says what clients of a service may rely on, whichever provider they talk to. It comes with a client, a server loop that checks every request and a test that any provider must pass.

| Contract | Test | Providers |
| --- | --- | --- |
| [block](../user/kest/src/block.rs) | [check-block](../user/blocks/src/bin/check-block.rs) | [ramdisk](../user/blocks/src/bin/ramdisk.rs), [virtio-block](../user/blocks/src/bin/virtio-block.rs), [nvme](../user/nvme/src/main.rs) |
| [net](../user/kest/src/net.rs) | [check-net](../user/net/src/bin/check-net.rs) | [virtio-net](../user/net/src/bin/virtio-net.rs) |
| [files](../user/kest/src/files.rs) | [check-files](../user/files/src/bin/check-files/main.rs) | [treefs](../user/files/src/bin/treefs.rs) |
| [random](../user/kest/src/random.rs) | [check-random](../user/random/src/bin/check-random.rs) | [virtio-random](../user/random/src/bin/virtio-random.rs) |

The written promises are the contract. A test samples them, so passing it is necessary and [not yet sufficient](#known-gaps).

## The reference machine

The [runner](../tools/xtask/src/qemu.rs) starts QEMU's `q35` board under software emulation with four x86-64 CPUs, 256 MiB of RAM, UEFI firmware and a serial port. The kernel checks the [CPU state](../kernel/core/src/machine.rs), the [loader handoff](../kernel/core/src/limine.rs) and the [interrupt controllers](../kernel/src/arch/x86_64/apic.rs) it relies on. `cargo xtask run --kvm` uses the host's CPU instead. No physical machine has been booted.

## Records

The kernel writes to the serial port before the first program starts and after the last one ends. Each of its lines starts with `kest: `.

The `stop` record counts what was not given back after everything has been destroyed. In a correct run it always ends with `held frames=0 objects=0`. A last record says that the machine halts.

### Rejections

If the loader's handoff or the machine does not match what the kernel supports, it writes a `reject` record with a [named reason](../kernel/core/src/reject.rs) and halts.

### Fatal reports

A panic or exception in the kernel ends in [one report](../kernel/src/fatal.rs) with the image's build ID, then halts. An atomic exchange lets only the first caller report. It then halts every other CPU with a non-maskable interrupt. A panic reports its location and never its message. A saved instruction address lets the runner [find the source line](testing.md#locate-a-fatal-report).

## Known gaps

These parts of the [design](design.md) do not hold yet.

- **CPU time.** Mapping or destroying a large object is one event, and every other CPU that needs the kernel waits until it is done. Nobody is charged for the wait. A budget can have less than its share if others use several CPUs at once.
- **Devices.** Nothing confines what a device writes, so a program that drives one is trusted fully.
- **Waiting.** A call has no deadline. If a service takes a request and never answers, only ending the service or the caller ends the wait.
- **Clients.** A service learns nothing when a client ends and keeps the place it had. The file service shows every client the same files.
- **Single points of failure.** The machine stops with init, the PCI service or the main program, which is the shell unless you name another.
- **Evidence.** Each contract's test is known to [reject some providers](testing.md#prove-that-the-tests-notice), which does not show that it rejects all wrong ones. Nobody can test that random bytes are unpredictable, and QEMU never drops a frame. Only the file store has [limits on its cost](testing.md#compare-costs), and nothing measures drivers.
