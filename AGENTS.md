# Engineering guide

This is the one rulebook for Kest. It applies to every change, whether a person or a coding agent writes it.

Kest is an operating system written from scratch in Rust. [README.md](README.md) says what exists, [docs/architecture.md](docs/architecture.md) explains how it works and [docs/design.md](docs/design.md) states the principles behind it.

## Commands

```sh
cargo xtask test          # run the full suite before every commit
cargo xtask run           # boot the kernel in QEMU and print its records
cargo xtask               # every command
```

A change is done when `cargo xtask test` passes, the behaviour it adds or fixes has a test that can fail, and no sentence in the repository has become untrue.

## Where things go

| Path | Contents | `unsafe` |
| --- | --- | --- |
| `kernel/core/` | Every decision, as a pure calculation with host tests | Forbidden |
| `kernel/src/` | The image: machine access only | Allowed, with a reason |
| `kernel/src/selftest/` | The checks and faults of the test image | Allowed, with a reason |
| `tools/xtask/` | The runner | Forbidden |

## Rules

1. **Decide in safe code, act in unsafe code.** Put every calculation in `kest-kernel-core` as a pure function over plain values, and test it on the host. `kest-kernel` only performs the machine access that carries a decision out. If you write a comparison, arithmetic or a state machine in `kernel/src`, move it to core.
2. **Every `unsafe` earns its place.** Each unsafe block has a `SAFETY:` comment that says why it is sound, and each unsafe function says what its caller must guarantee. Keep unsafe blocks small.
3. **Fail closed.** The kernel refuses anything it does not fully understand. Validate every new input from the loader or machine before use, and give it a named rejection in `kernel/core/src/reject.rs`. Never continue on a guess, and never use memory whose status is unclear.
4. **Test code stays in the test image.** The test image differs from the kernel by the `selftest` module, which only `main.rs` declares and calls. If a test needs to reach inside, give the production code a parameter or a closure that a test can supply.
5. **No third-party crates.** Adding the first dependency is a design decision to raise with the maintainers, never a side effect of a change.
6. **Every behaviour has a test that can fail.** Before you trust a new test, break the code it covers and watch the test fail. When you fix a defect, add the test that would have caught it.
7. **Records are an interface.** `tools/xtask/src/guest.rs` defines every record the kernel may write. Change the kernel and that file together.
8. **One home for every fact.** Do not repeat a fact that the code already states; link to the code instead. Where two descriptions are unavoidable, as with the image tail in `kernel.ld` and `paging::tail`, compare them with a check.
9. **Never weaken a check to make it pass.** If a test or assertion fails, either the code is wrong or the expectation is. Find out which, and explain it in the commit.

`cargo xtask check` enforces what it can: rules 2, 4 and 5, every link in the documentation, and the writing rules below.

## Glossary

Every concept has one name. Use the term on the left, in code, comments and documents alike.

| Term | Meaning | Do not write |
| --- | --- | --- |
| core | `kest-kernel-core`, where every decision is made. | |
| image | The linked kernel, built from `kest-kernel`. | kernel binary |
| test image | The image built with the `selftest` feature. | self-test, selftests, test kernel |
| check | A test in the test image that inspects the kernel and returns a verdict. | |
| fault | A test in the test image that must end in one specific fatal report. | |
| scenario | One boot of an image that the runner judges. | |
| runner | `cargo xtask`, the only developer interface. | harness |
| host | The machine the runner works on. | |
| reference machine | The one emulated machine the kernel supports. | machine profile, boot profile, reference guest |
| loader | Limine, which loads the image and hands over to it. | bootloader, boot loader |
| handoff | Everything the loader passes to the kernel at entry. | |
| bundle | The one file that boots with the kernel, and the kernel's read-only copy of it. | boot module, initrd |
| module | The loader's copy of the bundle, which exists until the switch. | |
| frame | 4 KiB of physical memory. | physical page, page frame |
| page | 4 KiB of virtual address space. | |
| extent | A run of consecutive frames the kernel may use. | |
| inventory | The extents computed from the loader's memory map. | |
| pool | The record of which frames are free. It hands frames out and takes them back. | allocator, free list |
| root table | The top-level page table, whose physical address sits in the CR3 register. | root page table, PML4 |
| switch | The moment the kernel leaves the loader's stack and root table for its own. | |
| direct map | The loader's mapping of all RAM. It is gone after the switch. | HHDM |
| window | The virtual address region where a frame is temporarily mapped to zero it. | |
| tail | The last 32 pages of the image, in a fixed layout. | |
| guard | An unmapped page next to a stack that faults on overflow or underflow. | |
| record | One line the kernel writes to the serial port, starting with `kest: `. | log line, log message |
| rejection | A refusal to boot, written as a `reject` record. | |
| fatal report | The one record written for a panic or a CPU exception. | crash report |

## Writing

Code and documents describe the system as it is.

- **No history and no plans.** No dates, numbered milestones, changelogs or "will be" sections. History lives in version control and future work in the issue tracker.
- **Comments explain why.** State the invariant, the hazard or the reason for an unusual choice. Do not narrate what the next line does or how the code used to be.
- **Name every number.** A constant that means something gets a name that says what.
- **A document says what the code cannot.** A reason, a rule, or how to get started. A list of what the code contains belongs in the code.

## Testing

The suite has four stages. `cargo xtask test` runs all of them, and `cargo xtask test <stage>` runs one.

| Stage | What it establishes |
| --- | --- |
| `check` | Formatting, lints, documentation and the rules above hold. |
| `host` | The decisions in core, and the runner itself, are correct. |
| `guest` | The image and the test image behave correctly on the reference machine. |
| `repro` | A second checkout at a different path builds byte-identical images. |

Where a test goes depends on what it shows:

- **A decision** gets a host test next to its module in `kernel/core`. Compare the implementation with a deliberately naive model, such as classifying every frame one by one.
- **Behaviour on the machine that returns** gets a check in [`kernel/src/selftest/checks.rs`](kernel/src/selftest/checks.rs).
- **Something the kernel must stop** gets a fault in [`kernel/src/selftest/faults.rs`](kernel/src/selftest/faults.rs). A fault announces the fatal report it expects and then causes it. The runner learns the list from the test image. Give each fault an independent expectation in [the runner](tools/xtask/src/observe.rs).
- **A different bundle or machine** gets a scenario in [`tools/xtask/src/guest.rs`](tools/xtask/src/guest.rs).

A scenario passes only if the records match exactly, the emulator confirms that the CPU halted, and nothing was skipped. A missing tool, a timeout and a machine that resets are all failures.

After the switch the runner reads the halted CPU and walks its live page tables through QEMU. It compares them with the linked image, checks the bundle and its padding, and inspects the frame named by the reuse check. For a page fault the target, the address in CR2 and the report must agree.

The observation is a snapshot. It cannot show every intermediate state or establish that the test image dirtied the frame it names. The saved instruction pointer comes from the report. Software emulation of one CPU model says nothing about timing or real hardware.

`cargo xtask run test-image <fault>` runs one fault by hand, and `cargo xtask test guest <text>` runs the scenarios whose name contains the text.

`cargo xtask test --against DIR` also runs the host tests and guest scenarios of a trusted base checkout. A pull request must retain each test, scenario and check by name. A rename needs the same scrutiny as removing a test.

`cargo xtask stress` repeats the scenarios with varied bundles and injects known mistakes into a disposable copy. Each mistake must fail for its expected reason. Reproduce a run with the `KEST_SEED` it prints.

Scheduled and manual CI runs exercise the stress suite and compare both images with an independent build on another distribution release. Run the manual workflow on a release candidate before publishing it.

## Building

Each external input is pinned in exactly one place: the compiler in [`rust-toolchain.toml`](rust-toolchain.toml), the loader by SHA-256 in [`tools/xtask/src/limine.rs`](tools/xtask/src/limine.rs) and the reference machine in [`tools/xtask/src/qemu.rs`](tools/xtask/src/qemu.rs). QEMU and the UEFI firmware come from the host's distribution and are not pinned.

The loader is downloaded once into `~/.cache/kest`. After that no command needs the network. To change a pin, change the version and its digests in one commit and say where the digests came from.

Both images are built with the single `kernel` profile in [`Cargo.toml`](Cargo.toml). There is no separate debug build: what is tested is what boots.

## Debugging

- `cargo xtask run` prints the records. `target/kest/guests/<name>/serial.log` holds the complete serial output of a run, including the firmware's and the loader's, and `qemu.log` holds what the emulator itself reported.
- A fatal report names the image by build ID and the instruction by address. `addr2line -f -C -e target/kest/kernel.elf <address>` finds the code.
- `cargo xtask debug` boots the kernel paused and prints the command that attaches GDB. The image carries debug information with paths relative to the repository root, so run GDB from there. `break kest_kernel::run` stops at the first code on the kernel's own page tables.

## Code Review Rules

- Flag any change that weakens a rejection, a memory invariant or the evidence for it. Look for tests that compute the answer using the same code as the implementation.
- Trace changes to machine access through the switch. Check ownership, mapping lifetime and failure paths against the independent observations.
- Review the runner and CI as carefully as the image. A missing test, a stale result or a failure mistaken for the expected one must block a merge.

## Pull requests

Get the maintainer's design approval **before** changing authority, isolation or the kernel boundary. Explain changes to test expectations and show the failing case they cover.

Use a pull request against `main` for every change. A person or agent may merge the exact revision that meets all three conditions.

1. The branch is up to date and [CI](.github/workflows/ci.yml) passes.
2. [Codex reviewed the latest commit](.github/workflows/review.yml) and has no outstanding findings. If the review has not started, comment `@codex review`.
3. Every review thread is resolved.

Inspect changes to the workflows themselves before relying on their results. A new push needs fresh evidence.

## Commits

One logical change per commit. The subject is an imperative sentence of at most 72 characters that says what the change does. The body explains why, and what was rejected when that is not obvious.

## For coding agents

- Run `cargo xtask test` yourself and report its real result. Never claim a pass you did not see.
- Stay inside the task. Do not reformat, rename or reorganise code you were not asked to change.
- Ask before adding a dependency, changing a pinned input, changing the reference machine or touching the licence files.
- When a rule here conflicts with a request, say so instead of quietly breaking the rule.
