# Contributing to Kest

The [engineering guide](AGENTS.md) is the rulebook. It applies to every change, whether a person or a coding agent writes it, and it explains how to test, build and debug.

1. Follow the [quick start](README.md#quick-start) until `cargo xtask test` passes.
2. For anything larger than a fix, open an issue first and describe the problem you want to solve.
3. Make the change with the test that shows it works, and run `cargo xtask test`.
4. Open a [pull request](AGENTS.md#pull-requests) that says what changed and why.

You are responsible for every line you submit, however it was written. Changes to `unsafe` code, assembly, the linker script or memory management get an especially careful review, so explain your reasoning.

Do not report vulnerabilities in public issues. See [SECURITY.md](SECURITY.md).

Contributions are dual licensed under [Apache-2.0](LICENSE-APACHE) and [MIT](LICENSE-MIT), as the [README](README.md#license) states.
