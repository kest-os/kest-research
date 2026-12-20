# Engineering guide

These rules apply to people and coding agents. Follow the [quick start](README.md#quick-start) for setup. Run `cargo xtask` to list commands.

Read the [design](docs/design.md) for the principles Kest must uphold and the [architecture](docs/architecture.md) for what the kernel implements today.

## Before you start

- Stay within scope. For changes larger than a fix, find or open an issue first. Report [security issues](SECURITY.md) privately.
- Maintainers and their agents use the [Linear roadmap](https://linear.app/kest-os/initiative/make-kest-a-general-purpose-alternative-to-linux-6b2856fb367a) (Kest OS, `KES`). Group work by outcome in projects. Track status and blockers on the issues. Public contributors use [GitHub Issues](https://github.com/kest-os/kest/issues). Keep the original issue up to date without duplicating it across trackers.
- In Linear, give each issue one outcome, one area and one type. Start the title with a verb and add at most one sentence of context. Keep implementation details in the PR.
- Read the issue, its comments and linked decisions for acceptance criteria, blockers and approved scope.
- Get the maintainer's design approval before changing authority, isolation or the kernel boundary. Record the decision on the issue. If implementation is tracked separately, link directly to the approval. Ask again only for changes outside its scope.
- Ask before adding a dependency, changing a pinned input or the reference machine, or editing a licence. Raise any conflict with these rules.

## Making a change

- Put kernel decisions and validation in [core](kernel/core) as pure functions. The [image](kernel/src) handles machine access, including address arithmetic, bounds checks and readback. Keep `unsafe` out of core and the [runner](tools/xtask).
- Keep unsafe blocks small. Explain each with a `SAFETY:` comment and document what callers of unsafe functions must guarantee.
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

- Trace machine access through the [switch](docs/architecture.md#boot). Check ownership, mapping lifetimes, rejections and failure paths.
- Check expected results independently. Flag any weaker invariant, missing test, stale result or failure accepted for the wrong reason.
- Inspect changes to the runner and workflows before trusting their results.

## Writing

Keep documentation accurate and give each fact one home. Link to it or test that the copies agree. Explain reasons, invariants and setup. Keep comments focused on why. Name meaningful constants and use the [glossary](#glossary). Keep dates, milestones, history and plans out of code and docs.

## Testing

- Test decisions on the host against a simple independent model.
- Keep machine tests in `selftest`. Only [main.rs](kernel/src/main.rs) declares and calls it. Use a [check](kernel/src/selftest/checks.rs) when the test returns. Pair each [fault](kernel/src/selftest/faults.rs) with an [independent expectation](tools/xtask/src/observe.rs).
- Add boots with different bundles or machines to [guest.rs](tools/xtask/src/guest.rs). Update its record definitions alongside the kernel.

`cargo xtask test` runs the [static checks](tools/xtask/src/check.rs), host tests, QEMU scenarios and a reproducible build. Link checks cover relative Markdown links and headings. Use `cargo xtask test guest <text>` to filter scenarios.

PRs run `cargo xtask test --against DIR`. Keep every base test, scenario and check by name. Renaming a test removes its old name. CI also tests the [review policy](.github/review.py) offline with `python3 -B .github/test_review.py`.

Scheduled and manual CI runs add `cargo xtask stress` and an independent build on another distribution release. Replay stress runs with the printed `KEST_SEED`. Run manual CI on each release candidate before publication.

## Building and debugging

- Both images use the [kernel profile](Cargo.toml). The [compiler](rust-toolchain.toml) and [loader](tools/xtask/src/limine.rs) are pinned. Change versions and digests together and cite their source. The [runner](tools/xtask/src/qemu.rs) defines the reference machine. QEMU and firmware come from the host.
- `cargo xtask run` prints records and saves `serial.log` and `qemu.log` in `target/kest/guests/run/`. Test runs use a directory per scenario under `target/kest/guests/`.
- Reproduce a fault with `cargo xtask run test-image <fault>`. Match the reported build ID with `readelf -n target/kest/test-image.elf`. If the report includes `rip`, look it up with `addr2line -f -C -e target/kest/test-image.elf <rip>`. For a regular boot, use `target/kest/kernel.elf` instead.
- Run `cargo xtask debug` and follow the printed GDB command in another terminal. Set `break kest_kernel::run` and enter `continue` to stop after the switch.

## Glossary

| Term | Meaning | Do not write |
| --- | --- | --- |
| core | Safe kernel decisions in `kest-kernel-core` | |
| image | The linked kernel | kernel binary |
| test image | The image with `selftest` enabled | self-test, selftests, test kernel |
| check | A test that returns a verdict in the test image | |
| fault | A test that must produce a specific fatal report | |
| scenario | One boot judged by the runner | |
| runner | `cargo xtask` | harness |
| host | The machine running `cargo xtask` | |
| reference machine | The supported emulated machine | machine profile, boot profile, reference guest |
| loader | Limine | bootloader, boot loader |
| handoff | Everything the loader passes to the kernel | |
| bundle | The file loaded with the kernel and its read-only copy | boot module, initrd |
| module | The loader's copy of the bundle | |
| frame | 4 KiB of physical memory | physical page, page frame |
| page | 4 KiB of virtual address space | |
| extent | Consecutive usable frames | |
| inventory | Extents derived from the loader's memory map | |
| pool | Tracks free frames and handles allocation and release | allocator, free list |
| root table | The top-level page table addressed by CR3 | root page table, PML4 |
| switch | Transfer to the kernel's stack and root table | |
| direct map | The loader's mapping of RAM before the switch | HHDM |
| window | Temporary mapping used to clear a frame | |
| tail | Fixed layout at the end of the image | |
| guard | Unmapped page beside a stack | |
| record | Serial line starting with `kest: ` | log line, log message |
| rejection | Refusal to boot reported by a `reject` record | |
| fatal report | One record for a panic or CPU exception | crash report |
