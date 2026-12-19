# Design

Kest aims to be a general-purpose operating system that runs natively on personal computers, servers and embedded devices. These principles guide design decisions. [Architecture](architecture.md) describes what works today.

## What Kest is for

- **Native first.** Users should be able to install Kest, use its desktop, build native applications and update the system without another operating system underneath. Compatibility layers belong outside the native interfaces.
- **Developers first.** A developer should be able to give a build, test suite or coding agent access to one project, see what it is waiting for and stop it without disturbing other work.
- **Visible ownership.** Users should be able to see who may act, who pays for a resource and what survived a failure without attaching a debugger.

## Three questions at every boundary

1. **Who may act?** Require explicit authority for each operation. Identity or location alone grants no permission.
2. **Who pays?** Charge each resource to one owner, even while it awaits release.
3. **What survives failure?** Distinguish what was reclaimed, what is still held and what remains unknown. Never silently retry an operation whose outcome is unknown.

## What belongs in the kernel

Keep only the mechanisms needed to enforce these guarantees in the privileged kernel. Isolate components by default. Policy belongs in user space, in separate address spaces where services can fail and restart independently.

The kernel must control memory mappings, device access to memory, entry into and return from privileged code, the rights behind each handle and hierarchical resource limits. It must be able to stop a workload without relying on that workload or its services to cooperate.

Before moving work into the kernel, ask what only the kernel can enforce and what damage a failure could cause. A performance argument needs a repeatable measurement.

## What is trusted

Kest runs alone on one emulated CPU. It trusts the build environment, QEMU, firmware, loader and boot files. The kernel checks the handoff for mistakes and incompatible inputs. It relies on the loader to provide readable, initialised memory for the responses it follows.

A malicious host or boot chain, hostile devices, physical tampering, side channels and protection of secrets are outside this model. Do not rely on the emulator for isolation. Only boot images you built yourself.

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

- No frame may be writable through one mapping and executable through another.
- Leave guards and free frames unmapped. A permanent mapping of all physical memory would provide another path to the kernel's own code.
- Mapping a frame must never require another allocation. The [window](architecture.md#the-window) lets the pool clear a frame without calling back into itself.
