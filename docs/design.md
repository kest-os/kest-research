# Design

Kest aims to be a general-purpose operating system for PCs, servers and embedded devices. You should be able to install it, use a desktop, build Kest itself and update it without another operating system. The [architecture](architecture.md) describes what runs today and [what still falls short](architecture.md#known-gaps).

## What Kest is for

Suppose you ask a coding agent to build a project. You should be able to give it that directory, see how much memory the build uses and find out why it stopped making progress. If you cancel the build, your editor should keep working. You should be able to tell which files the build changed without attaching a debugger.

## Three questions

Ask these questions whenever one program uses a resource that another program controls.

1. **Who has access?** A handle grants specific operations on one object. A program's name, user and location grant nothing.
2. **Who pays?** One budget pays for each object and each frame of memory until Kest can safely reuse it.
3. **What survived?** Say what stopped, which resources are free and which changes took effect. If the outcome is uncertain, tell the caller.

## What belongs in the kernel

The kernel must be able to stop any program without help from that program or a service. It controls threads, memory mappings, interrupts, device access, handles and budgets through a few [objects](architecture.md#objects).

Drivers, file stores and support for Linux programs belong in user space. Adding a program should change neither the kernel nor the [runner](testing.md). If a proposal needs kernel code, explain what only the kernel can enforce and how much damage a mistake could do. A performance argument needs a repeatable measurement of a real workload.

## Replacing one part

A developer or coding agent should be able to replace one component by reading its contract and running its tests. For example, a new disk driver must work with the existing file store.

A [contract](architecture.md#contracts) covers what clients can observe, including results, errors, limits and work that continues after a caller exits. The implementation is free to change.

Keep shared rules small. If several clients need the same workaround, fix the interface. Try removing a special case first. Add an abstraction only when existing callers need it. Shorter code is worth keeping only if it's still easy to follow.

### Evidence

Try the smallest experiment that could disprove an idea. Derive expected results independently, for example from a simpler model, a reference program or the page tables of a halted machine. Reproduce a failure and see the test reject the broken version.

Before comparing implementations, choose the workload, baseline and acceptable costs. Require the same guarantees and tests for every candidate, whoever wrote it. Measure time, memory and code size. Require the replacement to be at least as fast overall and set a separate limit on the worst case. Keep the current version if the evidence is unclear.

## Access and stopping

The kernel checks a handle on every use. Reusing a slot must never give the old handle access to a new object.

A workload includes everything that shares a budget, such as a build and its child processes. Ending the budget stops them permanently. Reserve enough memory for supervisors to keep running and report what happened.

A service must bound its work and memory both per client and in total. Restarting the service must preserve those limits. Work still counts against a departed client until it finishes. A client can reclaim lent memory at any time, so services copy from it instead of mapping it.

## Waiting

Other programs keep running while a caller waits. A wait must preserve the caller's handles, memory and remaining CPU time. A supervisor must be able to end the wait without the service's help. A supervisor that waits on its own service could be stuck when the service needs a restart.

Only the receiver may reply, and only once. If a reply races with either program ending, the kernel must put the events in one order. A late reply must never reach a different caller.

If the caller withdraws a request before delivery, the service has done nothing. After delivery the answer matters. A file store could append a line and crash before replying. Retrying automatically could add the line twice. Even a successful write alone says nothing about whether the data reached disk or the device finished using the caller's memory.

## Compatibility

Keep Linux conventions in the [Linux program](architecture.md#linux-programs). It uses the same services as native programs. Both can open the same file without gaining access to the underlying disk. Promise isolation between Linux processes only where the kernel enforces it.

Let real programs guide compatibility work. Compare output, errors and exit codes with Linux on identical inputs. Include denied access and partial results.

Test a driver through its service, including interrupted operations. Distinguish [emulated devices](architecture.md#the-reference-machine) from physical ones. Before handing a device to another program, ensure it has stopped writing to the previous owner's memory and sending interrupts to that owner. Refuse the handoff if another program could be harmed.

## What is trusted

Kest trusts the build host, QEMU, firmware, loader and files on the boot partition. The kernel checks the loader's data but relies on the loader to supply readable pointers.

Programs must be unable to damage the kernel or unrelated programs. Two exceptions require full trust. A program with the machine handle controls the hardware. A driver can direct its device to write anywhere in memory.

Kest assumes the host, loader and devices are trustworthy. It doesn't protect against physical access or side channels such as timing. There has been no independent security review. Only boot images you built yourself.

## Memory

A frame is 4 KiB of physical memory. Knowing its address grants no rights.

- Validate the entire memory map before using it. Exclude frame zero and memory with unclear ownership. Refuse to boot if the map marks the kernel or bundle as free. Keep the loader's memory until its last use.
- Each live frame has one owner, even if several programs share it. Two owners indicate a kernel bug. If a request exceeds available memory, return an error and change nothing.
- Before reuse, remove old mappings and make every CPU discard cached translations. Until that is certain, keep charging the old owner. A timeout proves nothing. Clear the frame before the new owner can read it.
- Never allow writable and executable mappings of the same memory at once. Keep an unmapped page beside each kernel stack to catch overflow.
- Map only what the kernel needs. The [direct map](architecture.md#address-spaces) lets the image reach memory without waiting for another CPU. A mistake there can damage any program. Use it only for frames that core names through the [hardware interface](../kernel/core/src/hardware.rs), the kernel's own tables and the bundle.
