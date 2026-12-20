# Frame search

Run `cargo xtask frames` on the host. The [runner](../tools/xtask/src/frames.rs) makes single-frame requests through the [pool](../kernel/core/src/frames.rs). One unit of work is one 64-bit bitmap word read by the [search](architecture.md#frames). A match includes its last word. An unsuccessful attempt counts every word it reads. The count excludes ownership checks, clearing and release.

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

## Saved requests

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

Setup before `measure` establishes the live handles and search hint. The companion `NAME.tsv` lists each subsequent allocation attempt, the resulting frame number or `exhausted`, and the words read. Step numbers start at one after `measure` and include releases. In the example the two attempts are at steps 2 and 3.
