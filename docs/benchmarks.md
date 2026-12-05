# Benchmarks

Published runs of the storage benchmark
([design §17](design.md#the-storage-benchmark)). Each names the machine
and the command, so it can be repeated. Numbers from different machines
do not compare; numbers from the same machine and command do.

## Storage

### `LogStorage` (v0), 2026-12-05 — the M3 baseline

Machine: Apple M3 Pro, 36 GB, internal SSD, macOS 26.7.3.

```sh
cargo run --release -p bench          # 10,000 products, seed 1
```

```text
storage: log (v0) on macos aarch64
data: 10000 products (40 per category), seed 1: 223034 live keys, 7.9 MiB live, 378.6 MiB written
load: 989 batches in 5.41s (183 batches/s)
latency (warm reads, closed loop):
                 count       p50       p90       p99     p99.9    p99.99       max
load               989    6.00ms    8.06ms    9.11ms   13.18ms   13.18ms   13.18ms
write             2000    2.54ms    3.62ms    4.92ms    9.57ms   11.51ms   11.51ms
get              20000     1.2µs     1.6µs     2.6µs     5.8µs    14.5µs    22.7µs
get_missing      20000     166ns     250ns     335ns     459ns     543ns     625ns
scan_forward      2000    32.8µs    39.2µs    45.1µs    82.4µs   593.5µs   593.5µs
scan_reverse      2000    32.8µs    38.9µs    44.5µs    82.9µs   100.0µs   100.0µs
open: reopen 1.85s, heap held 86.3 MiB (386.9 MiB per million keys)
disk: 382.9 MiB after writes (space amp 48.64), compaction 1.95s wrote 10.7 MiB, 11.0 MiB after (space amp 1.40), reopen after 90.65ms
write amplification at least 1.04
```

What it says:

- **Writes cost a sync.** On macOS a durable write waits for
  `F_FULLFSYNC`, about 2.5 ms at the median; every storage pays it, so
  the LSM will not change it. Group commit would share it.
- **Reads are cheap because everything is in memory.** A read of a
  missing key never touches the disk: the in-memory index already knows.
  An LSM has to ask its files — Bloom filters will decide how close it
  gets.
- **Memory is the limit M3 removes.** About 390 MiB of heap per million
  live keys: each key is copied, sits in a `BTreeMap`, and holds a
  vector of versions. A 5M-variant store has tens of millions of keys.
- **Start-up replays everything ever written.** 1.85 s before the log
  rewrite, 91 ms after it. The rewrite is by hand, so in practice start-up
  grows with the log.
- **Most bytes written die.** The import asked for 378.6 MiB to keep
  7.9 MiB live: each batch of 64 operations rewrites the posting blocks
  and term lists it touches, up to 8 KiB each. The storage itself adds
  little (write amplification 1.04), but the catalog's own amplification
  is about 48. That is above the storage, and the case for bulk import
  as its own path (#70).
- **The log rewrite only covers closed segments.** A segment closes at
  64 MiB; a smaller store has everything in the active segment, and
  `compact()` reclaims nothing (try `--products 2000`).

## Table format

### One table of the benchmark catalog, 2026-12-05 (#65)

Same machine as above. The 223,034 live keys and values of the 10,000-
product catalog, written as one table at three block sizes; 20,000 point
reads of present and of absent keys, 2,000 scans of 50 versions, warm.

```sh
cargo run --release -p bench --example table
```

```text
223034 live keys, 7.9 MiB of keys and values
block 1.0 KiB: file 8.8 MiB (7264 blocks), written in 49.66ms, open holds 747.3 KiB; get p50 1.9µs p99 2.9µs, missing p50 42ns p99 208ns, scan 50 p50 8.4µs p99 13.3µs
block 4.0 KiB: file 8.6 MiB (1966 blocks), written in 35.37ms, open holds 401.0 KiB; get p50 3.4µs p99 5.1µs, missing p50 42ns p99 250ns, scan 50 p50 13.1µs p99 33.3µs
block 16.0 KiB: file 8.6 MiB (524 blocks), written in 43.35ms, open holds 306.7 KiB; get p50 9.2µs p99 12.6µs, missing p50 42ns p99 291ns, scan 50 p50 37.9µs p99 106.5µs
```

The storage uses 4 KiB. Against `LogStorage` on the same keys: 401 KiB
held in memory instead of 86 MiB; a read of a present key 3.4 µs instead
of 1.2 µs, since every read checks a whole block's checksum (a block cache
comes with #66); an absent key 42 ns, the filter answering. Before the
checksum was computed eight bytes at a time, a 4 KiB read took 10 µs.

