# Design

Every change to Kest is judged by these principles. The [architecture](architecture.md) describes what works today and [where it falls short](architecture.md#known-gaps) of them.

## What Kest is for

Kest aims to be a general-purpose alternative to Linux on personal computers, servers and embedded devices.

- **Native first.** Users should be able to install Kest, use its desktop, build native applications and update the system without another operating system underneath. Compatibility layers belong outside the native interfaces.
- **Developers first.** A developer should be able to build Kest on Kest. They should be able to give a build, test suite or coding agent access to one project, see what it is waiting for and stop it without disturbing other work.
- **Visible ownership.** Users should be able to see who may act, who pays for a resource and what survived a failure without attaching a debugger.

## Small on purpose

A system that one person can read is one that many can change. Every line, abstraction, dependency and document has to earn its place.

- Remove complexity at its source. If callers need a workaround, change the interface that forces it on them.
- Count concepts before lines. Shorter code that is harder to follow is no improvement, and correctness is never the price.
- Add an abstraction for callers that exist. Prefer deleting a special case to generalising it.
- Let evidence decide. Run the smallest experiment that could prove an idea wrong before building on it.

## Three questions at every boundary

1. **Who may act?** Require explicit authority for each operation. Identity or location alone grants no permission.
2. **Who pays?** Charge each resource to one owner, even while it awaits release.
3. **What survives failure?** Report separately whether execution stopped, which resources were reclaimed and what effects an operation had. Never silently retry an operation whose outcome is unknown.

## What belongs in the kernel

The kernel holds only what is needed to enforce the answers. It controls entry into and return from privileged code, scheduling, memory mappings, interrupts, device access to memory, grants and resource limits. It can stop a workload without help from that workload or its services. The [kernel's objects](architecture.md#objects) are the complete list of what it provides.

Policy belongs in programs, each in a space of its own, so that a failure stays contained and the program can be started again.

The kernel never learns about a particular program. If a workload seems to need a special case, the objects are wrong or the work belongs in a program. Before moving work into the kernel, ask what only the kernel can enforce and what damage a failure could cause. A performance argument needs a repeatable measurement of the affected workload.

## Independent change

A developer or coding agent should be able to understand, replace and verify one component without learning the rest of Kest or asking anyone else.

A **component** is a driver, a service, a compatibility layer, a library or a tuned routine. It is defined by what its callers can observe, including limits, errors, cancellation and any work that can outlive a caller. Everything else about it is private. A component is accepted because it keeps its [contract](architecture.md#contracts), passes the contract's test and performs as well as the one it replaces. It can be generated, replaced or deleted at will.

The kernel, the contracts and their tests are what components stand on. They stay small, and every change to them needs a reason that no component could serve.

Adding a [program](testing.md#write-a-program) leaves the kernel and the runner unchanged. Replacing a driver behind its contract leaves its clients unchanged. Judge an interface by the changes it forces on others.

## Evidence for a replacement

Keep the evidence independent of the implementation under test. A simple model can check a decision, a reference program can supply expected output, and observing the machine can show which resources are still in use. A test counts once a wrong implementation has failed it. Reduce failures to cases that another implementation can replay.

For an optimisation, fix the workload, the baseline and the acceptable costs before writing candidates. Apply the same checks to handwritten and generated code. Report memory and code size alongside timings. Judge a candidate by its result over the whole workload, with a separate bound on the worst case. One slightly slower case is no reason to refuse a large gain. Keep the existing implementation when the evidence is inconclusive, and refuse a faster one that weakens a [guarantee](#three-questions-at-every-boundary).

## Grants and workloads

A grant lets its holder perform specific operations on one resource. A handle names the grant. Check it on every use. A program receives only what its launch explicitly lists. Reusing the value of a handle never restores a former holder's access.

A workload is whatever shares a budget and stops together. A child's usage counts towards its parent's limits once. Leave enough capacity for supervision and reporting. Stopping one workload must leave unrelated ones able to run.

A service bounds its work and storage for each client and in total. A client can take back what it lent at any moment, so a service copies from borrowed memory and never maps it. Limits on outstanding work survive a restart. What a stopped client had started still counts against its workload until it ends, and a replacement cannot free the place.

## Waiting and stopping

While a caller waits for a service, other programs keep running. Waiting costs the caller none of its state, grants, memory or remaining CPU time, though a time limit can still expire. A supervisor can end a wait without help from the service, and never waits for something that it supervises.

Only the program that took a request may complete it, at most once. Replies, cancellation, the loss of a service and a stop take effect in one defined order. A permanent stop removes every way to resume, and a late reply never reaches a replacement.

Withdrawing a request before delivery establishes that the service took no action. After delivery, losing the reply leaves the effect unknown. Acknowledging receipt proves neither that a write reached storage nor that a device has finished with a buffer.

## Compatibility

Linux interfaces stay inside compatibility components. A component that runs several programs may promise only what Kest enforces without its help. Compatibility components use the same services as native programs, so both can read the same file, and access to a file grants no control over the storage device. Let real programs decide which behaviour comes next. Compare results, diagnostics and exit codes on the same inputs, including denied access and partial results.

Judge a driver by the behaviour of the service it supplies, including recovery after an interrupted operation. Report which hardware and firmware were tested separately from [emulated results](architecture.md#the-reference-machine). Before giving a device to another program, establish which devices share its access or reset, end its access to memory and retire its interrupts. Refuse if that could affect another owner.

## What is trusted

Kest runs alone on its machine. It trusts the build environment, QEMU, firmware, loader and boot files. The kernel checks the handoff for mistakes and incompatible inputs. It relies on the loader to provide readable, initialised memory for the responses it follows.

Programs are not trusted: nothing they do may break the kernel or a program they hold no handle to. A program that holds the machine handle, or a device that can transfer memory by itself, is trusted fully, because nothing yet confines what a device writes.

A malicious host or boot chain, hostile devices, physical tampering, side channels and protection of secrets are outside this model. The kernel is young and has had no independent security review. Only boot images you built yourself.

## Memory

These rules hold however the pool chooses a frame. A physical address alone grants no permission to access or release it.

- Validate the whole memory map before making any frame available. Exclude frame zero and memory whose ownership is unclear. Locate the image and the bundle through their own loader responses, and reject a map that calls either usable. Keep the loader's memory out until nothing depends on it.
- Each allocated frame has one owner. Sharing access requires a defined lifetime and never duplicates ownership or the charge.
- A failed allocation leaves existing ones intact. Running out is an ordinary error. Contradictory ownership is a bug in the kernel.
- Before reuse, end the previous owner's access, remove its mappings and flush cached translations. If that cannot be established, keep the frame unavailable and charged. A timeout alone never authorises reuse. Clear the frame before the next owner sees it.
- No memory is writable and executable at the same time, whichever programs map it.
- Every mapping in the kernel's own page tables has a specific purpose. Guards stay unmapped, and the image stays out of the [direct map](architecture.md#address-spaces), which would otherwise be a second path to the kernel's own code. The direct map lets a mistake in the kernel damage any program. In return no CPU waits for another to reach memory. Only the image may use it: for frames that core names through the [hardware interface](../kernel/core/src/hardware.rs), for the kernel's own tables and to read the bundle.
