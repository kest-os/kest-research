# Design

These are the principles that every change to Kest is judged by. The [architecture](architecture.md) explains how Kest works today and lists [where it falls short](architecture.md#known-gaps) of them.

## What Kest is for

Kest aims to be a general-purpose alternative to Linux on personal computers, servers and embedded devices.

- **Its own system.** Users should be able to install Kest, use its desktop, build programs and update it without another operating system underneath. Linux programs should run too, but Kest's own interfaces are not shaped by them.
- **Made for developers.** A developer should be able to build Kest on Kest. They should be able to give a build, a test suite or a coding agent access to one project, see what it is waiting for and stop it without disturbing other work.
- **Clear ownership.** Users should be able to see which program may use what, who uses up the memory and what is left after a crash, without attaching a debugger.

## Small on purpose

If one person can read the whole system, many people can change it. So every line, dependency and page of documentation has to be worth the time it takes to read.

- Remove the cause of a problem. If callers need a workaround, change the interface that forces them to.
- Count ideas before lines. Code that is shorter but harder to follow is not simpler. Never give up correctness to save lines.
- Add an abstraction for callers that exist today. If a special case is in the way, first try to delete it.
- Let evidence decide. Before you build on an idea, run the smallest experiment that could prove it wrong.

## Three questions

Ask these wherever one program uses something that belongs to another.

1. **Who may do this?** A program needs a handle for everything it uses. It gets no access because of its name, its user or where it runs.
2. **Who pays for it?** Each frame of memory and each object is charged to one budget, until it is really free again.
3. **What is left after a failure?** Say whether the program has stopped, whether its memory is free and which of its changes took effect. If nobody knows whether an operation happened, report that. Never repeat it silently, because it could then happen twice.

## What belongs in the kernel

The kernel holds only what it needs to enforce the answers to these questions: starting and stopping threads, memory mappings, interrupts, the memory that devices may reach, handles and budgets. It has to be able to stop a program without help from that program or from any service. Its [objects](architecture.md#objects) are the complete list of what it provides.

Everything else belongs in programs. Each program has its own address space, so it can crash and start again without the others.

The kernel never knows about a particular program. If a program seems to need a special case in the kernel, either the objects are wrong or the work belongs in a program. Before you move work into the kernel, ask what only the kernel can enforce and what damage a mistake there could do. Speed is a reason only if a repeatable measurement of a real program shows it.

## Replacing one part

A developer or a coding agent should be able to understand, replace and test one component without learning the rest of Kest or asking anyone else.

A **component** is a driver, a service, a compatibility layer, a library or a tuned routine. What others can observe defines it: results, limits, errors and work that goes on after a caller has ended. Everything else about it is private and can change at any time. A component is accepted if it keeps its [contract](architecture.md#contracts), passes the test of that contract and is as fast as the one it replaces. Who or what wrote it does not matter.

Components stand on the kernel, the contracts and the tests of the contracts. These stay small. Change them only for a reason that no component could take care of.

Two examples show whether this works. Adding a [program](testing.md#write-a-program) changes neither the kernel nor the runner. Replacing a disk driver changes no client. If a change to one part forces changes in others, the interface between them needs work.

## Evidence

A test must not rely on the code that it tests. Compare a decision with a simple model, output with that of a reference program, and what the kernel reports with the page tables of the halted machine. A test counts only after a wrong implementation has failed it. When you find a failure, reduce it to a case that others can repeat.

Before you optimise something, decide on the workload, the version to compare with and the cost that you accept elsewhere. Use the same checks for code that people wrote and code that was generated. Report memory use and code size as well as time. Judge a candidate by the whole workload and limit its worst case separately, so that one slightly slower case does not rule out a large gain. If the results are unclear, keep the existing code. Refuse a faster version that weakens a [guarantee](#three-questions).

## Access and stopping

A handle allows certain operations on one object. The kernel checks it every time it is used. A program receives only the handles that whoever starts it passes on. When a number is used again for a new handle, whoever held the old one cannot use the new one.

A **workload** is everything that shares a budget and stops together, such as a build with all its processes. Stopping one workload must leave the others able to run, and nothing can resume a workload that was stopped for good. Keep enough memory aside for the programs that supervise it and report about it.

A service limits how much work and memory it spends on each client and on all of them together. These limits must still hold after the service was restarted. If a client ends, work that it started still counts towards its limit until that work is done.

A client can take back memory that it lent at any moment, so a service copies from this memory and never maps it.

## Waiting

While a program waits for a service, others keep running. Waiting costs a program none of its handles, its memory or its remaining CPU time. A supervisor can end the wait without help from the service. It never waits for something that it supervises itself, because it could then no longer restart it.

Only the program that took a call may answer it, and at most once. An answer, the end of the service and the end of the caller can come at the same moment. They still take effect one after the other, so everyone agrees on what happened. An answer that comes too late never reaches another caller.

If a call is withdrawn before the service took it, the service has done nothing. If the service took it and the answer is lost, nobody knows whether it took effect. A service that says it has received a write has not promised that the data is on the disk, or that a device no longer uses the memory it came from.

## Compatibility

Linux programs run through a component of their own, and the rest of Kest does not know about them. If that component runs several programs, it may only promise isolation between them where the kernel enforces it. It uses the same services as Kest's own programs, so both can read the same files. Access to a file never gives access to the disk that it is on.

Let real programs decide which part of Linux to support next. Compare their output, errors and exit codes with Linux on the same input, and include cases where access is denied or only part of a request succeeds.

Judge a driver by the service that it provides, including after an interrupted operation. Say which physical devices were tested and which were only [emulated](architecture.md#the-reference-machine). Before a device goes to another program, make sure that it no longer writes to the memory of the old one and sends no interrupts to it. If this could affect a third program, refuse.

## What is trusted

Kest trusts the computer that builds it, QEMU, the firmware, the loader and the files on the boot partition. The kernel checks what the loader says for mistakes and for things that it does not support. It relies on the loader to pass pointers to readable memory.

Programs are not trusted. Whatever a program does, it must not break the kernel or a program that it holds no handle to. There are two exceptions. A program with the handle to the machine is trusted completely. So is one that controls a device which can write to memory by itself, because nothing limits where such a device writes.

Kest does not protect against a malicious host or loader, malicious devices, someone with physical access or side channels such as timing. Nobody has reviewed its security independently. Only boot images that you have built yourself.

## Memory

These rules hold for every frame, which is 4 KiB of physical memory. Knowing the address of a frame never gives permission to use or free it.

- Check the whole memory map of the loader before using any of it. Leave out frame zero and memory whose owner is unclear. Refuse to boot if the map says that the kernel's own memory or the bundle is free. Do not use the loader's memory until nothing needs it any more.
- Each frame in use has one owner. Sharing it does not create a second owner, and nobody pays twice.
- If there is not enough memory for a request, nothing changes, and the program gets an ordinary error. Two owners for one frame are a bug in the kernel.
- Before a frame gets a new owner, remove the old mappings and make every CPU forget them. If that is not certain, do not reuse the frame and keep charging its owner for it. Waiting for some time is not enough. Clear the frame before the new owner can see it.
- No memory is writable and executable at the same time, whichever programs map it.
- The kernel's own page tables contain nothing without a purpose. Pages beside stacks stay unmapped, so an overflow is noticed. The [direct map](architecture.md#address-spaces) gives the kernel access to all frames, so a mistake in the kernel can damage any program. In return, no CPU has to wait for another one to reach memory. Only the image uses it, for the frames that core names through the [hardware interface](../kernel/core/src/hardware.rs), for the kernel's own tables and to read the bundle.
