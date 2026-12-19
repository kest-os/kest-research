# Design

This document states the principles Kest is built to. The kernel in this repository follows them. Most of the system they describe, starting with user mode, does not exist.

## What Kest is for

Kest aims to be a general-purpose operating system: one model of authority, resource ownership and failure recovery that works on a personal computer, a server and an embedded device.

- **Native first.** On supported hardware a person can install Kest, use its desktop, build and run native applications and update the system, all without another operating system underneath. Compatibility with existing applications is welcome as an optional, isolated layer. It never shapes the native interfaces.
- **Developers are the first audience.** A developer can run a build, a test suite or a coding agent with access to exactly one project, see what it is waiting for and stop it without disturbing anything else.
- **The system explains itself.** A person can see who may act, who pays for a resource and what survived a failure, without a debugger.

## Three questions at every boundary

Every interface between two components answers three questions.

1. **Who may act?** Authority is explicit. Nothing is permitted because of who a component claims to be or where it runs.
2. **Who pays?** Every resource has one accountable owner, including resources that are waiting to be released.
3. **What survives failure?** When a component stops, it is clear what was reclaimed, what is still held and what is unknown. An unknown outcome stays unknown: it is never guessed and never silently retried.

## What belongs in the kernel

Kest has one privileged kernel. It provides mechanisms and enforces limits. Policy lives in user space, in separate address spaces that can fail and restart on their own.

The kernel enforces what only it can: which physical frame backs what, the protection of every mapping, valid entry into and return from privileged code, the identity and rights behind every handle, hierarchical resource limits and which memory a device can reach. It must be able to enforce these limits when a service fails or uses every permission it holds. In particular it can always stop a workload without waiting for that workload, or for any service, to cooperate.

Adding something to the kernel needs an answer to each of these:

- What invariant can only the kernel enforce?
- What damage follows if this component fails?
- What measured cost would justify the move?

Performance is a reason only with a repeatable measurement behind it.

## How the code follows from this

- **Decide in safe code, act in unsafe code.** Kernel logic is written as pure calculations in a crate that forbids `unsafe` and is tested on the host. The image only performs machine access. [Architecture](architecture.md#decide-then-act) shows the split.
- **Fail closed.** The kernel refuses anything it does not fully understand, such as an unexpected answer from the loader or an unexpected CPU state. It never continues on a guess.
- **Explicit dependencies.** Kest has no third-party crates. Review what a dependency can do and who maintains it. The [build instructions](../AGENTS.md#building-and-debugging) distinguish pinned inputs from host tools.
- **Prove it.** A behaviour counts as working when a test that could fail shows it.

## What is trusted

The kernel runs alone, in one address space, on one emulated CPU. It trusts everything that can change what executes: the build environment, the emulator, the firmware, the loader and the boot files.

Trusting them does not mean believing them blindly. The kernel checks every value the loader hands over, because mistakes and version mismatches are far more likely than attacks, and it stops if it cannot establish that memory is safe to use.

Out of scope: a malicious host or boot chain, physical tampering, hostile devices, side channels and secrets. The emulator is not a sandbox either. Only boot images you built yourself.

## Memory

Kest allocates only verified, available physical memory. Each allocated frame has exactly one owner, responsible for its lifetime. Sharing access never creates a second owner. A frame is reused only after every access from its previous allocation has ended, and it is cleared before anyone else can see it.

Nine invariants follow. They hold whatever allocation algorithm is in use.

1. Every allocated frame has exactly one allocation owner.
2. Every shared reference has a defined lifetime.
3. Every allocation has an accountable resource owner.
4. Sharing access never duplicates the charge for the backing.
5. Memory is not reused while access from a previous allocation remains possible.
6. Memory is cleared before it is exposed to another protection domain.
7. Unknown or ambiguous memory is never allocated.
8. A failed allocation leaves existing allocations intact.
9. Accounting includes memory that is waiting to be released safely.

A raw physical address proves neither ownership nor permission to release anything.

### What enters the pool

- The whole memory map is validated before a single frame becomes available. A map that contradicts itself is rejected outright.
- The image and the module are located through their own loader responses, not through the map's labels. A map that calls their memory usable is rejected.
- The loader's own memory stays out of the pool. Reclaiming it requires proof that nothing depends on it any more.
- Frame zero is never allocated.

### When a frame can return

Before a frame is reused, its owner must block new access, remove every mapping and flush every cached translation. A CPU can keep using a cached translation even after its page-table entry is cleared.

If that cannot be established, the frame stays unavailable and charged. A timeout never authorises reuse. Running out of memory is an ordinary error that unwinds cleanly. A contradiction in ownership is a kernel bug and takes the fatal path.

### Rules for every mapping

Kest owns its page tables and maps memory only for a stated purpose.

- **Permissions follow the frame, not the mapping.** No frame is writable through one mapping and executable through another. Checking a single mapping is not enough: the rule covers every mapping of the same frame.
- **No mapping of all physical memory.** It would be a second, writable path to the kernel's own code. Frames are reached through explicit, temporary mappings.
- **Mapping a frame never allocates.** The path used to clear a new frame is built in advance, so the pool cannot depend on itself.
- **Guards stay absent.** Stack guards and free frames have no mapping at all.
