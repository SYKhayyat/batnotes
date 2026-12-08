# Performance — measured, not promised

SRS §5.1 first stated four numbers that had never been measured. D8 replaced
them with measurements. The method is a test, so the numbers can be reproduced
and the next person does not have to trust this page:

```sh
cargo test --release --test perf -- --ignored --nocapture
```

It builds 10,000 notes in a temporary folder — half of them Hebrew, all with
three lines of body, written as ordinary files through `std::fs` — then
measures what the app actually does: index build, search, and the per-keystroke
scan. Resident memory comes from `/proc/self/statm` inside the same process,
before and after the notes are loaded.

## Numbers (x86_64 Linux, release build, 10,000 notes)

| What | Measured | SRS target |
|---|---|---|
| Search, 10k notes, content query | **1.9 ms** median, 2.6 ms worst | < 150 ms |
| Search, 10k notes, name query | **1.5 ms** | < 150 ms |
| Search, 10k notes, Hebrew query | **1.6 ms** | < 150 ms |
| One keystroke's scan (the UI thread only hands it to the worker) | **2.2 ms** median, 2.6 ms worst | < 16 ms |
| Resident memory with 10k notes loaded | **13.4 MB** (10.2 MB of it is the notes) | < 80 MB |
| Index build: list + read + lowercase 10k files | **553 ms** (a second run: 621 ms) | see below |
| Showing the overlay once the index exists | no disk work; one `present()` | < 50 ms perceived |

## What the numbers changed

- **Search and memory are far inside the targets**, so the worker thread and
  the lowercase-once index stay as they are. Nothing here needs an index file,
  a database or incremental cleverness.
- **The typing budget is met by a wide margin**, and the scan does not run on
  the UI thread anyway: 2.4 ms is what the worker pays, after a 120 ms debounce.
- **The 50 ms "open" target does not describe the index build.** It never did:
  showing the overlay presents a window that already exists and lists rows that
  are already in memory. Building the index from disk is a startup cost (and
  the cost of an explicit *Rebuild index*), and at 10,000 notes it is about
  0.6 s, once.
- **A library refresh is the same ~0.6 s.** `OpenLibrary` re-reads the folders,
  which is deliberate — another program may have changed them — so a 10k-note
  library takes about half a second to refresh. It is not on the capture path
  and does not block typing.
