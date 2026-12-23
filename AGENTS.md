# Engineering guide

These rules apply to people and coding agents. See the [quick start](README.md#quick-start) for setup. Read the [design](docs/design.md) for Kest's principles and the [architecture](docs/architecture.md) for what works today.

## Before you start

For anything larger than a fix, find or open an issue. Read its comments and linked decisions. Stay within the approved scope and keep the issue up to date with progress and blockers. Report [security issues](SECURITY.md) privately.

Public contributors use [GitHub Issues](https://github.com/kest-os/kest/issues). Maintainers and their agents use [Linear](https://linear.app/kest-os/initiative/make-kest-a-general-purpose-alternative-to-linux-6b2856fb367a). Keep each issue in its original tracker.

In Linear, group work by outcome in Kest OS (`KES`) projects. Describe later work in the project. Open an issue when work can start soon. Give it one outcome, one area and one type. Start the title with a verb, add at most one sentence of context and leave implementation details for the PR.

Get the maintainer's design approval before changing authority, isolation or the kernel boundary. Record the decision on the issue. Link to that approval from any separate implementation issue. Ask again only if the scope changes.

Ask before adding a dependency, changing a pinned input or the [reference machine](docs/architecture.md#the-reference-machine), or editing a licence. Raise any conflict with these rules. For the [compiler](rust-toolchain.toml) and [loader](tools/xtask/src/limine.rs), update versions and digests together and cite the source.

## Making a change

- A new [program](docs/testing.md#write-a-program), [driver or service](docs/testing.md#write-a-driver-or-service) must leave the kernel and runner unchanged. If that seems impossible, stop and explain why.
- Keep the kernel under 10,000 lines excluding tests unless the maintainer approves an exception. The kernel knows only [objects](docs/architecture.md#objects).
- Put decisions and validation in [core](kernel/core). Only the [hardware interface](kernel/core/src/hardware.rs) connects core to the machine. The [image](kernel/src) implements it.
- Keep `unsafe` out of core, [abi](abi) and the [runner](tools/xtask). Keep unsafe blocks small, explain each with a `SAFETY:` comment and document what callers of unsafe functions must guarantee.
- Validate a call before changing anything. Check loader and machine inputs before use. Give unsupported inputs a [named rejection](kernel/core/src/reject.rs). Establish ownership and mappings before using memory.
- Test every new or changed behaviour. Reproduce defects first. Watch each new test fail on a broken implementation. Never weaken a check or contract to get a pass. Follow the [testing guide](docs/testing.md). Save [boot logs and the matching image](docs/testing.md#diagnose-a-failed-boot) before retrying a failure.

## Writing

Write for a Rust programmer who uses Linux and just cloned Kest. Start with what they want to do or understand. Keep the README to what Kest does, its limits and how to run it. Put explanations in `docs`.

Read the code and run every command you show. If you can't verify a claim, ask or leave it out. Keep each fact in one place and link to it, or test that the copies agree. Keep dates, history and plans out of the code and docs.

Use ordinary words. Name who does what and keep the verb close to its subject. Use the [glossary](#glossary) and explain unfamiliar terms on first use. Cut details the reader can do without. Give a difficult idea room for an example.

> The file store stopped before it replied. It may already have added your line. Check the file before you try again.

In comments, explain why the code works this way or what could go wrong. Give constants meaningful names. Make each comment understandable from its function alone.

Read the passage aloud. If you stumble, check the idea first. Rewrite the part you had to read twice. Fix the text around your change and leave unrelated edits for another PR.

## Pull requests

Run `cargo xtask test` before every commit. Agents must run it themselves and report the result. Commit one logical change at a time. Use an imperative subject of at most 72 characters. Explain why in the body, including any changed expectation and the case that failed.

Open a PR against `main`. Explain what changed and why. Justify changes to unsafe code, assembly, linking or memory management. Merge only when all three conditions hold.

1. The branch is up to date with `main` and [CI](.github/workflows/ci.yml) passes.
2. [Codex](.github/workflows/review.yml) reviewed the latest commit and has no outstanding findings. Comment `@codex review` if it hasn't started.
3. Every review thread is resolved.

## Review guidelines

- For kernel changes, consider a hostile program running on another CPU. Check ownership, charges, stale names and what happens if an object ends during a call.
- Inspect runner and workflow changes before trusting results. Verify expectations independently. Flag weaker guarantees, missing tests, stale results and failures accepted for the wrong reason.
- Read changed instructions without the PR description. Follow them from the stated starting point. Flag the first place you had to guess, and say what you expected to happen.

## Glossary

| Term | Meaning | Do not write |
| --- | --- | --- |
| core | Safe kernel decisions in `kest-kernel-core` | |
| image | The linked kernel | kernel binary |
| test image | The image with `selftest` enabled | self-test, selftests, test kernel |
| check | A promise tested by a program on the running kernel | |
| fault | A test that must produce a specific fatal report | |
| scenario | One boot judged by the runner | |
| runner | `cargo xtask` | harness |
| host | The machine running `cargo xtask` | |
| reference machine | The supported emulated machine | machine profile, boot profile, reference guest |
| loader | Limine | bootloader, boot loader |
| handoff | Everything the loader passes to the kernel | |
| bundle | The file loaded with the kernel, holding every program | boot module, initrd |
| module | The loader's name for the bundle | |
| object | Something a handle names: a budget, space, thread, channel, memory or device | |
| handle | A space's name for one object, with rights and a badge | file descriptor |
| budget | A share of frames and objects that everything is charged to | quota, cgroup |
| space | An address space and its handles | |
| program | What runs in a space | |
| foreign | Of a space or its calls: answered by the supervisor instead of the kernel | |
| supervisor | The channel that hears about a program's end and faults | |
| frame | 4 KiB of physical memory | physical page, page frame |
| page | 4 KiB of virtual address space | |
| extent | Consecutive usable frames | |
| inventory | Extents derived from the loader's memory map | |
| pool | Tracks which frames are free | allocator, free list |
| root | The top-level page table addressed by CR3 | root page table, PML4 |
| switch | Transfer to the kernel's stack and root | |
| direct map | The kernel's mapping of the frames it manages | HHDM |
| quiesce | Make every CPU leave user page tables and forget them | shootdown |
| tail | Fixed layout at the end of the image | |
| guard | Unmapped page beside a stack | |
| record | Serial line starting with `kest: ` | log line, log message |
| rejection | Refusal to boot reported by a `reject` record | |
| fatal report | One record for a panic or CPU exception | crash report |
