# Architecture

Kest boots on one emulated CPU with maskable interrupts disabled. It takes ownership of physical memory, switches to its own stack and page tables, reports what it found and runs any selected programs before halting.

## What each image runs

The **regular image** runs [a single program](testing.md#run-a-program) without grants, [a prompt](testing.md#try-the-prompt) with two or three supplied commands, or [a project command](#project-input) with its own read service. Only the prompt can read serial input and launch a child. The operator can grant each choice a read-only [input snapshot](#command-input), [buffered output](#program-output) or both. The runner displays the child's output separately from its exit value, fault or deadline.

The **test image** adds [machine checks and fault tests](../kernel/src/selftest). Its [scenarios](testing.md#inspect-a-scenario) include a supervised disk read and grants for files by a fixed set of keys. A [regular prompt search](testing.md#search-at-the-prompt) reads one snapshot through the ordinary command input grant.

## The reference machine

The [runner](../tools/xtask/src/qemu.rs) starts QEMU's `q35` board under software emulation with one x86-64 CPU, 256 MiB of RAM, UEFI firmware and a serial port. The kernel checks the [CPU state](../kernel/core/src/machine.rs) and [loader handoff](../kernel/core/src/limine.rs) it relies on. These checks do not identify the machine or establish support for other hardware.

## Decide, then act

[Core](../kernel/core) makes decisions from plain values so its tests can run on the host. The [image](../kernel/src) reads machine state, acts on those decisions and checks the result.

For example, [paging](../kernel/core/src/paging.rs) computes page-table entries. The [image](../kernel/src/memory/space.rs) writes them and reads them back. A valid plan alone grants no access to memory. The image must establish that the memory exists, is mapped and is exclusively owned.

## Boot

UEFI starts Limine, which loads the image and one file, the **bundle**. The loader's copy of that file is the **module**. By default the bundle is opaque data, even if its contents look like a program.

At `_start` the loader's stack and page tables are still active. [`enter`](../kernel/src/main.rs) initialises the serial port, installs exception handlers and writes the first record. [Memory bootstrap](../kernel/src/memory.rs) then prepares the switch.

1. Check the protocol revision, CPU state and loader pointers. Copy the memory map into the image so the kernel can stop borrowing loader memory.
2. Validate the whole map and turn usable RAM into [extents](../kernel/core/src/inventory.rs). Check any [selected program](#programs) before creating the frame pool over those extents.
3. Claim seven frames for page tables and one frame per bundle page in a single batch. Copy the bundle, leave the final page zero-padded and write the tables. Read back every byte of the copy and every table entry.
4. [Check the transition](../kernel/core/src/paging/transition.rs). Each image page that stays mapped must keep the same backing and permissions. Check the loader's direct map for the frames in use and the current stack. If preparation fails after allocation, return the whole batch.

The switch moves execution onto the kernel's boot stack and loads its root table. [`run`](../kernel/src/main.rs) checks the stack, root table, empty window and bundle checksum. It allocates and releases one frame through the new mappings, prints the boot records and runs any selected program. With a data bundle the [test image](../kernel/src/selftest) runs its checks or triggers a selected fault. With a selected program it first [stops a built-in loop](#forced-stops).

## Programs

Setting [`module_string: program`](https://github.com/Limine-Bootloader/Limine/blob/v12.12.0/CONFIG.md) in the loader configuration selects a KEX1 program. The other selections are [`module_string: native`](#native-working-memory), [`module_string: result`](#result-handoff), [`module_string: session`](#interactive-prompt) and [`module_string: project`](#project-input). Kest rejects unknown nonempty module strings. [Core](../kernel/core/src/program.rs) checks the eight-byte header for `KEX1` followed by a little-endian 32-bit code length. The code must be nonempty, fill the rest of the file exactly and fit with its header in one page.

Headers stay in the bundle. The selection and validated code and input ranges cross the switch as metadata.

Kest sets a six-frame allowance for each KEX1 launch. The allowance reserves no memory. Before taking or clearing any frame, core compares the [number of private frames](#program-address-space) with the allowance. An exact fit can proceed. A larger request fails with `memory-limit` even if the pool is also short. If the request fits but the pool runs out, the pool returns every partial claim and Kest reports `pool-exhausted`.

The `program` record gives the code length in bytes, frames required, limit, free count before the request and frames claimed. A refusal reports `claimed=0` and the reason. It ends the launch before preparation. The [launch check](testing.md#inspect-a-scenario) verifies that a refusal leaves the pool unchanged.

### Program address space

[Core](../kernel/core/src/paging/user.rs) computes a private root table with two branches. The upper branch shares the kernel's tables with user access disabled, so exception handlers and their stacks stay reachable by the CPU. The lower branch exposes only two pages to the program.

| Virtual address | Use | Program access |
| --- | --- | --- |
| `0x1000` | Code, starting at the entry point | Read and execute |
| `0x2000` | Stack guard | Unmapped |
| `0x3000` | Stack, growing down from `0x4000` | Read and write |

A launch requires six frames, four for private tables and one each for code and stack. The guard takes no frame. The kernel retains the charge for its shared tables and the bundle. The private frames must be distinct and outside the image, module and kernel's claims.

After the switch, the [image](../kernel/src/memory/program.rs) copies the code from the read-only bundle, zeroes the rest of the code page and builds the private tables from the leaves up. Once all writes have finished, it checks every byte of code and padding, the zeroed stack and every table entry against the plan. Only then does it report the physical address of the private root in the `prepared` record.

### Native working memory

For programs that need private writable storage beyond the stack, `module_string: native` selects one KEX2 file without grants. Its [fixed layout](../kernel/core/src/paging/native.rs) gives each segment one permission and one location. The file supplies no addresses, page-table entries or relocations.

The header contains `KEX2` followed by five little-endian unsigned 32-bit integers in order.

| Field | Unit | Meaning |
| --- | --- | --- |
| Code | Bytes | Nonempty instructions starting at the entry point, `0x1000` |
| Constants | Bytes | Read-only, non-executable data |
| Initial data | Bytes | Initial contents of writable storage |
| Writable storage | Bytes | Total writable, non-executable space including initial data |
| Stack | Pages | Nonzero writable, non-executable stack below `0x3ff000` |

Exactly the code, constants and initial data follow, packed without gaps. In memory each segment starts on the next page boundary. Only code is executable. Zero-fill extends the initial data through the end of writable storage. All page padding and the stack start at zero. Page zero, both stack guards and every unused page stay unmapped.

Before any claims, core checks the full file against 512 KiB and counts the code, constants and writable storage rounded up separately, plus the stack. These may use at most 768 pages. Five private tables cover the two adjacent 2 MiB regions. Including seven boot tables and up to 128 bundle frames, the peak is 908 pool frames. The loader's original module stays reserved separately. A shortage rejects the launch with `address-space`.

[Preparation](../kernel/src/memory/native.rs) writes through the window and reads back every private byte and table entry before entry. A launch has eight [timed turns](#forced-stops). Each pause retains the context and the whole charge. The supervisor can cancel at a pause. After a permanent stop Kest verifies the kernel root and empty window before reclaiming the batch. The `native` record gives the root, private count and remaining free frames.

### Result handoff

`module_string: result` binds a KEX2 producer and a separate KEX1 inspector to one workload. [Core](../kernel/core/src/service/result.rs) checks the whole bundle before allocation. It fits the native bundle limit. The fields are little-endian and have no padding.

| Field | Encoding |
| --- | --- |
| Header | `KRS1`, producer file length (32 bits), attempt count (one byte, 1 or 2) |
| Each attempt, in order | Capacity (16 bits, 0–4096), diagnostic grant (one byte, 0 or 1), source length (one byte, 0–64), then the source |
| Programs | One exact KEX1 file followed by one exact KEX2 file |

Attempts start at 1 within a boot. Each has a new [kernel-owned frame](../kernel/src/memory/result.rs) that neither program maps. The producer gets its attempt number shifted left 32 bits in `RDI`, [offset reads](#command-input) of its own source and optionally [diagnostic output](#program-output). The result grant is write-only. To use it, issue `int 0x82` with the handle in `RDI` and the launch tag in the upper half of `RSI`.

| Handle | Low 32 bits of `RSI` | Effect |
| --- | --- | --- |
| 12 | Count in bits 16–31 and offset in bits 0–15 | Append 1–64 bytes from `R8` through `R15` in little-endian order, exactly at the next offset. |
| 13 | Total byte count | Freeze the slot if the total is nonzero and matches the accepted count. |

`RAX` returns zero on success. A wrong grant, stale tag or closed writer returns all ones without changing state. A full slot (2), wrong offset (3), invalid length (4) or bad total (5) accepts nothing and permanently fails the attempt. No request restarts the timer. The image reports accepted bytes and diagnostics, including truncation, even on failure.

Only a frozen slot, exit zero and verified producer teardown permit handoff. The inspector gets one timed turn and only offset reads of the frozen range. Reads return zero padding and exact EOF. The image reclaims each launch separately. After the last use it clears the slot, checks readback and the empty window, then verifies release before any next attempt. A failed check halts progress. The slot adds one frame to the native peak for a maximum of 909 during production and 142 during inspection.

The [runner](../tools/xtask/src/guest/result.rs) reconstructs the result from [QEMU's register trace](../tools/xtask/src/observe/result.rs). It checks each write and read against the selected input, requires complete coverage through EOF and a successful inspector exit, and compares the entire object with the expected ELF. The trace and boot logs are private test evidence. The runner holds at most one page of result bytes per attempt in addition to inputs, diagnostics and evidence. It releases a fresh value only after verifying the final mappings, pool, record stream and halt. Interrupted observation preserves the last proven stage, leaves unconfirmed effects unknown and never triggers a retry.

#### Compiling a C function

The [TinyCC port](../user/tinycc/compiler.c) uses the same grants as the synthetic producer. Its [KEX2 layout](../user/tinycc/producer.ld) puts entry and gate continuations on the first code page so QEMU can observe replies without tracing the compiler's inner loops. A 2 MiB arena in zeroed writable storage lasts for one invocation. The stack has eight pages. The port supports the [selected integer function](testing.md#compile-a-c-function-on-kest) and its syntax error. It has no filesystem, include search service, floating-point context or runtime linker.

TinyCC emits an ELF object in pieces and can return zero after a failed close. The [runtime](../user/tinycc/runtime.c) counts intended bytes separately from accepted bytes, buffers one chunk and flushes the last partial chunk at close. It requests finish only after a successful compilation and close with matching totals.

The [KEX1 inspector](../user/tinycc/inspect.c) reads through EOF, checks the target, section and string bounds, and verifies the function definition. It clears its stack before exit. The runner compares every byte received with the corresponding producer write and the complete object with the Linux reference digest. The kernel has no knowledge of C or ELF object structure.

### Running a program

The [launch code](../kernel/src/arch/x86_64/user.s) saves the kernel call on the boot stack and loads the private root. On the first turn, `iretq` enters user mode at the entry point with the stack pointer above and all other general registers zero except for the [producer tag](#result-handoff). Only user execution enables maskable interrupts. The program has no I/O permission or floating-point state of its own. [CR0.TS and CR0.MP](https://cdrdv2-public.intel.com/835754/253668-sdm-vol-3a.pdf#page=72) trap attempts to use x87 or MMX state.

A program exits with `int 0x80` and an unsigned 32-bit result in `EAX`. Kest discards the upper half of `RAX` and reports the result in an `exit` record. The [assembly example](../user/return-42.s) sets `EAX` directly.

The [Rust example](../user/fibonacci.rs) runs without a standard library or runtime. Its entry code passes the input in `EDI` and calls a Rust function using the System V calling convention. The call supplies a return address on the initially empty stack. The function returns its result in `EAX`, ready for `int 0x80`. The `program-rust` scenario checks that the return address is the only value left on the stack.

A [synchronous exception](../kernel/core/src/descriptors.rs) such as division by zero ends the program with a `program fault` record naming the CPU vector. The [handler](../kernel/src/arch/x86_64/exception.s) requires a suspended launch and the user code selector saved by the CPU. A kernel exception during launch or return stays fatal. So do non-maskable interrupts, double faults and machine checks, even when they interrupt a program.

### Program output

Only trusted launch code can grant a program permission to append to its own [64-byte buffer](../kernel/core/src/output.rs). The operator opts in with `--output` after a [prompt choice](testing.md#try-the-prompt). Each launch of that choice starts with an empty buffer. Other choices and standalone programs have no output by default. Kest owns the buffer separately from the program's six private frames.

To request an append, put handle `1` in `RDI`, the byte in `SIL` and execute `int 0x81`. Kest checks the full handle against the running program's grant on every request. Execution resumes after the interrupt with the result in `RAX`.

| Result | Meaning |
| --- | --- |
| 0 | Kest accepted one byte into the buffer. This promises no device delivery. |
| 1 | The launch has no grant or the handle is invalid. The buffer is unchanged. |
| 2 | The buffer is full. The buffer is unchanged. |

The [append gate](../kernel/src/arch/x86_64/user.s) saves the same context as the timer gate. Kest restores its own root and stack, processes the request and changes only the saved result register. The [turn](../kernel/src/arch/x86_64/mod.rs) keeps its original timer, including any pending interrupt. A pause preserves the grant, contents and remaining capacity. A permanent stop consumes the grant before frame release. Kest reports accepted bytes in hexadecimal with the owner's root so even a newline followed by `kest: halt` stays inside one `output` record.

For each granted prompt launch, the [runner](../tools/xtask/src/observe/prompt.rs) reconstructs the accepted bytes from QEMU's interrupt trace and checks the entire record. After checking frame release it shows the bytes once as a quoted line with ASCII escapes. The prompt receives only the usual stop and frame counts.

In `program-session-output-full` the same writer runs with and without a grant. It tries an invalid handle, then writes consecutive bytes starting at zero. After byte 63 and each retry it waits about 16 ms of guest time. The next interrupt exposes the previous reply in `RAX`. Both launches must stop during the fourth delay, after byte 66. Only bytes 0 through 63 from the granted launch may appear in the output record.

In the test image scenarios the [runner](../tools/xtask/src/observe/output.rs) checks the arguments and the first instruction after each reply in QEMU. In `program-output-limit` both programs try an invalid handle and then 65 bytes with handle 1. Only A has a grant. In `program-output-deadline` each program tries to append A through E, with about 16 ms of emulated work after each request. The timer interrupts both during the fourth delay. A pauses, B runs out of time despite repeated denials, and A resumes to append E. The `output-ends-on-fault` check also verifies that a fault leaves accepted bytes available for reporting and that a later launch receives no access.

### Interactive prompt

For a [prompt with supplied programs](testing.md#try-the-prompt), the runner packs two or three commands in argument order and selects `module_string: session`. Each command contains an optional `KOUT` marker granting [output](#program-output), an optional [input](#command-input) and one complete KEX1 file, in that order. The whole session must fit in 16 KiB. Programs, headers and output markers together must fit in 4 KiB, so only input bytes can use the extra space. Before any frame claim, core checks every header and length and rejects any trailing bytes. The [regular image](../kernel/src/prompt.rs) supplies the prompt. Its user-mode code interprets `1`, `2` and, when present, `3` as positions in this list.

With no files the [test image](../kernel/src/selftest/checks/prompt.rs) supplies a prompt and two fixed programs. Its prompt interprets `f` as a request for the program that faults on an invalid instruction and `r` as a request for the program that returns 42.

Both prompts read as many bytes as there are programs to choose from. A choice may repeat. An unknown byte consumes a command without launching anything. The runner skips line endings and sends one byte over COM1 only when Kest requests input.

Only the prompt receives [serial input and launch grants](../kernel/core/src/prompt.rs). Each `int 0x82` checks the full handle in `RDI` against the running owner's grants. Handle 2 reads one byte into `RAX`. Handle 3 spends the current command's one launch attempt. It takes a one-based program ID in `RSI`. An unlisted ID consumes the attempt before any frames are claimed. The caller supplies no addresses, permissions or budgets. A child gets six private frames, one timed turn and only the grants bound to that choice.

The prompt keeps its context and six frames while waiting. At each wait Kest latches the timer's status and count together, charges at least one tick and checks for expiry before admitting the wait. The prompt has [one turn](#forced-stops) in total. Each resume loads only the remaining ticks and checks the actual countdown before entry. An immediate denial or refusal leaves the timer running. While idle Kest polls the serial port with interrupt delivery masked. A read times out after 30 seconds of guest time rounded up to a whole timer interval.

Kest runs one foreground child at a time. It verifies release before returning the result in `RAX`. Bits 0–31 hold the exit value or fault vector. Bits 32–39 give the reason (0 for exit, 1 for fault, 2 for deadline). Bits 40–47 give the reclaimed frame count. The upper bits are zero because no child frames remain charged. A denied request returns all ones and a refused launch returns one less. The prompt never receives access to the child's address space.

Kest keeps one result slot per command and reports the final command, launch and frame counts independently of the prompt. An input timeout ends the session. Cancellation consumes the dependent at its next kernel entry, preserving any final outcome already reached. Each program releases its own reservation. The `prompt-limits` check exercises cancellation with an unrelated resident, denied child requests, a bad ID and exhaustion after a wait.

In the [prompt scenarios](testing.md#inspect-a-scenario), the [runner](../tools/xtask/src/guest/prompt.rs) compares the [user instructions, arguments and replies](../tools/xtask/src/observe/prompt.rs) with QEMU's trace. It checks the command byte in `EDX`, the selected position in `RSI` and the last copied reply in `RBX` against the child's observed stop.

Before sending the next command, the runner checks the pool bitmap against the loader's map. Only the kernel's boot allocations and the six frames found by walking the waiting prompt's tables may remain charged. If a child ran, the runner inspects its mappings and checks its code before the next launch can reuse those frames. At halt only the boot allocations may remain.

#### Command input

The [runner](../tools/xtask/src/guest/prompt.rs) copies the file named by `--input` before boot. It prefixes the selected program with `KIN1`, a little-endian 32-bit byte count and exactly that many bytes. [Core](../kernel/core/src/program.rs) accepts this prefix only in a session. The kernel owns the read-only bundle pages. The prompt sees only positions. The child receives no mapping of the bundle and no access to the host path.

An oversized session fails with `module-size`. An input that extends past the end of the bundle fails with `input-length`. After validating the catalogue, core checks that the [boot allocations](#boot) will leave one free frame for the first allocation through the window. A shortage fails with `address-space`. All three rejections occur before Kest creates the pool.

To read, put handle 11 in `RDI`, a byte offset in `RSI` and execute `int 0x82`. [Core](../kernel/core/src/dispatch.rs) checks the handle and the selected range on every call. The reply gives the count in `RAX` and up to 64 bytes in `R8` through `R15`, low byte first, with unused bytes zeroed. An offset at or beyond the end returns zero, including for an empty input. A missing grant or wrong handle returns −1 and leaves the data registers unchanged. Reads leave the deadline running. The grant ends with the child.

For [input scenarios](testing.md#inspect-a-scenario), the [runner](../tools/xtask/src/observe/prompt.rs) compares every reply register in QEMU with the original bytes.

To check when a grant ends, the runner relaunches the same reader after an exit, fault or deadline. In the [restart scenarios](testing.md#inspect-a-scenario), the next snapshot is one page shorter and differs at every shared offset. Both snapshots end with the same read count, so the reader stops the same way even if it sees stale bytes. The final launch has no grant. Its read must return −1 with all eight data registers still zero.

### Project input

For [a noninteractive project launch](testing.md#search-a-project), the [runner](../tools/xtask/src/guest/project.rs) freezes one object of up to 32 KiB on the host. For a single reader the one-page bundle contains a provider selection (`KPR1` for serial or `KPD1` for VirtIO), the object length as a little-endian 32-bit integer, an optional `KOUT` for the reader and exactly two KEX1 files in reader and provider order. Neither can carry a snapshot. [Core](../kernel/core/src/program.rs) checks the whole bundle and capacity for both launches and any device frame before the first claim. The command and provider code are identical for both selections.

The reader uses the [same offset and register convention](#command-input). Denials and EOF leave the timer running. Each workload has one slot and 1,024 admissions for the whole boot. Only an admitted read spends one. The [port](../kernel/core/src/service/project.rs) assigns increasing generations across workloads and launches. A full slot returns −2, service loss −3, cancellation −4 and exhausted admissions −6. Errors preserve the data registers.

Only the provider can receive the pending generation on handle 5. It passes that generation in `RSI` to fetch on handle 10 and reply on handle 6. The [image](../kernel/src/project.rs) chooses the span from the reader's offset. It returns the count and zero-padded words to the provider. The reply must match all eight words exactly. The provider cannot choose the count. Committing the copy releases the slot and suspends the provider until more work is pending. Each program gets one turn. Every wait saves its remaining ticks and costs at least one tick.

Serial input belongs to the image. Before either program runs, the runner confirms the object length in four little-endian bytes. Each `read` record names a fresh generation, offset, count and both remaining budgets. The runner checks each request against the frozen object.

* For serial, the runner sends the little-endian 64-bit generation, one count byte and 64 bytes of padded data.
* For VirtIO, the runner attaches the object at sector zero on the [dedicated disk](#reading-a-sector). It pads the last sector with `0xa5` and supplies one sector for an empty object. The image checks the exact capacity before either program runs. For each request it reads the one or two sectors covering the span. At the `read` record the runner verifies the completed queue and every byte of the device frame in QEMU. It sends only the generation over serial. The image resets the device and checks the completion before copying the requested bytes. Neither user program sees the surrounding bytes.

With both programs suspended, a single-reader launch waits up to four timer intervals for each response. An incomplete or invalid response ends input for the boot. The image stops the provider and returns service loss without retrying. A failed device reset [halts the machine](#reading-a-sector).

The two private address spaces cost six frames each. With the eight boot frames, peak pool use is 20 frames for serial and 21 for VirtIO, independent of object length. The port and copies fit on the kernel stack. The [runner](../tools/xtask/src/observe/project.rs) compares the pool bitmap and both sets of mappings with QEMU before the first turn and after release. It checks the timer latches and reloads, register contents at each return, ordered output and stop. Only the eight boot frames remain charged at halt. The loader's module frame and the kernel image are reserved separately.

#### Supervised project reads

A supervised bundle inserts `KREC` and a little-endian 32-bit generation after the object length. It contains three unprefixed KEX1 files in reader, provider and peer order. The two readers have separate grants for the same immutable object. The generation selects a provider stop during a transfer, from the second admission through the combined limit. Each replacement starts the same file from its entry with a fresh address space and one turn. The supervisor can replace each role once. Three resident programs raise the peak to 26 pool frames for serial or 27 for VirtIO.

The [supervisor](../kernel/src/project.rs) runs each eligible reader to a wait or stop before polling a transport. The provider receives the oldest queued request. The first commit, cancellation or provider loss determines the result once. A copied result survives provider loss. Permanent reader stop destroys the result and continuation. Cancellation withdraws queued work immediately. After delivery it revokes the reply but keeps the workload charged until both the provider and the transport finish with the request.

On the first reader's initial fetch, the supervisor stops that reader and starts its replacement. The provider resumes with cancellation and can serve the peer while the first workload remains charged. Handle 9 relinquishes one abandoned generation in `RSI`. Only its provider can do this. A verified provider stop also ends its use.

At the selected transfer the supervisor releases the provider's six frames after the nine-byte serial header or after disk submission. The request stays charged through the remaining serial payload or verified disk reset. The image discards the late bytes. The [runner](../tools/xtask/src/guest/project/recovery.rs) checks the mappings, pool bitmap and any disk before and after retirement. These inspection waits use the launch limit of 180 timer intervals. The runner confirms retirement with the bitwise complement of the 64-bit generation in little-endian order so a repeated disk acknowledgement cannot authorise reuse. An incomplete exchange prevents restart. A new provider serves only new requests. The waiting reader receives service loss and must explicitly request another read.

### Reading from a service

Three [service scenarios](testing.md#inspect-a-scenario) boot the same [test image](../kernel/src/selftest/checks/service.rs) with different 64-byte [data bundles](../tools/xtask/src/guest/service.rs). Only the bundle changes. Kest checks its length and copies the 64 bytes after the service's instructions in its private read-only code page. The client gets the same instructions and a zeroed stack on every boot. It counts newline bytes, leaving the last incomplete line uncounted.

Trusted launch code assigns the [roles](../kernel/core/src/dispatch.rs). The client and service each have a separate address space and one timed turn. The [service port](../kernel/core/src/service.rs) holds one outstanding read. Kest checks the running program's grant and the full handle in `RDI` on each `int 0x82`.

| Holder | Handle | Operation | Success in `RAX` |
| --- | --- | --- | --- |
| Client | 4 | Request one 64-byte read and wait | 64, with the bytes in `R8` through `R15` |
| Service | 5 | Receive the pending read once | The request generation |
| Service | 6 | Reply once with that generation in `RSI` and eight little-endian words in `R8` through `R15` | 0 |
| Service | 7 | Stage a 24-byte prefix from `R8` through `R10` for the generation in `RSI` | 0 |
| Service | 8 | Complete the same generation in `RSI` with a 40-byte suffix from `R8` through `R12` | 0 |

The generation increases on admission and never wraps. Only the designated service can reply to the current client. A denied request returns all ones. A full slot returns one less and leaves the read grant unused. Both are immediate and preserve the running deadline. The client keeps its six frames, registers and remaining ticks while waiting. Kest copies the entire reply into the client's grant before releasing the slot. Resumption consumes that result once and reloads the remaining ticks.

The first complete reply, cancellation or service loss decides the wait. In `RAX`, cancellation returns `0xfffffffffffffffc` and loss of the service before a reply returns `0xfffffffffffffffd`. Stopping the client discards its continuation. Before delivery, cancellation frees the slot immediately. After delivery it revokes the reply right and keeps the operation charged until verified service stop. The `service-limits` check exercises a competing read, cancellation and a fault after receipt.

The [runner](../tools/xtask/src/observe/service.rs) follows all three programs in QEMU. An unrelated peer guesses the right handle and generation, gets a denial and exits before the service runs. The runner matches the bundle against the service's reply registers, the client's resumed registers and the copy on its stack. It checks the exit value against a separate newline count, walks all three roots together and requires each release to restore exactly six frames. Reversing the bytes in each word preserves the count but fails the byte comparison.

### Reading a sector

The [VirtIO project provider](#project-input) and the [storage scenarios](../tools/xtask/src/guest/storage.rs) use a second read-only VirtIO block device at `00:05.0`. The first disk still serves the loader. Only the [image](../kernel/src/storage.rs) can choose sectors, submit work or reset the device.

The [PCI code](../kernel/src/storage/pci.rs) checks the fixed function and uses its [VirtIO configuration capability](https://docs.oasis-open.org/virtio/virtio/v1.3/virtio-v1.3.html) through the PCI ports. It requires a modern read-only device with the expected sector count and one eight-entry split queue. INTx is masked, MSI-X is absent and polling is bounded. One additional frame holds the [queue, header, data and status](../kernel/core/src/virtio.rs). Neither program maps it. Kest relies on the emulated device to respect the descriptors. There is no IOMMU isolation.

After each submission, Kest resets the function and checks status zero, queue disabled, bus mastering off and no pending interrupt. A failed check halts with `reject block-active` and leaves any exposed frame charged. A completion must name head zero, cover the data and one status byte and report success. The image rewrites and verifies the whole frame before another submission.

In the [test image](../kernel/src/selftest/checks/storage.rs), the bundle is the seven bytes `storage`. The disk holds a sentinel sector followed by the same 64 bytes used in a [service read](#reading-from-a-service) and 448 bytes of padding. After receiving a request on handle 5, the [provider](../kernel/core/src/service/block.rs) can present its generation on handle 10 once. Both programs wait with their own frames and remaining ticks. After retirement the image copies the first 64 bytes of the second sector into the provider's registers for a reply on handle 6.

Stopping this provider after submission returns its six frames. The request and device frame stay charged until retirement and Kest discards the completion. An absent or short disk fails before submission. In all three cases the client receives `service-lost` once.

The [runner](../tools/xtask/src/observe/storage.rs) reads QEMU's queue state and the entire frame before submission and after completion in the storage scenarios. At halt it checks the reset device, walks both programs' tables, compares the register transfers and stack with the input and reconstructs the expected pool bitmap from the loader's map. Only the eight boot frames may remain charged.

### Project search

The [native program](../user/search/native.c) lists each operand that contains a case-sensitive literal, in argument order. The [snapshot](../user/search/tree) includes repeated matches in one file, similar text that must not match and a last line without a newline. A search exits with 0 for a match or 1 if none matched. A missing or denied operand produces a diagnostic and exit 2 even if a later file matches.

The runner appends 35 read-only argument bytes to the KEX1 program. A pattern (empty for wc) and up to three names each occupy eight bytes including a terminating zero and padding. Three more bytes give the length of each selected input, zero for missing, withheld or unused operands. Only the [search check](../kernel/src/selftest/checks/search.rs) grants the three immutable values and one output buffer for one timed turn. It uses the existing program parser, private tables, stack and six-frame allowance.

On `int 0x82`, handle 11 in `RDI` selects the [input grant](../kernel/core/src/dispatch.rs). The [user code](../user/search/io.h) packs a name into the little-endian key in `RSI`. Core compares the entire key and interprets no path or pointer. A unique grant returns 64 in `RAX` and a copy in `R8` through `R15`. An absent key returns −5. A withheld value, ambiguous key or invalid handle returns −1. Errors leave the data registers unchanged. Every call keeps the original deadline.

The program tags ASCII diagnostics with bit seven in its [output](#program-output). The [runner](../tools/xtask/src/observe/search.rs) checks each request and reply against the [operands and file bytes](../tools/xtask/src/guest/search.rs), including the order of reads and appends. At exit it checks the cleared stack, output, result and pool bitmap. The test image supplies only this named set of inputs. It has no filesystem or directory traversal.

### Search comparison

For the [optional comparison](testing.md#compare-search-programs), the [runner](../tools/xtask/src/search.rs) selects the sbase revision by the SHA-256 of the supplied archive. It unpacks only the verified bytes in a temporary directory. It builds Linux grep and wc, then includes the same unmodified `grep.c` and `wc.c` in separate freestanding programs. It keeps the upstream notices in separate directories under `target/kest/search-port-notices/`. The ordinary suite runs native search without upstream source.

Both ports use the same [runtime](../user/search/runtime.h) to open a selected name, read a bounded stream, close it and report output or diagnostics. After a successful grant reply it bounds the stream by the operand length. Counting the zero padding as input can add a word after a trailing newline. Stopping at NUL can lose data. The length alone grants no access. A refused append stops further output and forces exit 3 even if the command already reported an open error.

* [grep](../user/search/port.c) supports one literal pattern, a line buffer and bounded string operations for `-Fl`. The release stores the pattern separately. The replay revision stores it at the end of the same allocation. Both layouts allow one pattern and check the exact allocation size. An open error gives exit 2.
* [wc](../user/search/count.c) supplies a rune reader over the same stream, a lookup for sbase’s whitespace tables and the two output formats used by `-lw`. The release supplies the decoder, character classification, counting and totals. An open error gives exit 1. Both commands continue to later operands.

The [linker](../user/search/port.ld) reserves at most 1 KiB at the bottom of the zeroed stack for static storage. Calls needed only by unsupported modes trap. Neither port provides a general heap, standard input or arbitrary file access.

### Recovering a read

A service can send one whole reply or two ordered pieces. The port keeps an accepted prefix private. It still charges the request to the caller and leaves the service timer running. Only the matching suffix can complete that read. A stale, repeated or out-of-order piece returns a denial without changing the data or waking the client. Cancellation or service loss discards the prefix. Kest can restart the port only after verified service stop, preserving its generation counter.

The [recovery scenario](testing.md#inspect-a-scenario) follows three reads in one boot.

1. The service submits 24 bytes and faults on an invalid instruction. The client receives `service-lost` once with its data registers unchanged. An unrelated client keeps its six frames throughout the failure.
2. That client reads from a fresh service and counts zero newlines.
3. A replacement service receives generation 3. It submits the delayed prefix tagged with generation 1, sends the fresh prefix and suffix, then repeats the suffix. Only the two fresh pieces succeed. The client counts 29 newlines.

The [runner](../tools/xtask/src/observe/service.rs) checks the requests, bytes, replies and stops in QEMU's CPU trace and checks each frame release separately. Earlier frames may be reused, so at halt it walks the last pair of roots and compares the client's stack with the fresh input. Removing the generation check in [stress](../tools/xtask/src/stress.rs) admits six old newlines in place of ten new ones. The runner must catch 25 at the client's exit.

These reads have no external side effects. A client stop alone cannot establish the outcome of an external write.

### Workload limits

In `program-service-workloads`, [one provider](../kernel/src/selftest/checks/workload.rs) owns two 64-byte buffers in its private code page. Trusted launch code assigns each client to workload A or B. [Core](../kernel/core/src/service/shared.rs) keeps one port per workload and a common increasing generation. Each workload pays for at most one outstanding read, even across child restarts. Each launch still owns six private frames and one timed turn.

The provider receives the oldest queued read on handle 5 or waits with its remaining ticks. It replies with a whole buffer on handle 6. Only this provider can relinquish an abandoned, delivered read on handle 9 with its generation in `RSI`. This ends that charge once. A live read must complete by reply, cancellation or loss. Stopping a caller before delivery withdraws the read immediately. After delivery the caller's frames can be reclaimed independently while its workload keeps the charge until relinquishment or verified provider stop.

The [runner](../tools/xtask/src/observe/workload.rs) follows four launches in one boot. A stops after delivery. Its replacement gets `busy` and pauses with the refusal in its saved registers and the grant unspent. B reads the second buffer and counts 17 newlines. After the service relinquishes A's old use, the replacement explicitly requests another read and counts 29. The service tries both the old retirement and the old reply during that read. QEMU must show two denials and the fresh bytes. The runner checks both workload charges, decreasing budgets, each release and the last three sets of private frames. The first child's frames may already have been reused.

### Two resident programs

The [test image](../kernel/src/selftest/checks.rs) prepares A and B before either runs. Each owns a [reservation](../kernel/core/src/program.rs) and a private root table. The `resident` record gives both roots and the free count after both claims. Before entering a program, Kest checks each frame against the pool again because another program may have run and released memory since preparation.

In the `program-resident` scenarios both programs push a value to the same virtual address, pop it and return it. A writes 17 and B writes 29. Each runs to completion on the single CPU. The two [scenarios](../tools/xtask/src/guest.rs) vary which program runs first while keeping the preparation order fixed.

In `program-switch`, Kest gives each counter two [timed turns](#forced-stops) and alternates A, B, A, B on the same CPU. A adds 17 on each iteration and B adds 29. A timer interrupt with a turn left pauses the running program. The `paused` record gives its root, remaining turns and free frame count. Waiting consumes no turns. Neither counter can yield, choose its peer or renew its budget.

The [timer stub](../kernel/src/arch/x86_64/user.s) saves the general registers and data segment selectors beside the CPU's interrupt frame on the entry stack. It copies that state to the interrupted program's [kernel context](../kernel/src/arch/x86_64/exception.rs). Only the suspended kernel call supplies the destination. The [program](../kernel/src/memory/program.rs) keeps that context, its remaining turns and its six frames together. Kest restores the registers from a copy on the boot stack and returns through `iretq` at the interrupted instruction.

In both `program-survives` scenarios, A reads 17 from its private stack on each of 2,500,000 additions. The loop takes about 80 ms of [emulated time](#forced-stops), so A can finish in two turns but cannot start over and finish in one.

While A is paused, B either faults on an invalid instruction with a turn to spare or loops until its only turn expires. Kest reclaims B's six frames. After a fault the test image waits for B's timer request to become pending so the next dispatch must clear it. A keeps its six frames and one remaining turn. The runner checks the interrupted instruction, partial sum, remaining count, stack pointer and flags against the first instruction after resumption, then verifies the result at exit.

Each scenario gets its own boot so no later allocation overwrites the evidence. At halt the runner walks both roots with one set of visited frames. All twelve private frames must be distinct. The runner checks both programs' instructions and stack contents, matches user execution to each root in QEMU's trace and checks the final interrupt frame on the entry stack. For the counters it also matches each resumed instruction, register set and flags to the previous timer interrupt for that root. Both counters must advance on both turns.

### Forced stops

Kest sets a deadline before every turn. A standalone KEX1 program gets one turn. [The timer](../kernel/src/arch/x86_64/timer.rs) counts 65,536 ticks of the reference machine's interval timer on channel 0, about 55 ms of emulated time. The primary interrupt controller admits only that channel (IRQ0) and delivers it at vector `0x20`. A program cannot invoke this gate or reprogram the timer.

For noninteractive program runs, including the combined checks, the [runner](../tools/xtask/src/qemu.rs) advances QEMU's clock by 16 ns per instruction. A delay on the host while QEMU writes a trace cannot spend a program's turn. The [interactive prompt](#interactive-prompt) uses the host clock so its input timeout follows elapsed time.

An exit or user fault that reaches Kest first keeps its result. A [deadline](../kernel/core/src/program.rs) counts only when the CPU interrupted the running program and the controller confirms IRQ0 was in service. A disagreement is fatal. Only the last deadline ends the program with `stopped reason=deadline`. Kest masks delivery and retires the timer at the end of each turn. Before starting another turn, Kest replaces the old count and clears any pending edge from the previous turn.

In the [forced stop scenario](testing.md#inspect-a-scenario), the program clears its stack pointer, sets the direction flag and loops forever. The runner checks QEMU's hardware interrupt at the loop instruction under the private root, the saved state on entry and the return to the kernel root in the same boot.

In the [recovery boot](testing.md#run-a-program), the assembly example follows the same loop. The runner checks the timer interrupt and the example's exit with 42 in QEMU's CPU trace, and requires both launches to restore the initial free count. The second launch can reuse the first program's frames, so only the example's mappings and saved entry state are inspected at halt.

The [test image](../kernel/src/selftest/checks.rs) also lets the timer expire after a program exits or faults. In each case it observes IRQ0 change from clear to pending while delivery is masked. It leaves that request pending and launches the example, which must return 42.

### Reclaiming memory

On exit, fault, request or timer delivery the CPU switches to the [entry stack](#entry-from-user-mode). Kest clears the active user flags, checks the private root and consumes the saved kernel call exactly once. A pause or a pending request preserves a way to resume. Exit, fault, cancellation and the last deadline end the program permanently.

Restoring the kernel root removes the private mappings from the only CPU and flushes their cached translations. Kest checks its root, boot stack, CPU controls and the entire [window](#the-window) before returning a paused program or releasing any private frame. If these checks fail, all private frames stay charged and Kest halts with a fatal report. After release, Kest checks the increase in the free count and looks up each former frame by number. The `reclaimed` record gives the number of frames returned and the new free count. The initial free count must be restored once all programs have finished.

The [test image](../kernel/src/selftest/checks.rs) checks the free count after each launch, exercises repeated exits and faults and verifies that a program reusing a dirty stack frame sees only zeroes.

The [stress test](../tools/xtask/src/stress.rs) leaves the private root active or a window mapping live on each return path. A trap at the first attempt to release the reservation makes the order observable. Kest must report the bad root or mapping before reaching that trap.

Only run trusted examples. The deadline does not extend [the trust model](design.md#what-is-trusted).

### Entry from user mode

Kest reserves a separate 16 KiB kernel stack for entry from user mode. The [exception setup](../kernel/src/arch/x86_64/exception.rs) puts its top in RSP0 in the CPU's [task-state segment](https://cdrdv2-public.intel.com/835754/253668-sdm-vol-3a.pdf#page=284). The CPU can then save a user fault without writing through the program's stack pointer. Double faults and non-maskable interrupts keep their own stacks.

In the [user entry scenario](testing.md#inspect-a-scenario), the test image enters user mode with a zero stack pointer and an unmapped instruction address. The first fetch must fault before any instruction runs. The runner checks the CPU's saved state at the top of the entry stack, including the user selectors and the zero stack pointer.

## Memory

### Frames

The [pool](../kernel/core/src/frames.rs) uses one bit per managed frame. It marks a frame allocated, asks the image to clear it and only then returns a token. The token cannot be copied. Releasing the frame consumes the token. Dropping it without releasing the frame leaves the frame allocated.

A request for several frames either succeeds in full or releases every frame it took before reporting exhaustion. The [memory rules](design.md#memory) apply regardless of search order.

The pool [searches](../kernel/core/src/bitmap.rs) from a hint and wraps at the end of the bitmap. If no frame is free, the pool reads each word exactly once. The pool takes the lowest free bit in the first nonempty word. If that word still has a free bit, the next search starts there. Otherwise it starts at the following word. The [host workloads](frame-search.md) measure the number of words read.

### The address space

The kernel maps the image and a read-only copy of the bundle. A temporary window takes the place of the loader's direct map. The [linker script](../kernel/src/arch/x86_64/kernel.ld) separates code, constants and writable data at page boundaries.

The tail of the image holds the memory state, the window's page table and the four kernel stacks. Unmapped guards surround each stack. The kernel checks the linked layout against [core's layout](../kernel/core/src/paging.rs) before building the new page tables.

### The window

Before the switch, the kernel clears frames through the loader's direct map. Immediately after the switch, Kest uses the [window](../kernel/src/memory/window.rs) to route the primary interrupt controller through the local APIC's LINT0 input. This one device mapping requires the boot CPU's enabled xAPIC at `0xfee00000` outside RAM and an uncacheable page attribute. Kest reads back the route and removes the mapping before the pool uses the window.

The pool then maps one charged frame at a time. The mapping is writable for clearing or filling an exclusively owned frame and read-only for comparison or polling. It always denies execution and user access. The CPU flushes the cached translation after installing and removing each mapping, even when a comparison fails. The window's page table is part of the image so using it never requires another allocation.

## When things go wrong

Use the [boot logs](testing.md#diagnose-a-failed-boot) to identify the last record and compare it with the expected result.

### Rejections

An unsupported handoff or a failed kernel address-space check produces a `reject` record and halts the CPU before the switch. After the switch, an unsupported local APIC mapping or a failed routing check produces `reject machine`. If the program's private frames fail readback, the kernel releases them and halts with `reject program-space`. [Core](../kernel/core/src/reject.rs) names the reasons.

### Fatal reports

A panic or CPU exception can also occur during bootstrap. The [fatal path](../kernel/src/fatal.rs) attempts one report and halts. An atomic exchange lets only the first caller report. A second fault halts silently. Serial writes have a bounded polling budget.

A panic reports its location without formatting its message. Double faults and non-maskable interrupts use dedicated stacks so the handler can run even if the interrupted stack is unusable.

Each report includes the image's build ID and the boot phase. A saved instruction address (`rip`) lets the runner [locate the source line](testing.md#locate-a-fatal-report). A breakpoint saves the address after the trap. Panics, double faults and machine checks have no saved instruction to look up.

## Records

Each serial record starts with `kest: `. The [runner](../tools/xtask/src/guest.rs) checks the records in order and asks QEMU to confirm the CPU halted after `halt`, `reject` or `fatal`.

The [serial writer](../kernel/src/arch/x86_64/serial.rs) prints both lowercase hexadecimal digits of each byte, including leading zeroes.

For boots that reach the new address space, the runner also [inspects registers, page tables and physical memory](../tools/xtask/src/observe.rs). It reads the loader's original memory map from reserved RAM and counts usable frames and runs of adjacent usable frames. It checks that the seven page-table frames and the bundle copy all came from usable regions in that map.

The boot memory table covers the frames Kest tracks. Free frames equal `managed` minus `allocated`. The pool keeps seven table frames and one frame per page of the bundle copy charged through halt. Reserved frames include loader memory, frame zero when marked usable, the image span from the ELF and one frame for each page of the original module. The rows can add up to less than the machine’s RAM because Kest leaves some ranges untracked.

For a prepared program the runner walks the reported root separately from the active root in CR3. It checks every slot against the [KEX1](#program-address-space) or [KEX2](#native-working-memory) layout, including the link to the active kernel tables. All private frames must be distinct, come from usable RAM and lie outside the kernel's holdings. The runner compares the code with the original bundle or the expected instructions for a built-in program and checks the padding for zeroes. In tests the stack must contain exactly the bytes the scenario leaves behind, with every other byte zero. The runner inspects only frames that have had no further use before halt.

The runner reads [QEMU's trace](testing.md#diagnose-a-failed-boot). In tests it checks user privilege, the stack pointer and the private root at the first instruction of each turn and at the interrupt or exception that ends it. The last such event must match the frame the CPU saved at the top of the entry stack. For an exit, the runner locates `int 0x80` in the original code and compares `EAX` and the kernel's record separately with the expected result. For a program fault, the CPU must report the expected vector at the expected instruction.

For a [supplied program](testing.md#run-a-program) the answer and final writable contents are unknown. A loop can return to its first instruction millions of times, so the runner traces only interrupts and exceptions. It checks the final event under the private root against the saved entry frame and the records, then verifies the pool bitmap against the loader's map. This establishes how the program stopped and which frames remain in use. It cannot establish whether the program computed the right answer.

QEMU can log registers before a translated block starts. In traces covering the whole code page, the [runner](../tools/xtask/src/observe.rs) accepts a repeated entry only when QEMU reports stopping before that block and immediately retries it with identical registers. A return to the entry point after making progress fails the scenario.

For a program page fault, the runner checks the [error code](https://cdrdv2-public.intel.com/835754/253668-sdm-vol-3a.pdf#page=145) to distinguish a missing mapping from a denied read, write or instruction fetch. The address in QEMU's trace and CR2 must both match the intended target. For a fatal page fault, the kernel's report must also name the target.

A snapshot cannot show intermediate states or prove that the reuse check dirtied the frame it names. The saved instruction pointer comes from the report. Emulating one CPU model gives no assurance about timing or real hardware.
