# Architecture

Kest has a small kernel that hands out memory, CPU time and access to devices. Everything else runs in user-space processes, which Kest calls programs. This page explains how the parts work together. The [design](design.md) says what they are meant to achieve, and the [known gaps](#known-gaps) at the end say where they fall short.

## Where the code is

| Directory | What it holds |
| --- | --- |
| [abi](../abi) | The numbers and layouts that programs and the kernel share, such as the [calls](#objects). |
| [kernel/core](../kernel/core) | Every [decision of the kernel](#inside-the-kernel), in Rust without `unsafe`. |
| [kernel](../kernel/src) | The rest of the kernel, which carries out those decisions on the CPU. |
| [user](../user) | The [library](../user/kest/src/lib.rs) for programs, the [first program](#the-first-program), the shell, the drivers and [services](#contracts), the [server for Linux programs](#linux-programs) and small programs to try. |
| [linux](../linux) | Programs built for Linux, which Kest runs unchanged. The tests also [download others](../linux/foreign.txt). |
| [tools/xtask](../tools/xtask) | `cargo xtask`, which builds everything, boots it in QEMU and checks the result. |

Kest uses no crates from other people.

## Objects

The kernel provides a few kinds of objects. A program can use an object only if it holds a handle to it. A handle is a number that means something in one program only, like the number that `open` returns on Linux. Each handle carries rights, for example to read, to write or to destroy. A program can give another one a handle with fewer rights than its own, but never with more.

| Object | What it is |
| --- | --- |
| Budget | A share of the machine's memory, objects and CPU time. |
| Space | An address space and the handles that its threads can use. Together with its threads it is what Linux calls a process. |
| Thread | Runs code in a space. |
| Channel | Where a service receives calls from its clients. |
| Memory | Pages that several spaces can map, or the registers of a device. |
| Device | A range of I/O ports, an interrupt or the whole machine. The handle to the machine creates the others. |

Programs call the kernel with the `syscall` instruction, as on Linux. The [list of calls](../abi/src/lib.rs) says what each one takes and returns. A call that the kernel refuses has changed nothing, so the program can go on as if it had never made it.

### Budgets

A [budget](../kernel/core/src/kernel/budgets.rs) limits what the programs in it can use together. The shell creates one for each program that you start and gives it half of the memory that the shell has left. That memory is set aside at once. So when a program takes all it can get, as `greedy` does, it uses up its own half and gets an error, while the shell still has the other half. The kernel never promises the same memory twice, so it never has to kill a program because memory ran out.

A new budget is always taken from an existing one, its parent. If a budget is destroyed, everything in it stops, including the budgets that were taken from it. All of its memory goes back to the parent. This is what the shell does when you press Ctrl-C. The program is not asked, so it does not matter what it is doing.

Memory belongs to the budget that paid for it, even if other programs use it too. When the budget ends, that memory disappears from all of them.

### Channels

Programs talk to each other through [channels](../kernel/core/src/kernel/channels.rs). A call sends four numbers and at most one handle, and then waits for the answer. Larger data goes through memory that both sides hold a handle to. To write to a file, for example, a program puts the bytes into such memory and then sends the file store the number of the file, the position and the length.

A service sees with every call which client it comes from, because each client's handle carries a number, its badge. The client cannot change it. init gives a badge to every service that it starts, and the shell gives a new one to every program. So no two clients of a service have the same. A badge can also say what its client may do. The [console](../user/kest/src/console.rs), for example, only lets the program in front read what you type, and only the shell wait for Ctrl-C.

A message stays with the thread that sends it until someone receives it. So the kernel needs no queue that could fill up.

The caller always learns how its call ended.

| Result | What it means |
| --- | --- |
| Success | The receiver answered. |
| `Lost` | The receiver took the call and ended before it answered. |
| Any other error | The receiver never saw the call. |

The difference matters when a service crashes. A client can safely repeat a call that nobody saw. After `Lost` it has to check first, because a write may or may not have happened.

A channel also has 64 signal bits. Setting a bit never waits, so this is how interrupts reach a driver. If signals and calls both wait, they take turns, so neither can hold up the other.

Whoever starts a program can name a channel that gets a message when the program ends or crashes. The program that receives from this channel is called the supervisor. This is how the shell learns that the program you started has ended. One call is therefore enough to wait for clients, interrupts and the end of other programs. It can also have a deadline.

### Memory

The kernel allocates and clears [memory](../kernel/core/src/kernel/spaces.rs) when a program asks for it, not when it is first touched. So a program learns from that call that its budget has run out, and it is not stopped by some later access.

Memory can never be writable and executable at the same time, not even through two mappings. A program that loads another one first writes the code, then removes that mapping and maps the memory again to run it.

A service does not map the memory of its clients. A client could destroy that memory at any moment, and the service would crash at its next access. It uses a call instead that copies from one memory object to another. If the memory is gone, only this call fails.

### Time

CPU time is divided into 1000 shares. Budgets that have shares [take turns](../kernel/core/src/kernel/schedule.rs), and a turn lasts 20 microseconds for each share. With 100 shares, a budget gets 2 ms before the next one has its turn. On one CPU, everyone has had a turn after at most 20 ms. If a budget does not use its time, the others get it.

A budget without shares runs on the turns of the budget that it was taken from. So a program cannot get more time by starting more threads or creating more budgets.

A caller lends the rest of its turn to the service that it calls. A short request therefore does not have to wait for the service's own turn. A thread that waits for an interrupt or a deadline runs as soon as that arrives, unless its budget has used up its turn. There are no priorities.

Any CPU can run any thread. If more threads are ready than a CPU can run, it wakes another one that is idle. But if a thread was just woken by another thread, it [first waits](../kernel/core/src/kernel.rs) up to 20 microseconds for the CPU of that thread. That thread usually stops soon to wait for an answer, and moving to another CPU takes longer than a call.

### Programs for other systems

A space can be created as foreign. Its threads cannot call the kernel. When one of them executes `syscall`, the kernel stops it and sends the number of the call and its first arguments to the supervisor of the space. The supervisor can read and change the registers of the thread. Then it answers with the result, and the thread goes on.

This is how Kest runs [Linux programs](#linux-programs). The supervisor is an ordinary program without special rights. The kernel knows nothing about Linux, and a mistake in the supervisor harms only the programs that it runs.

## Linux programs

[`linux`](../user/linux/src/main.rs) runs programs that were built for Linux on x86-64 and need no shared libraries. When you type `with bundle,random,files linux notes-linux buy milk`, the shell starts `linux`, which then loads `notes-linux`. A Linux program cannot call the kernel, so it can only do what `linux` does for it. And `linux` itself can only use the console and what `with` lists: the files that were loaded with the kernel, random numbers and the file store.

This works today:

- **Files.** `/` shows the files and directories of the file store, or only the [one directory](#contracts) that the shell passed on, `/bin` the files that were loaded with the kernel and `/dev` a few devices such as `null`. If the file store is started again, files that were open fail with an I/O error. If changes were lost, the next `fsync` [says so](../user/linux/src/losses.rs).
- **Processes and threads.** A program can use `fork`, `execve` and `posix_spawn`, wait for its children, send signals and use pipes. After `fork`, both processes use the [same memory](../user/linux/src/regions.rs) until one of them writes to it. All processes that one `linux` command started share a budget and end together with the first one.
- **The terminal.** A program can read whole lines or [single keys](../user/linux/src/terminal.rs). Ctrl-C always stops all of its processes. There is no job control.

This does not work or differs from Linux:

- There are no links and no networking.
- A file cannot be mapped with `MAP_SHARED`. A private mapping is a copy of the file at that moment.
- Removing or replacing a file fails with `EBUSY` while a program has it open.
- A signal reaches a thread at its next system call or fault. A thread that only computes does not notice it.
- Kest does not know the date, so the clock starts in 1970 at every boot.
- The clock for the CPU time of one process counts all of them.
- Every program runs as `root`. Changing the permissions of a file succeeds but has no effect.
- A system call that `linux` does not know fails with `ENOSYS`. It refuses options that it does not know, because ignoring one could lose data. `linux -v` reports the unknown calls.

## Inside the kernel

The kernel has two parts. [Core](../kernel/core/src/kernel.rs) makes every decision, in Rust without `unsafe`. The rest of the kernel tells core what happened on a CPU, asks what to do next and does it:

```text
Next::Run    -> run a thread until something happens or the deadline passes
Next::Idle   -> wait for an interrupt or the deadline
Next::Stop   -> nothing will ever run again
```

Core uses the machine only through a [small trait](../kernel/core/src/hardware.rs). It reads the clock, reaches memory, uses I/O ports, controls interrupts and wakes other CPUs with it. The kernel implements the trait with the [real machine](../kernel/src/machine.rs). The tests implement it with a [simulated one](../kernel/core/src/kernel/tests/machine.rs) that has several CPUs. So the host tests check the same code that runs on the real CPU.

Only one CPU at a time can be in core, because a [lock](../kernel/src/lock.rs) protects it. The kernel handles one event, such as a call or an interrupt, from start to end without a pause. That makes it much easier to check, but CPUs [wait for each other](#known-gaps) when several need the kernel at once. Programs run in parallel. Kest uses up to 32 CPUs.

Clearing a large piece of memory would block the other CPUs for long. The kernel therefore clears at most 64 pages at a time and lets the others in between.

### Giving memory to someone else

A CPU remembers which address leads to which page. So it can still reach a page after the kernel has removed the mapping. If that page already belonged to another program, one program could read or change the memory of the other.

Before the kernel reuses such a page, it therefore interrupts every CPU that is running a program. Each of them forgets what it remembers and waits until the kernel is done. The simulated machine keeps old mappings for as long as a real CPU might, and a test fails if one is used too late.

### When a program or the kernel crashes

If a program reads an address where it has no memory, the kernel stops the thread and sends a message to the program's supervisor. The supervisor can end the program or let the thread try again. `linux` uses the second answer to give programs memory only when they first touch it. Without a supervisor, the thread ends.

A crash in the kernel itself stops the machine with a [fatal report](#fatal-reports).

## Boot

The loader, Limine, reads the kernel and a file with all programs from the boot partition and starts the kernel. The kernel then [prepares](../kernel/src/boot.rs) what it needs.

1. It checks what the loader says about memory and CPUs. If something is wrong or not supported, it [refuses to boot](#rejections).
2. It sets aside memory for its own page tables and for the table of objects, which has room for one object per 16 KiB of RAM. Kest can use up to 64 GiB of RAM.
3. It switches to its own page tables and stack. From then on it needs nothing from the loader.
4. It puts all remaining memory into the first budget, starts the first program and lets the other CPUs in.

### The first program

The file with all programs is called the [bundle](../abi/src/bundle.rs). It is loaded together with the kernel, so programs can start before there is a driver for any disk. The kernel starts only one program from it, [init](../user/init/src/main.rs), and gives it handles to the first budget, the machine and the bundle.

init starts the [console driver](../user/console/src/main.rs), then the drivers and services, and then the [shell](../user/shell/src/main.rs). It gives each one only what it needs. The console driver gets the serial port and its interrupt, for example, and no other device. The shell gets most of the memory and may ask init to restart a service. It can run one program in front, which gets what you type, and up to eight in the background. When the shell ends, init stops the machine.

A program finds its handles by name in a read-only [startup page](../abi/src/startup.rs). It has no other handles.

### Services

A service is a program that answers calls from others, such as a driver or the file store. The bundle [lists the services](../user/init/services.txt) that init starts. Each can call those that were started before it.

If a service ends, init starts it again on the same channel. Clients do not need a new handle. Calls that nobody has received yet reach the new instance, and a call that the old one was working on fails with `Lost`. If a service ends nine times and never runs for a minute in between, init gives up on it, and its clients then get `Gone`. The console driver has the same limit, but init stops the machine when it gives up on the console. It also stops the machine if the [PCI service](#pci) or the shell ends.

Some services end because a service that they call has ended. The file store does so when its disk driver is replaced, because the last writes may be lost. init does not count such an end, so the file store survives any number of driver replacements.

init never waits for a service, not even to print something. Otherwise it could not restart the service that it is waiting for.

## Address spaces

The lower half of each address space belongs to the program. The upper half belongs to the kernel, looks the same everywhere and cannot be used by programs.

| Address | Contents |
| --- | --- |
| `0xffff800000000000` | The direct map: all memory that the kernel manages, one page after the other. |
| `0xffffffff00000000` | The registers of the interrupt controllers. |
| `0xffffffff00200000` | The stacks of every CPU but the first. |
| `0xffffffff80000000` | The kernel's own code, constants and data. |

The kernel uses the [direct map](../kernel/core/src/layout.rs) to reach any page without mapping it first. The direct map leaves out the kernel itself. Otherwise the kernel's code, which is read-only, could be changed through a second address. There is an unmapped page beside every stack, so a stack that grows too large causes a crash instead of overwriting other data.

## Devices

A program that holds the machine handle can create handles for I/O ports, interrupts and the registers of devices, and pass them to drivers. Each interrupt belongs to one driver. After an interrupt the kernel blocks it until the driver says that it is ready for the next one.

### PCI

Most devices are connected through PCI. The [PCI service](../user/pci/src/main.rs) finds them and gives each driver access to one device. A [driver](../user/kest/src/pci.rs) receives the registers of its device, its interrupts and buffers that the device can write to. It cannot use any other device.

A device can write to memory on its own, even after its driver has crashed, and the kernel cannot stop it. So the buffers belong to the PCI service and not to the driver. When a driver ends, init first asks the PCI service to stop the device. Only then are the buffers used for something else. If the PCI service itself ends, nobody can stop the devices safely, so the machine stops.

A driver tells its device which addresses to use, and nothing checks them. A faulty driver could therefore overwrite any memory. Drivers are [trusted](design.md#what-is-trusted) not to do that.

## Contracts

A contract is a list of promises that a kind of service makes to its clients. Every disk driver, for example, promises that reading a sector returns what was last written to it. So a client works with any of them, and a driver can be replaced without changing its clients.

A contract consists of the written promises, a client, a server loop that checks every request and a test for any provider.

| Contract | Test | Providers |
| --- | --- | --- |
| [block](../user/kest/src/block.rs) | [check-block](../user/blocks/src/bin/check-block.rs) | [ramdisk](../user/blocks/src/bin/ramdisk.rs), [virtio-block](../user/blocks/src/bin/virtio-block.rs), [nvme](../user/nvme/src/main.rs) |
| [net](../user/kest/src/net.rs) | [check-net](../user/net/src/bin/check-net.rs) | [virtio-net](../user/net/src/bin/virtio-net.rs) |
| [inet](../user/kest/src/inet.rs) | [check-inet](../user/inet/src/bin/check-inet.rs) | [inet](../user/inet/src/bin/inet.rs) |
| [files](../user/kest/src/files.rs) | [check-files](../user/files/src/bin/check-files/main.rs) | [treefs](../user/files/src/bin/treefs.rs) |
| [random](../user/kest/src/random.rs) | [check-random](../user/random/src/bin/check-random.rs) | [virtio-random](../user/random/src/bin/virtio-random.rs) |

A program can also stand between a client and a provider and use the contract on both sides. [`within`](../user/files/src/bin/within.rs) does that for the file store. It shows its client one directory as if it were the whole store and refuses everything else. The shell starts it when you type `files=PATH` after `with`. Neither the program nor the store notices, so both work unchanged.

The written promises count, not the test. A test only tries some cases, so a provider that passes it can [still be wrong](#known-gaps).

## Network

The service [`inet`](../user/inet/src/bin/inet.rs) connects programs to the network. It is the only client of the network driver, and several programs can use it at the same time. So far it covers Ethernet, ARP, IPv4, UDP, TCP and ping. A program opens an endpoint. With one for UDP or ping, it sends datagrams and takes the ones that have arrived. With one for TCP, it connects to another machine, then writes and reads a stream of bytes. Nobody can connect to Kest yet, so whoever tries is refused with a reset. The service answers all requests at once and never waits for a client. If a program has nothing else to do, it asks the service to tell it when something changes.

The part that [decides what to send](../user/inet/src/host.rs) makes no system calls. Frames, requests and the time come in as arguments, and frames go out through a function. So the tests on the host can connect two copies of it with a simulated cable that loses, repeats, delays and damages frames. Two copies could agree on the same mistake, so other tests use packets that were written by hand, and `check-inet` talks to the TCP of QEMU.

A [connection](../user/inet/src/tcp.rs) keeps what it has sent until the other side confirms it, and what has arrived until the program reads it. There is room for two full segments in each direction. This memory belongs to the service and has a fixed size, so no program can use up the share of another.

A UDP datagram does not say which program it is for, only which port. When a program closes a port and another one opens it, an answer to the first can still arrive at the second. Every machine has this problem. It is unlikely for a port that the service picked itself, because it picks one of 16,384 at random. This also makes it harder for others on the network to forge an answer. The random numbers are made from a secret, which the service gets from the random service when it starts.

A program that knows only the name of another machine uses the library [`names`](../user/names/src/lib.rs), as [`lookup`](../user/names/src/bin/lookup.rs) does. It asks a name server for the address, through a connection of the program itself. So the program needs nothing but `inet`, and an answer that makes the library fail harms only this program. Nothing in Kest knows a name server yet. The user has to give its address, as in `with inet lookup NAME SERVER`.

The program [`get`](../user/web/src/bin/get.rs) prints the source of a web page: `with inet get http://NAME/PAGE NAME-SERVER`. It takes every page for UTF-8 and [replaces](../user/web/src/text.rs) the characters that a terminal would obey instead of showing them. Otherwise a page could delete what is on the screen or pretend to be the shell. It only knows HTTP. Most web sites use it only to say that the page is at an address with `https`, which needs encryption.

Whatever arrives from a network can be wrong, by accident or on purpose. A packet that is cut short, damaged or not supported is dropped, as if it had got lost on the way.

## The reference machine

Kest is tested on one machine, which [QEMU](../tools/xtask/src/qemu.rs) emulates: a PC with four x86-64 CPUs, 256 MiB of RAM, UEFI firmware and a serial port. `cargo xtask run --kvm` uses your own CPU instead of an emulated one.

## Records

Before the first program starts and after the last one has ended, the kernel itself writes to the serial port. Each of its lines starts with `kest: ` and is called a record.

When everything has ended, the `stop` record counts what was not given back. It should always end with `held frames=0 objects=0`. A frame is 4 KiB of physical memory. Any other number means that the kernel has lost track of something.

### Rejections

If the machine or the loader does not provide what the kernel needs, the kernel writes a `reject` record with a [named reason](../kernel/core/src/reject.rs) and halts.

### Fatal reports

After a panic or a CPU exception in the kernel, one CPU writes a single [report](../kernel/src/fatal.rs) and stops all the others. The report names the build and the address of the instruction, so the runner can [find the line in the source](testing.md#locate-a-fatal-report). For a panic it gives the location but not the message.

## Known gaps

Kest does not live up to its [design](design.md) in these points.

- **Several CPUs.** Only one CPU at a time can be in the kernel. This hurts programs that call it all the time: on one computer with `--kvm`, a single CPU made 7.1 million of the simplest calls per second, but four CPUs together made only 2.4 million. Copying, mapping or destroying a lot of memory also keeps the others waiting. While one CPU copied 1 MiB again and again, a simple call on another took 28 microseconds instead of 0.14. The wait counts as CPU time of the program that waits, not of the one that causes it.
- **Fair shares.** A budget can get less than its share if others use several CPUs at once.
- **Devices.** Nothing limits what a device can write to, so a driver has to be trusted completely.
- **Waiting.** A call has no deadline. If a service takes a call and never answers, the caller waits until one of the two is ended.
- **Network.** Every program that may use `inet` can reach every address and take every free port. A connection sends at most 2,920 bytes for each round trip, which is slow if the other machine is far away. If a network on the way only takes shorter packets than Ethernet does, a connection through it can get stuck. `inet` ignores all reports of errors from other machines, so a program only hears that time is up. If nobody has the port that a UDP datagram was sent to, no side is told, although the [standard](https://www.rfc-editor.org/rfc/rfc1122#section-4.1.3) asks for that. The answers of a name server are neither encrypted nor signed, so whoever controls the network on the way can forge them. Only IPv4 addresses are looked up, and no answer is kept for the next time. A program that gets the network card itself, with `with net`, can also send anything. `inet` takes the card back at once, but frames get lost.
- **Disk space.** Nothing limits how many files a program creates or how large they are, so one program can take all the room.
- **Single points of failure.** The machine stops if init, the PCI service or the shell ends.
- **Evidence.** The test of each contract is known to [reject some wrong providers](testing.md#prove-that-the-tests-notice), but others may still pass. No test can show that random bytes are unpredictable, and QEMU never loses a network frame. Only the file store has [limits on its cost](testing.md#compare-costs). Nothing measures the drivers.
