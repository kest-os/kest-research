# Design

Kest aims to be a general-purpose alternative to Linux on personal computers, servers and embedded devices. Its capability-based microkernel gives applications, services and drivers a common set of rules for sharing a machine. [Architecture](architecture.md) describes what works today.

## What Kest is for

- **Native first.** Users should be able to install Kest, use its desktop, build native applications and update the system without another operating system underneath. Compatibility layers belong outside the native interfaces.
- **Developers first.** A developer should be able to build Kest on Kest. They should be able to give a build, test suite or coding agent access to one project, see what it is waiting for and stop it without disturbing other work.
- **Visible ownership.** Users should be able to see who may act, who pays for a resource and what survived a failure without attaching a debugger.

## Three questions at every boundary

1. **Who may act?** Require explicit authority for each operation. Identity or location alone grants no permission.
2. **Who pays?** Charge each resource to one owner, even while it awaits release.
3. **What survives failure?** Report separately whether execution stopped, which resources were reclaimed and what effects an operation had. Never silently retry an operation whose outcome is unknown.

## What belongs in the kernel

Keep only the mechanisms needed to enforce these guarantees in the privileged kernel. It must control entry into and return from privileged code, scheduling, memory mappings, interrupts, device access to memory, grants and resource limits. It must be able to stop a workload without cooperation from that workload or its services. The [kernel's objects](architecture.md#objects) are the complete list of what it provides.

Keep policy in user space. Isolate services in separate address spaces so a failure can be contained and the service restarted. The [division between core and the image](architecture.md#core-and-the-image) separates decisions from machine access within the privileged kernel.

Before moving work into the kernel, ask what only the kernel can enforce and what damage a failure could cause. A performance argument needs a repeatable measurement of the affected workload.

## Independent change

A developer or coding agent should be able to understand and replace one component without learning the rest of Kest. Adding a [program](testing.md#write-a-program) must leave the kernel and runner unchanged. Replacing a driver behind an existing service should leave its clients unchanged.

Define a component by what its callers can observe. Include limits, errors, cancellation and any work that can outlive a caller. Keep implementation choices private.

Two kinds of code follow from this. The **core** is the kernel, the contracts between components and their tests. It stays small, and every change to it needs a reason that no other component could serve. The **edges** are drivers, filesystems, compatibility layers and tuned routines. An edge is accepted because it meets its contract, passes the contract's tests and holds the measured performance. It can be generated, replaced or deleted without asking anyone else.

The kernel must never learn about a particular program. If a workload seems to need a special case, the objects are wrong or the work belongs in a program.

When a change crosses several boundaries, use the smallest workload that explains why. Look for missing behaviour shared by callers before adding a new interface. Count the changes required outside the component, especially in privileged code and shared test infrastructure.

## Evidence for a replacement

Keep the evidence independent of the implementation under test. A simple model can check a decision. A reference program can supply expected output and errors. Machine observations can establish which resources remain in use. Reduce failures to cases that another implementation can replay.

For an optimisation, fix the workload, baseline and acceptable costs before generating candidates. Apply the same checks to handwritten and generated code. Cover common inputs, worst cases and failures. Report memory and code size alongside timings. A faster routine on the host alone cannot establish that an application runs faster.

Judge a candidate by its weighted result over the whole workload, with a separate bound on the worst case. One slightly slower case is no reason to refuse a large gain. Keep the existing implementation when the evidence is inconclusive. Reject a faster candidate if it weakens any [guarantee at the boundary](#three-questions-at-every-boundary).

## Grants and workloads

A capability grants its holder specific operations on one resource. A handle names a grant for that holder. Check the grant on every use. A child receives only the grants explicitly authorised for its launch. Reusing a handle value cannot restore a former holder's access.

A workload defines which programs share a budget and which stop together. Count each child's usage towards its parent's limits without charging twice. Leave enough capacity for supervision and reporting. Stopping one workload must leave unrelated workloads able to run.

Limits on outstanding work survive a restart. For example, a service may own a buffer for a request from a program that has stopped. The service pays for the buffer. The request still counts towards the originating workload's limit until that particular use ends. Starting a replacement cannot free the slot.

## Waiting and stopping

An immediate request, even a denied one, must leave the current deadline in force. When a caller waits for a service, keep other eligible programs running. Preserve the caller's state, grants, private frames and remaining CPU allowance. An elapsed-time limit can still expire. Bound each service's work and storage both per workload and in total. A client can take back what it lent at any moment, so a service copies from borrowed memory and never maps it.

Allow only the designated responder to complete a live request, at most once. Resolve replies, cancellation, service loss and stop in a defined order. A supervisor must be able to cancel a wait independently of the service. A supervisor must itself never wait for something it supervises. A permanent stop removes every way to resume. A late reply must never wake a replacement.

Withdrawing a request before delivery can establish that the service took no action. After delivery, losing the reply can leave the effect unknown. Acknowledging receipt alone proves neither that a write reached storage nor that a device has finished using a buffer.

## Compatibility

Choose application compatibility and device support independently. A ported tool and a native tool should be able to read the same file through the same service. Access to a file grants no control over the storage device.

Keep Linux interfaces inside compatibility components. Distinguish a source port from an unmodified binary. Compare results, diagnostics and exit status on the same inputs, including denied access and partial results. If a guest runs several applications, promise only the controls Kest can enforce independently of the guest.

Judge a driver by the behaviour of the service it supplies, including recovery after an interrupted operation. Repeat the checks after an upstream update. A correct read can still leave a device using a buffer. Report which hardware and firmware were tested separately from [emulated results](architecture.md#the-reference-machine).

Prefer isolated drivers where the hardware permits it. Before reassigning a device, establish which devices share access or reset together, end outstanding access to memory and retire old interrupt routes. Refuse reassignment if it could affect another owner.

## What is trusted

Kest runs alone on its machine. It trusts the build environment, QEMU, firmware, loader and boot files. The kernel checks the handoff for mistakes and incompatible inputs. It relies on the loader to provide readable, initialised memory for the responses it follows.

Programs are not trusted: nothing they do may break the kernel or a program they hold no handle to. A program that holds the machine handle, or a device that can transfer memory by itself, is trusted fully, because nothing yet confines what a device writes.

A malicious host or boot chain, hostile devices, physical tampering, side channels and protection of secrets are outside this model. The kernel is young and has had no independent security review. Only boot images you built yourself.

## Memory

The following rules apply regardless of how the pool chooses a frame. A physical address alone grants no permission to access or release it.

### What enters the pool

- Validate the entire memory map before making any frame available. Exclude frame zero and memory whose ownership is unclear.
- Locate the image and module through their own loader responses. Reject a map that calls either region usable.
- Keep the loader's memory out of the pool until nothing depends on it.

### Ownership and reuse

- Each allocated frame has one owner. Sharing access requires a defined lifetime and never duplicates ownership or the charge for the frame.
- A failed allocation leaves existing allocations intact. Exhaustion is an ordinary error. Contradictory ownership is a kernel bug.
- Before reuse, end the previous owner's access, remove its mappings and flush cached translations. If that cannot be established, keep the frame unavailable and charged. A timeout alone never authorises reuse.
- Clear the frame before exposing it to its next owner.

### Rules for every mapping

Under the kernel's own page tables, every mapping has a specific purpose.

- No memory may be writable and executable at the same time, whichever programs map it.
- Leave guards unmapped and the image out of the [direct map](architecture.md#address-spaces). A second mapping would provide another path to the kernel's own code.
- The direct map lets the kernel reach every managed frame, so an error in the kernel can damage any program. In return no CPU has to wait for another to reach memory. Only the image may use it: for frames that core names through the [hardware interface](../kernel/core/src/hardware.rs), for the kernel's own tables and to read the bundle.
