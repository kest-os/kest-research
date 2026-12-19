# Security policy

## Status

Kest is pre-release software. It runs on one emulated machine and has no user mode. Do not use it to protect anything. There are no supported releases and no security updates.

[Design](docs/design.md#what-is-trusted) states what the kernel trusts and what is out of scope.

## Reporting a vulnerability

Please report security problems privately, through **Report a vulnerability** on the [Security tab](https://github.com/kest-os/kest/security) of the repository. Do not open a public issue.

Useful reports include a problem in:

- the kernel's validation of what the loader hands over,
- memory ownership or page-table protection,
- the build and test tooling, for example a way for a pinned input to be replaced unnoticed.

Include the commit you tested, what you did and what happened. A failing test or a boot log from `target/kest/guests/` helps a great deal.

You will get an acknowledgement, an assessment and, if the report is confirmed, credit in the fix unless you prefer otherwise.
