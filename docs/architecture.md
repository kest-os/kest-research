# Architecture

When you type `lines < sample` at the Kest prompt, the shell gives [lines](../user/demos/src/bin/lines.rs) a read-only copy of one file. The program prints `4 9 47`, the number of lines, words and bytes. It can read `sample` without access to the disk or the other files loaded at boot.

[Find the code](#where-the-code-is) · [Boot](#boot) · [Services](#contracts) · [Linux programs](#linux-programs) · [Kernel](#inside-the-kernel) · [Known gaps](#known-gaps)

## Where the code is

| Directory | Purpose |
| --- | --- |
| [abi](../abi/src/lib.rs) | Calls and data layouts shared by the kernel and programs |
| [kernel/core](../kernel/core/src/kernel.rs) | Kernel decisions in safe Rust |
| [kernel/src](../kernel/src) | Boot, interrupts and the code that carries out those decisions on x86-64 |
| [user](../user) | Native programs, including the shell, services and drivers |
| [user/kest](../user/kest/src/lib.rs) | The library that programs use to call the kernel and each other |
| [linux](../linux) | Programs built for Linux that also run on Kest |
| [tools/xtask](../tools/xtask) | The runner that builds Kest, boots QEMU and checks the results |

The [workspace](../Cargo.toml) uses no third-party crates.

## Objects

A program starts with a set of **handles**. A handle is a number that names an object in that program's address space. Its rights say what the program can do with the object. The shell can give a child a handle with fewer rights than the shell has.

| Object | What it does |
| --- | --- |
| Budget | Limits memory, objects and CPU time for a group of programs |
| Space | Holds an address space and the handles its threads share |
| Thread | Runs code in a space |
| Channel | Carries requests, replies and signals |
| Memory | Lets programs map pages or device registers |
| Device | Gives access to I/O ports, an interrupt or the machine itself |

Programs invoke [kernel calls](../abi/src/lib.rs) with `syscall`. If the kernel refuses a call, it leaves the objects unchanged.

### Budgets

Start `greedy` at the prompt. It takes all the memory it can get, yet the shell still has room to run. The [shell](../user/shell/src/program.rs) reserves half its remaining memory, objects and CPU shares for each new job. The [kernel](../kernel/core/src/kernel/budgets.rs) sets those resources aside immediately.

When you press Ctrl-C, the shell destroys the foreground job's budget. The kernel stops every thread in that budget and its children, even if the program never calls the kernel. It removes their memory from every space that mapped it and returns the resources to the parent budget.

### Time

The [scheduler](../kernel/core/src/kernel/schedule.rs) divides CPU time into 1,000 shares. Each share lasts 20 microseconds per round, so 100 shares give a budget 2 milliseconds. Idle budgets leave time for others. A budget with no shares runs on its parent's time. Starting more threads doesn't increase a job's share.

If a service is waiting for a request, it can finish the caller's turn. If the request has to wait in the channel, the service handles it on its own time. See [limits on several CPUs](#known-gaps).

### Memory

The kernel allocates and clears [memory](../kernel/core/src/kernel/spaces.rs) when a program requests it. If the request exceeds the budget, the program gets an error immediately.

To load code, a program writes it, removes the writable mapping and then maps it for execution. The kernel forbids simultaneous write and execute access, even through separate mappings.

### Channels

A program calls a service through a [channel](../kernel/core/src/kernel/channels.rs). A request carries four numbers and at most one handle. The sending thread holds the message until delivery, then waits for the reply.

For example, a client puts file contents in memory and tells the file store where to write them. The store asks the kernel to copy the bytes. If the client has already reclaimed the memory, the copy fails and the store keeps running.

| Result of the kernel call | What the caller knows |
| --- | --- |
| Success | The service replied. Check its reply for errors. |
| `Lost` | The service took the request and stopped before replying. A write may have happened. |
| Other kernel error | The service never received the request. |

After `Lost`, check the file before retrying an append. Otherwise the same line could appear twice.

A **badge** is a number attached to a handle. The service sees it on each call. The shell gives jobs distinct badges so a service can tell them apart. The [console](../user/kest/src/console.rs) lets only the foreground reader take input.

A channel also carries 64 signal bits. A driver can wait for interrupts and calls on the same channel. When both are pending, the kernel alternates between them. The receiver can set a deadline. A caller waiting for a reply can't.

## Boot

Limine loads the kernel and a [bundle](../abi/src/bundle.rs) of programs. This lets the kernel start a program before any disk driver is running.

The kernel [checks the loader's memory map and CPU list](../kernel/src/boot.rs). It accepts up to [64 GiB of RAM](../kernel/core/src/inventory.rs). It reserves memory for page tables and objects, switches to its own stack and page tables, then starts the first program and the other CPUs.

### The first program

The kernel gives [init](../user/init/src/main.rs) handles to the machine, the bundle and a budget with the remaining memory. Programs find their initial handles by name on a read-only [startup page](../abi/src/startup.rs).

Init starts the console driver, the PCI service when needed, the listed services and finally the shell.

The [shell](../user/shell/src/main.rs) runs one foreground job and up to eight background jobs. The `with` command grants access to additional services or the bundle. The shell can ask init to restart a service.

### Services

A service is a program that answers requests from other programs. In [services.txt](../user/init/services.txt), `files:block treefs -` gives TreeFS a channel to the disk driver. Moving the line above the driver changes nothing about access. Init creates all the channels before starting the listed services.

A service gets a channel to each [peer it names](testing.md#limits-and-contracts). A client of `files` must name `block` separately to call the driver itself. Each service also gets the console and a channel to receive requests. A driver gets access to its assigned PCI function. The main program, normally the shell, gets all listed services.

If a service exits, init reuses its channel for the replacement. Undelivered calls can reach the replacement. A caller whose request was already delivered gets [`Lost`](#channels).

If a service fails nine times without running for more than a minute between failures, init stops restarting it. Clients then get `Gone`. Init cannot restart a client that needs the missing channel.

A deliberate restart doesn't count as a failure. When a service stops, init also excuses the next exit of each service that lists it directly. For example, replacing the disk driver can make the file store exit. That exit doesn't count against the store's restart limit.

The machine stops if init, the shell or the PCI service exits, or if init gives up restarting the console. Init avoids waiting on services, even to print a message. Otherwise it could get stuck waiting for the very service it needs to restart.

## Contracts

A contract describes what a client can rely on when it switches providers. Every block driver reads and writes sectors. A client can ask how many sectors a disk holds, whether it accepts writes and whether its contents survive a restart.

Each module below defines the promises, client code and server loop. The same test runs against each provider. A passing test covers only the cases it tries.

| Contract | Test | Providers |
| --- | --- | --- |
| [block](../user/kest/src/block.rs) | [check-block](../user/blocks/src/bin/check-block.rs) | [ramdisk](../user/blocks/src/bin/ramdisk.rs), [virtio-block](../user/blocks/src/bin/virtio-block.rs), [nvme](../user/nvme/src/main.rs) |
| [net](../user/kest/src/net.rs) | [check-net](../user/net/src/bin/check-net.rs) | [virtio-net](../user/net/src/bin/virtio-net.rs) |
| [inet](../user/kest/src/inet.rs) | [check-inet](../user/inet/src/bin/check-inet.rs) | [inet](../user/inet/src/bin/inet.rs) |
| [files](../user/kest/src/files.rs) | [check-files](../user/files/src/bin/check-files/main.rs) | [treefs](../user/files/src/bin/treefs.rs) |
| [random](../user/kest/src/random.rs) | [check-random](../user/random/src/bin/check-random.rs) | [virtio-random](../user/random/src/bin/virtio-random.rs) |

### Files

The file store keeps the last successful sync on disk. If a sync was in progress when the store stopped, the next store finds either the previous state or the new one. A volatile disk such as `ramdisk` loses its contents when its driver exits.

To give a job just one directory, use `files=home` in place of `files` in the [notes example](../README.md#save-a-note). The shell starts [within](../user/files/src/bin/within.rs), which creates the directory if needed and presents it as the root. The client and file store both use the usual files contract.

### How much can a project save?

By default every directory shares the whole store. To limit a project, add its top-level directory name, entry limit and block limit to the TreeFS line in [services.txt](../user/init/services.txt). For example, the [project limits scenario](../user/files/scenarios/files-project-limits.txt) uses these settings.

```text
files:block treefs - writer:1:1 other:2:3
```

At the prompt, `with files limits writer` shows how much of each limit is in use. The `jobs` command shows the grants of each background job. A job with `files=writer` sees only that directory. A job with `files` can use the whole store and ask about any project.

Every job writing under `writer` shares one entry and one 4 KiB block. The project directory itself is free. Each file or directory below it costs one entry. Round each file's length up to whole blocks, including gaps. A removed file still counts until its last reader closes it. Relaunching a job leaves its saved files charged. A new store counts the files from the last sync.

TreeFS accepts up to 16 distinct project names. Choose names without spaces, slashes or colons. A regular file with the same name prevents startup. Project directories stay in place, and moves across project boundaries fail. Lowering a limit leaves existing data readable. Delete or shorten files to make room.

## Linux programs

In the [notes example](../README.md#save-a-note), the shell starts [linux](../user/linux/src/main.rs). It grants access to the bundle, random numbers and the file store. The `linux` program loads `notes-linux` from the bundle into a **foreign space**.

When a thread in that space executes `syscall`, the kernel pauses it and forwards the call to `linux`. This program reads the thread's registers, handles the request and sends back the result. Only `linux` needs to understand Linux system calls.

Kest runs some x86-64 Linux executables that need no shared libraries.

- **Files.** The file store appears at `/`, the bundle at `/bin` and devices such as `null` under `/dev`. After a store restart, access through old open files fails with an I/O error. The next `fsync` [reports lost changes](../user/linux/src/losses.rs).
- **Processes.** Programs can use `fork`, `execve`, `posix_spawn`, pipes and signals. After `fork`, parent and child [share memory](../user/linux/src/regions.rs) until one writes. Processes from one launch share a budget and stop when the initial process exits.
- **Terminal.** Programs can read [lines or single keys](../user/linux/src/terminal.rs). Ctrl-C stops the whole foreground job. Linux job control is unavailable.

When two launches [try to create the same new file](../linux/src/bin/check-linux-create.rs) with `O_CREAT | O_EXCL`, one succeeds and the other gets `EEXIST`. Creating the file leaves it unlocked. Other programs can still open it.

The file store decides who can [lock a file](../linux/src/bin/check-linux-lock.rs). While one launch holds an exclusive `flock`, another gets `EWOULDBLOCK` if it asks without waiting. The lock lasts until the holder unlocks the file, closes the last descriptor for that open file or stops. Locks are advisory. A program can still read and write without taking one.

If another launch [replaces a document](../linux/src/bin/check-linux-replace.rs), an open reader can still read the old version. Opening the same name gives you the replacement. Removing the name also leaves existing readers working until the last close. A job limited to one directory loses access if the file moves outside it.

### Differences from Linux

After removal or replacement, an open file still supports reads, seeks and size queries. Writes to the old file fail with `ENOENT`.

The file store chooses where each append starts. Two launches can [append to the same file](../linux/src/bin/check-linux-append.rs) without overwriting each other. Each call appends up to 64 KiB, including all buffers in a `writev` call. Check how many bytes were written. Another writer can append before your next call.

- There are no hard links, symbolic links, sockets or shared file mappings. A private mapping copies the file.
- A thread receives a signal on its next system call or fault. A thread that only computes can miss it indefinitely.
- The clock starts in 1970. Per-process CPU time includes the other processes in the same launch.
- Programs run as `root`. Changing file permissions reports success but has no effect.
- Unknown calls return `ENOSYS`. The server rejects unsupported options. Its `-v` option reports unknown calls.

## Inside the kernel

[Core](../kernel/core/src/kernel.rs) decides which thread to run, when to wait for an interrupt and when to stop. It uses the [hardware interface](../kernel/core/src/hardware.rs) to read the clock, access memory and devices, and wake CPUs. The [image](../kernel/src/machine.rs) implements that interface on a PC. The [simulator](testing.md#simulate-the-kernel) implements it for host tests.

A [lock](../kernel/src/lock.rs) lets only one CPU at a time change kernel state. Programs can run in parallel on up to 32 CPUs. To give other CPUs a turn during a large allocation, the kernel clears at most 64 pages per event.

### When a program or the kernel crashes

When a program starts a child, it can name a channel for exit and fault reports. The program that handles these reports acts as the child's **supervisor**.

If a thread touches unmapped memory, the supervisor can end the program or let the thread retry. The shell ends `crash`. The Linux server can map a missing page and resume the thread. Without a supervisor the fault ends the thread.

A fault in the kernel stops the machine with a [fatal report](#fatal-reports).

## Address spaces

Programs use the lower half of the address space. Only the kernel can use the upper half, whose [layout](../kernel/core/src/layout.rs) is the same in every space.

| Start address | Contents |
| --- | --- |
| `0xffff800000000000` | Direct map of the memory the kernel manages |
| `0xffffffff00000000` | Interrupt controller registers |
| `0xffffffff00200000` | Stacks for CPUs after the first |
| `0xffffffff80000000` | Kernel code, constants and data |

The direct map lets the kernel reach physical memory without creating a new mapping each time. It excludes the kernel image so there is no writable path to read-only code. An unmapped page beside each stack catches overflow.

### Giving memory to someone else

CPUs remember which 4 KiB block of physical memory (a **frame**) backs each virtual page. A CPU can keep using that translation after the kernel removes the mapping. If the kernel gave the frame to another program now, the old owner could still read it.

Before reusing a frame, the kernel makes all CPUs leave user page tables and discard cached translations. The simulator deliberately keeps stale translations to catch premature reuse.

## Devices

The machine handle lets a program grant access to I/O ports, interrupts and device registers. Each interrupt has one owner. The kernel masks it until the driver is ready for another.

### PCI

The [PCI service](../user/pci/src/main.rs) finds devices and gives each [driver](../user/kest/src/pci.rs) access to its device's registers, interrupts and buffers.

A device can keep writing after its driver crashes. The PCI service owns the buffers so they remain allocated until the device stops. When the driver exits, init asks the PCI service to stop the device before reusing its memory. If the PCI service dies, Kest shuts down.

The hardware doesn't restrict those writes to the assigned buffers. A driver can program its device to overwrite any memory, so Kest [trusts these drivers](design.md#what-is-trusted).

## Network

Native programs use [inet](../user/inet/src/bin/inet.rs) to ping a machine, exchange UDP datagrams or open an outgoing TCP connection. Several clients share one network driver. A client can ask for notification when data arrives.

[lookup](../user/names/src/bin/lookup.rs) uses the [names library](../user/names/src/lib.rs) to ask a DNS server for an IPv4 address over TCP. The caller supplies the server address. [get](../user/web/src/bin/get.rs) fetches pages over plain HTTP and [replaces terminal control characters](../user/web/src/text.rs) before printing them.

The [protocol code](../user/inet/src/host.rs) takes packets, requests and time as inputs. Host tests connect two copies and simulate loss, duplication, delay and damage. Both copies could share a bug, so other tests use hand-written packets and compare behaviour with QEMU's TCP implementation.

## The reference machine

The [runner](../tools/xtask/src/qemu.rs) boots a QEMU PC with four x86-64 CPUs, 256 MiB of RAM, UEFI firmware and a serial console. Its network is local to QEMU. The interactive machine has a VirtIO disk, network card and random number device.

## Records

The kernel writes lines beginning with `kest: ` to the serial port. Each such line is a record. After a clean shutdown the `stop` record should end with `held frames=0 objects=0`. A nonzero count means resources remain allocated.

### Rejections

If the machine or loader can't meet a boot requirement, the kernel writes a `reject` record with a [named reason](../kernel/core/src/reject.rs) and halts.

### Fatal reports

On a kernel panic or CPU exception, one CPU writes a [fatal report](../kernel/src/fatal.rs) and stops the others. Use the build ID to [match it to the image](testing.md#locate-a-fatal-report). A panic includes the source location but omits the message.

## Known gaps

- **Failure recovery.** A caller can wait indefinitely for a service that never replies. Some [service failures](#services) stop the machine.
- **Storage.** TreeFS has [1,024 slots](../user/files/src/treefs/format.rs) for files and directories. The [project limits](#how-much-can-a-project-save) reserve no space. Projects share disk overhead and an unrestricted job can fill the store. [Separate Linux launches](#differences-from-linux) can also lose concurrent writes.
- **Devices.** Kest can't confine [device writes](#pci) to a driver's buffers.
- **CPU time.** Concurrent kernel calls contend for one lock. Time spent waiting counts against the waiting program. On several CPUs a busy job can leave another budget with less than its share.
- **Network access.** A client of `inet` can use any reachable address or free port. Direct access to the network card also lets a program send raw packets and disrupt traffic. DNS answers lack encryption and authentication.
- **Connections.** There are no incoming TCP connections or TLS. [TCP](../user/inet/src/tcp.rs) allows only two full segments in flight. Connections can stall when the path requires smaller packets. The service ignores network error reports and sends no error for an unused UDP port.
- **Test coverage.** [Deliberate mistakes](testing.md#prove-that-the-tests-notice) show which defects the tests catch. Passing the random service tests can't establish unpredictability. Only the file store has [cost limits](testing.md#compare-costs).
