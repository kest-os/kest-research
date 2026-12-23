# Engineering guide

These rules apply to people and coding agents. Follow the [quick start](README.md#quick-start) for setup. Run `cargo xtask` to list commands.

Read the [design](docs/design.md) for the principles Kest must uphold and the [architecture](docs/architecture.md) for what works today and what does not yet. To write a program, driver or service, the [testing guide](docs/testing.md#write-a-driver-or-service) and its [contract](docs/architecture.md#contracts) are enough.

## Before you start

- Stay within scope. For changes larger than a fix, find or open an issue first. Report [security issues](SECURITY.md) privately.
- Maintainers and their agents use the [Linear roadmap](https://linear.app/kest-os/initiative/make-kest-a-general-purpose-alternative-to-linux-6b2856fb367a) (Kest OS, `KES`). Group work by outcome in projects. Track status and blockers on the issues. Public contributors use [GitHub Issues](https://github.com/kest-os/kest/issues). Keep the original issue up to date without duplicating it across trackers.
- In Linear, give each issue one outcome, one area and one type. Start the title with a verb and add at most one sentence of context. Keep implementation details in the PR. Open issues only for work that could start soon. Describe later outcomes in their project.
- Read the issue, its comments and linked decisions for acceptance criteria, blockers and approved scope.
- Get the maintainer's design approval before changing authority, isolation or the kernel boundary. Record the decision on the issue. If implementation is tracked separately, link directly to the approval. Ask again only for changes outside its scope.
- Ask before adding a dependency, changing a pinned input or the reference machine, or editing a licence. Raise any conflict with these rules.

## Making a change

- The kernel knows [objects](docs/architecture.md#objects), never particular programs. A new program, service or driver must not change the kernel or the runner. If it seems to need that, stop and raise it.
- Put kernel decisions and validation in [core](kernel/core). It reaches the machine only through the [hardware interface](kernel/core/src/hardware.rs), which the [image](kernel/src) implements. Keep `unsafe` out of core, [abi](abi) and the [runner](tools/xtask).
- Keep the kernel under 10,000 lines without its tests. Going past that needs the maintainer's approval.
- Keep unsafe blocks small. Explain each with a `SAFETY:` comment and document what callers of unsafe functions must guarantee.
- Check everything a call needs before the first change, so a refused call leaves no trace.
- Validate loader and machine inputs before use. Give unsupported inputs a [named rejection](kernel/core/src/reject.rs). Use memory only when its ownership and mapping are clear.
- Test every new or changed behaviour. Reproduce defects first and watch each new test fail on a broken implementation. Never weaken a check to get a pass.
- Run `cargo xtask test` before every commit. Agents must run it themselves and report the result.
- Commit one logical change at a time. Use an imperative subject of at most 72 characters. Explain why in the body, including any changed expectation and the failing case behind it.

## Pull requests

Open a PR against `main` explaining what changed and why. Justify changes to unsafe code, assembly, linking or memory management. A person or agent may merge only the revision that meets all three conditions.

1. The branch is up to date with `main` and [CI](.github/workflows/ci.yml) passes.
2. [Codex](.github/workflows/review.yml) reviewed the latest commit and has no outstanding findings. Comment `@codex review` if it hasn't started.
3. Every review thread is resolved.

## Review guidelines

- For each kernel change, ask what a hostile program could do with it on another CPU at the same time. Check ownership, charges, stale names and what happens when an object ends half way.
- Check expected results independently. Flag any weaker invariant, missing test, stale result or failure accepted for the wrong reason.
- Inspect changes to the runner and workflows before trusting their results.

## Writing

Write for a programmer who cloned Kest an hour ago. They know Rust and use Linux, but they do not know Kest's terms or PC hardware. This applies to the README, docs, comments and messages. Use plain technical English, like this:

> Drivers, filesystems, and system services run as isolated user-space processes, and most can be restarted without a reboot.

- Read the code first. Check every claim against it, including the ones already in the text. Run every command you show. If you cannot find the reason for something, ask or leave it out. Never guess.
- Explain fewer things, but explain them properly. Cut what the reader does not need for using or changing this part of Kest. Do not squeeze the same facts into fewer words. If a rewrite gets longer, look for more to cut.
- Join a fact to its reason with "because", "so" or "but". A row of short, flat statements makes the reader guess how they connect.
- Make sure the reader can tell what each "it", "one" or "other" stands for. If not, repeat the noun.
- State facts. Leave out slogans, sayings, jokes, clever phrasing and praise such as "powerful" or "robust". Write "most" or "some" when "all" is not true.
- Use the [glossary](#glossary). Explain a term in ordinary words the first time a page uses it.
- Give each fact one home. Link to it or test that the copies agree. Keep dates, milestones, history and plans out of code and docs.

### Docs

Start with what something is and what it is for. Then explain how it works and why. Give an example where a general statement is hard to picture: a command and its output, a number or a failure the reader could run into. Say plainly what does not work yet.

The README only says what Kest is, what works, what does not and how to run it. Everything else belongs in `docs`.

> **Unclear:** Creating a budget moves its whole limit out of the parent. A charge that fits therefore never fails because another program used the memory.
>
> **Clear:** The shell gives each program a budget with half of the memory it has left. That memory is set aside at once, so a program that takes all it can get, like `greedy`, only uses up its own share.

### Comments

Explain what the code cannot show: the reason, or what would go wrong otherwise. If the code already says it, leave the comment out. A comment must make sense to someone who reads only that function. Name meaningful constants.

> **Unclear:** A damaged list must not lead in circles.
>
> **Clear:** A faulty device could link its capability list into a loop, so stop after as many entries as fit in its configuration space.

Before you finish, read the text once as that programmer and rewrite every sentence you had to read twice. Fix the text around code you change, but leave unrelated text for its own PR.

## Testing

- Cover kernel decisions in the [simulator](docs/testing.md#simulate-the-kernel). Extend the audit when you add state, and the random programs when you add a call. For every new rule add the [mistake](tools/xtask/src/stress.rs) that would break it.
- Test what only a real CPU shows with a [check](user/check/src/bin/check.rs), and faults in the kernel itself with a [fault](kernel/src/selftest/faults.rs).
- Test programs at the console with a [scenario](tools/xtask/src/scenario.rs). A component's scenarios live beside it in `user/*/scenarios`.
- A [contract](docs/architecture.md#contracts) lists its promises, and its test checks them. Change both together, and never weaken a promise so that one provider passes.

PRs run `cargo xtask test --against DIR`. Keep every base test, scenario and check by name. Renaming a test removes its old name. CI also tests the [review policy](.github/review.py) offline with `python3 -B .github/test_review.py`.

Scheduled and manual CI runs add `cargo xtask stress` and an independent build on another distribution release. Replay stress runs with the printed `KEST_SEED`. Run manual CI on each release candidate before publication.

## Building and debugging

- The [compiler](rust-toolchain.toml) and [loader](tools/xtask/src/limine.rs) are pinned. Change versions and digests together and cite their source. The [runner](tools/xtask/src/qemu.rs) defines the reference machine. QEMU and firmware come from the host.
- User programs use their own profile, [linker script](user/program.ld) and target directory. Build them through the runner.
- Save the [boot logs](docs/testing.md#diagnose-a-failed-boot) and matching image before retrying. Use them to [locate the saved instruction](docs/testing.md#locate-a-fatal-report).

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
