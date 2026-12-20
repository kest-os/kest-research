# Frame search

Run `cargo xtask frames` on the host to compare the current search with the rotating search used by `cargo xtask stress`. Rotation advances to the next word after every successful allocation. The [runner](../tools/xtask/src/frames.rs) makes single-frame requests through the [pool](../kernel/core/src/frames.rs). One unit of work is one 64-bit bitmap word read by the [search](architecture.md#frames). A match includes its last word. An unsuccessful attempt counts every word it reads. The count excludes ownership checks, clearing and release.

Each search starts with a new pool. The [ownership model](../tools/xtask/src/frames/replay.rs) lists the free frame numbers directly from the extents. It checks that each success claims a free frame and clears that same frame, and that exhaustion occurs only with no free frames and no clearing. It checks counts after every request, including setup, and the full pool after returning the remaining frames. The searches must agree on which requests succeed. `Different` counts measured successes that chose different frames.

The mean includes failures. `Step` is the first request that reaches the maximum. The table measures logical reads. It says nothing about cache misses or elapsed time.

| Workload | Measured requests |
| --- | --- |
| `empty` | Try an inventory with no frames. |
| `fresh` | Take every frame from a pool with no owners. |
| `churn` | Keep eight boot frames and repeatedly take and release six more. |
| `fragmented` | Refill scattered holes after releasing three handles out of every 256. |
| `nearly-full` | Release one handle at a time and immediately refill the only hole. |
| `exhausted` | Keep every frame in use and ask for more. |
| `worst` | Refill the last hole in a maximally padded bitmap, then try again. |

Every extent starts on a new word. With 256 extents, frame zero and 255 gaps leave at most 65,280 frames on the [reference machine](architecture.md#the-reference-machine). Each extent adds at most 63 padding bits. This gives a maximum of 1,272 words. Fewer extents save one gap each but lose up to 63 padding bits each. The worst case reaches the bound with 255 single-frame extents followed by one long extent.

## Time and code size

Run `cargo xtask frames bench` on a quiet host. The [runner](../tools/xtask/src/frames/bench.rs) builds both searches in separate copies and runs every QEMU scenario for each. Both must pass the same named scenarios and checks. Code size comes from the [executable segment](../tools/xtask/src/observe.rs) of each checked image, as in `cargo xtask build`. This includes all the code linked into that image.

The timings cover the host pool built with the [kernel profile](../Cargo.toml). Each [search](../kernel/core/src/bitmap.rs) runs as a separate function so both pay the same call cost. Give a new candidate the same signature and prevent inlining on the host. Each sample times the measured requests, including releases, handle updates and recording the returned and cleared frame numbers. The host records a clear without writing a frame. Setup, word counting, the ownership model and cleanup are outside the timer. Every batch must match its search's checked replay and restore every pool before the runner prints either table.

After one warmup per search, nine samples alternate which search runs first. Each row gives the attempts per sample, the median nanoseconds per attempt and the individual samples in run order. A batch can use several independently prepared pools to spread the cost of reading the clock. Only a sequence of failed takes can repeat on one unchanged pool. Compare repeated runs on the same host. These timings can vary with host load and do not measure a boot in QEMU.

## Saved requests

Use `cargo xtask frames replay target/kest/frames/fragmented.trace` to check a saved workload with both searches. Replay reads only the requests. It leaves the files untouched. A disagreement identifies the search, the setup or measured step and the failed check.

Each `target/kest/frames/NAME.trace` starts with zero or more `extent FIRST END` lines. Frame numbers start at `FIRST` and stop before `END`. The pool starts with every frame free.

```text
extent 1 2
extent 7 8
take 0
take 1
measure
release 1
take 1
take 2
```

A successful `take ID` binds a free frame to a handle. Exhaustion leaves the handle unused. `release ID` returns the frame held by that handle. The requests therefore stay the same if a search chooses different frames.

Setup before `measure` establishes the live handles and search hint. The files `NAME.tsv` and `NAME.rotating.tsv` list the results of the current and rotating searches. Each row gives the allocation step, the resulting frame number or `exhausted`, and the words read. Step numbers start at one after `measure` and include releases. In the example the two attempts are at steps 2 and 3.

## Reducing a failure

Run the [reducer](../tools/xtask/src/frames/reduce.rs) on the revision that failed. Save its output to a separate file so you keep the original requests.

```sh
cargo xtask frames reduce failing.trace > small.trace
cargo xtask frames replay small.trace
```

The reducer keeps the extents and tries deleting blocks of requests, then single requests. Deleting a successful take also deletes its matching release. Each shorter trace must still use valid handles through the end and contain a measured take. Replay must report the same search, phase and ownership failure. The step number can change.

Only the trace goes to standard output. Standard error gives the request counts and the remaining failure. Equal counts mean no cut worked. A passing or invalid input returns an error and prints no trace.
