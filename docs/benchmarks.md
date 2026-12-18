# Benchmarks

Published runs of the storage benchmark
([design §17](design.md#the-storage-benchmark)) and of the comparison
with the typical stack ([below](#against-the-typical-stack)). Each names
the machine and the command, so it can be repeated. Numbers from different machines
do not compare; numbers from the same machine and command do.

**Heap numbers before 2026-12-06 (#81) are too high.** The heap counter
added every reallocation's growth twice. The M3 comparison below was
re-measured with the counter fixed (LSM 1.4 and 13.3 MiB, `LogStorage`
61.2 and 604.0 MiB, about 275 MiB per million keys instead of 387); the
earlier runs (#63–#69) keep their numbers as printed then, each too high
by a similar share.

## Storage

### M3: v0 against the LSM, 2026-12-06 (#71)

Machine: Apple M3 Pro, 36 GB, internal SSD, macOS 26.7.3. Both storages,
one after the other, same seed. Write latencies are the medians of three
runs each, because a sync on this machine jumps between two modes, about
1.8 and 2.9 ms at the median, from run to run, for both storages alike
([design](design.md#the-comparison-with-v0)).

```sh
cargo run --release -p bench -- --storage lsm [--products 100000]
cargo run --release -p bench -- --storage log [--products 100000]
cargo run --release -p bench --example write_latency
```

**10,000 products** (223,034 live keys, 7.9 MiB live, 378.6 MiB asked to
be written):

| | LSM | LogStorage |
|---|---|---|
| write p50, three runs | 2.93 / 1.84 / 2.88 ms | 2.85 / 1.73 / 1.78 ms |
| write p99, three runs | 4.15 / 4.05 / 4.11 ms | 5.14 / 4.01 / 4.00 ms |
| load | 4.96 s | 4.69 s |
| point read p50 / p99 | 1.7 / 13.0 µs | **1.3 / 2.5 µs** |
| missing key p50 | 417 ns | **166 ns** |
| scan of 50, p50 | 49.7 µs | **31.0 µs** |
| heap held | **1.4 MiB** | 61.2 MiB |
| reopen | **33 ms** | 534 ms |
| disk after the writes | **17.9 MiB** | 382.9 MiB |
| disk after compaction | **8.6 MiB** | 11.0 MiB |
| import | 1,958 products/s | **2,272 products/s** |
| unchanged re-sync | 2,448 products/s | **2,608 products/s** |
| write amplification | 1.17, counted | at least 1.04 |

**100,000 products** (2,189,212 live keys, 74.7 MiB live, 6.05 GiB asked
to be written), one run each:

| | LSM | LogStorage |
|---|---|---|
| write p50 / p99 | 2.97 / 5.70 ms | 3.00 / 4.05 ms |
| load | 57.8 s | 52.8 s |
| point read p50 / p99 | 4.9 / 139.3 µs | **3.0 / 61.7 µs** |
| missing key p50 | 459 ns | **167 ns** |
| scan of 50, p50 | 158.7 µs | **33.0 µs** |
| heap held | **13.3 MiB** | 604.0 MiB |
| reopen | **83 ms** | 8.32 s |
| disk after the writes | **94.1 MiB** | 6.09 GiB |
| disk after compaction | **95.4 MiB** | 113.0 MiB |
| import | 1,557 products/s | **2,138 products/s** |
| unchanged re-sync | 2,405 products/s | **2,956 products/s** |
| write amplification | 1.27, counted | at least 1.02 |

What it says:

- **The LSM does what M3 was for.** Memory held 45 times smaller, reopen
  100 times faster, and the disk never holds dead data waiting for a
  rewrite by hand: 94 MiB where `LogStorage` held 6 GiB until compacted.
- **It reads slower.** `LogStorage` keeps every key in memory and goes
  to disk once; the LSM asks memtables, level 0 and a table per level.
  Point reads stay in microseconds; scans are about 5 times slower on the
  larger catalog.
- **It imports slower**, 14 to 27%: each chunk's batch also feeds flushes
  and compaction.
- **Writes are a sync on both.** After #71, the two are level within the
  run-to-run spread of the sync itself.
- **The hazards M3 named have their own runs**, below: tombstones under
  rank changes (#68), a write burst (#69) and an import beside the
  write-to-visible probe (#70).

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

### `LsmStorage`, 2026-12-05 (#66)

Same machine. Both storages were run one after the other, so the two
compare; the `LogStorage` numbers differ a little from the baseline above. No compaction yet (#67): after the import, 91 tables.

```sh
cargo run --release -p bench -- --storage lsm
cargo run --release -p bench -- --storage log
```

```text
storage: lsm on macos aarch64
data: 10000 products (40 per category), seed 1: 223034 live keys, 7.9 MiB live, 378.6 MiB written
load: 989 batches in 5.96s (166 batches/s)
latency (warm reads, closed loop):
                 count       p50       p90       p99     p99.9    p99.99       max
load               989    5.34ms   10.09ms   14.81ms   19.34ms   19.34ms   19.34ms
write             2000    2.97ms    3.93ms    4.42ms    9.96ms   12.86ms   12.86ms
get              20000     3.1µs     5.7µs    15.2µs    30.2µs    49.2µs    60.1µs
get_missing      20000     3.6µs     5.0µs    11.8µs    23.8µs    42.2µs    43.8µs
scan_forward      2000   593.9µs   872.4µs   974.8µs    1.01ms   11.59ms   11.59ms
scan_reverse      2000   585.7µs   868.4µs   978.9µs    1.00ms    1.22ms    1.22ms
open: reopen 40.00ms, heap held 7.1 MiB (32.0 MiB per million keys)
disk: 76.6 MiB after writes (space amp 9.74), compaction 23.57ms wrote 92.8 KiB, 74.1 MiB after (space amp 9.42), reopen after 10.09ms
write amplification at least 0.20

storage: log (v0) on macos aarch64
data: 10000 products (40 per category), seed 1: 223034 live keys, 7.9 MiB live, 378.6 MiB written
load: 989 batches in 4.80s (206 batches/s)
latency (warm reads, closed loop):
                 count       p50       p90       p99     p99.9    p99.99       max
load               989    4.95ms    7.11ms    9.57ms   13.43ms   13.43ms   13.43ms
write             2000    1.95ms    3.46ms    4.06ms    6.06ms    8.91ms    8.91ms
get              20000     1.2µs     1.4µs     2.3µs     5.0µs    12.7µs   735.7µs
get_missing      20000     166ns     209ns     333ns     459ns     587ns     3.3µs
scan_forward      2000    29.6µs    36.6µs    41.5µs    57.3µs   259.2µs   259.2µs
scan_reverse      2000    30.0µs    36.6µs    41.2µs    53.2µs    58.1µs    58.1µs
open: reopen 549.15ms, heap held 86.3 MiB (386.9 MiB per million keys)
disk: 382.9 MiB after writes (space amp 48.64), compaction 589.48ms wrote 10.7 MiB, 11.0 MiB after (space amp 1.40), reopen after 60.29ms
write amplification at least 1.04
```

What it says:

- **Memory and start-up: what M3 is for.** 7.1 MiB of heap instead of
  86 MiB — 12 times less, and it no longer grows with the keys: what is
  left is the open tables' indexes and filters, the memtable and the
  block cache. Reopening replays only the log after the last flush:
  40 ms instead of 0.55 s.
- **Reads pay for the missing compaction.** 91 tables, each asked in
  turn. A missing key costs a Bloom filter probe per table, about 40 ns
  each: 3.6 µs instead of 166 ns. A scan positions a cursor in every
  table, reading and checking a block in each: 0.6 ms instead of 30 µs.
  Compaction (#67) merges them into a few non-overlapping files.
- **Less disk.** A flush keeps only the newest version of each key, so
  the 378.6 MiB the catalog asked to write became 76.6 MiB of tables;
  "compaction" here is only the last flush, which leaves the log empty.
- **Writes got slower, and it is not yet explained.** 2.97 ms at the
  median instead of 1.95 ms, and the import 24% slower. The likely cause
  is the flusher's syncs — table, directory, manifest, directory, about
  five `F_FULLFSYNC` per flush, each flushing the whole drive cache —
  competing with the log's. To be checked in #71, before the comparison
  is published.

### `LsmStorage` with compaction, 2026-12-05 (#67)

Same machine and commands as the run above; both storages run one after
the other again. After the run, 5 tables are left, all in level 1.

```text
storage: lsm on macos aarch64
data: 10000 products (40 per category), seed 1: 223034 live keys, 7.9 MiB live, 378.6 MiB written
load: 989 batches in 6.26s (158 batches/s)
latency (warm reads, closed loop):
                 count       p50       p90       p99     p99.9    p99.99       max
load               989    5.93ms   11.14ms   17.17ms   20.87ms   20.87ms   20.87ms
write             2000    2.92ms    3.88ms    4.36ms    8.06ms    9.77ms    9.77ms
get              20000     1.8µs     5.2µs    18.0µs    30.7µs    59.4µs   105.3µs
get_missing      20000     459ns     875ns     2.1µs     5.7µs    16.6µs    34.6µs
scan_forward      2000    50.2µs    57.1µs    67.6µs    80.4µs   347.5µs   347.5µs
scan_reverse      2000    48.9µs    60.7µs    72.7µs    82.4µs    85.4µs    85.4µs
open: reopen 9.88ms, heap held 3.8 MiB (17.1 MiB per million keys)
disk: 12.3 MiB after writes (space amp 1.57), compaction 109.10ms wrote 8.6 MiB, 8.6 MiB after (space amp 1.10), reopen after 2.44ms
write amplification 1.36 (514.2 MiB written, counted by the storage)

storage: log (v0) on macos aarch64
load: 989 batches in 4.82s (205 batches/s)
write             2000    1.86ms    3.42ms    4.10ms    7.90ms   16.48ms   16.48ms
get              20000     1.2µs     1.4µs     2.1µs     4.2µs     8.4µs    15.8µs
get_missing      20000     166ns     209ns     335ns     417ns     587ns     6.5µs
scan_forward      2000    29.8µs    36.6µs    40.7µs    53.8µs   175.9µs   175.9µs
open: reopen 486.16ms, heap held 86.3 MiB (386.9 MiB per million keys)
disk: 382.9 MiB after writes (space amp 48.64), …
```

What it says:

- **Reads came back.** Against the LSM without compaction: a missing key
  459 ns instead of 3.6 µs, a scan 50 µs instead of 0.6 ms. Still behind
  `LogStorage`, whose index is all in memory: a read here asks the
  memtables, up to four level 0 tables and one table in level 1.
- **Disk and memory shrank again.** 12.3 MiB after the writes (space
  amplification 1.57, from 9.74), 3.8 MiB of heap, a 10 ms reopen.
- **Write amplification 1.36, now exact.** The log takes most of it —
  every batch, as written — and flushes and compactions the rest. Small,
  because this catalog fits in level 1: a larger store, with data in
  deeper levels, pays about 10× per level.
- **Writes are still slower than `LogStorage`, still unexplained.**
  2.92 ms at the median against 1.86 ms; the import 30% slower. The
  suspicion stays the background threads' syncs; #71 measures it.

### Best sellers under rank changes, 2026-12-06 (#68)

Same machine. One category of 2,000 products; rounds of 1,000 swaps, a
product picked with a strong skew to the top trading places with the
one above; page 1 (24 products, through the catalog) read 300 times
after each round. For the LSM, the loaded catalog is compacted into
tables first. Every fourth round shown.

```sh
cargo run --release -p bench --example ranks -- lsm 2000 40        # 4 MiB memtables
cargo run --release -p bench --example ranks -- lsm 2000 40 256    # 256 KiB memtables
cargo run --release -p bench --example ranks -- log 2000 40
```

Before (#67), 4 MiB memtables — page 1 climbs as the memtable fills:

```text
   swaps  page1 p50        p99        max
       0     65.5µs     80.4µs    121.1µs  memtables 1 (0 KiB), tables by level [1, 0, 0]
    5000    210.9µs    290.8µs    345.2µs  memtables 1 (1542 KiB), tables by level [1, 0, 0]
   13000    462.8µs    868.4µs     1.03ms  memtables 1 (4003 KiB), tables by level [1, 0, 0]
   17000    229.4µs    395.3µs    439.8µs  memtables 1 (1143 KiB), tables by level [2, 0, 0]
   25000    499.7µs    933.9µs     1.10ms  memtables 1 (3630 KiB), tables by level [2, 0, 0]
   37000    548.9µs     1.03ms     1.16ms  memtables 1 (3247 KiB), tables by level [3, 0, 0]
```

After, 4 MiB memtables — pruning keeps the range clean:

```text
   swaps  page1 p50        p99        max
       0     52.2µs     61.4µs    106.6µs  memtables 1 (0 KiB), tables by level [1, 0, 0]
    5000     78.3µs    110.6µs    122.2µs  memtables 1 (378 KiB), tables by level [1, 0, 0]
   13000     83.5µs    113.2µs    171.3µs  memtables 1 (524 KiB), tables by level [1, 0, 0]
   21000    101.4µs    162.8µs    246.7µs  memtables 1 (646 KiB), tables by level [1, 0, 0]
   29000    101.9µs    146.4µs    202.8µs  memtables 1 (760 KiB), tables by level [1, 0, 0]
   37000    109.6µs    153.6µs    221.0µs  memtables 1 (878 KiB), tables by level [1, 0, 0]
```

The worst p99 of any round, after: 205, 217 and 279 µs over three runs
— the bound #68 states is 300 µs. `LogStorage`, the same rounds: p50
62–92 µs, p99 81–265 µs. With 256 KiB memtables, which flush and compact
every few rounds: before, p99 up to 257 µs in every third round (the
only ones recorded); after, up to 209 µs in any round, the p50
moving with the number of level 0 tables (each adds a cursor to the
scan) between 53 and 127 µs.

The catalog benchmark after #68: write amplification 1.17 (was 1.36),
heap held 2.0 MiB, the other numbers as in the run above.

### A write burst, 2026-12-06 (#69)

Same machine. 400,000 hot keys written and compacted, then for 30 s:
four writers rewrite random hot keys in batches of 2,048 (520 KiB), a
reader does three point reads for each scan of 20 hot keys, and a
storefront writer sends a one-key write every 20 ms at normal priority.
Every third second shown.

```sh
cargo run --release -p bench --example burst -- 30 4 400000 normal
cargo run --release -p bench --example burst -- 30 4 400000 bulk
```

Before (#68), no backpressure:

```text
   s     MiB/s    L0 frozen   read p50        p99        max
   1      73.7    15      2      5.3µs     79.9µs     1.43ms
   5      68.8    43      1      8.0µs    938.0µs     1.68ms
  10      70.3   101      2      8.6µs     1.04ms     1.88ms
  14      72.8   127      2      9.2µs     1.13ms     2.03ms
  25      67.4   146      2     10.2µs     1.29ms     3.26ms
  28      65.9   129      1     10.7µs     1.36ms     2.63ms
```

After, burst at normal priority — the storefront writer waits with it:

```text
   s     MiB/s    L0 frozen   read p50        p99        max     held   typed p99
   1      60.1    13      0      5.2µs     73.2µs     1.38ms 952.07ms     46.12ms
   7      44.4    13      0      5.5µs     89.1µs     1.38ms    3.52s    615.99ms
  13      26.4    13      0      5.7µs     94.7µs     1.40ms 419.50ms     40.99ms
  19      20.0     1      0      5.7µs    100.9µs     1.35ms    3.71s    658.08ms
  28      19.0     3      1      5.6µs     99.8µs     1.32ms    3.58s    665.50ms
```

After, burst at bulk priority:

```text
   s     MiB/s    L0 frozen   read p50        p99        max     held   typed p99
   1      43.9     1      0      4.9µs     50.4µs     1.38ms    2.41s     21.60ms
   7      27.3     8      0      5.2µs     59.6µs     1.30ms    2.96s     27.61ms
  13      27.3     7      1      5.3µs     62.2µs     1.30ms    3.09s     23.17ms
  19      22.0     0      1      5.3µs     62.2µs     1.29ms    3.11s     28.55ms
  28      26.4     3      1      5.3µs     63.0µs     1.35ms    2.90s     22.45ms
```

Over every second, not only those shown: at normal priority level 0 at
most 14, read p99 at most 104 µs, storefront p99 up to 0.75 s; at bulk
priority level 0 at most 8, read p99 at most 65 µs, storefront p99 at
most 34 ms.

`held` is the time writers spent delayed or waiting in that second,
summed over the writers. With a single bulk writer, the storefront
writer's p99 is 13 to 15 ms: the sync of the one 520 KiB batch it waits
behind. The reads' max, about 1.3 ms in every run and in the first
second before level 0 grows, is not level 0; p99 is what the bound
holds. The catalog benchmark after #69 is unchanged.

### Bulk import, 2026-12-06 (#70)

Same machine. The benchmark's 10,000-product catalog imported through the
catalog in chunks of 100 operations into a new storage, then imported
again unchanged (the last line of `cargo run --release -p bench`):

```text
lsm: import: 10000 products in 612 chunks of 100 operations, 5.12s (1954 products/s); an unchanged re-sync 4.41s (2266 products/s)
log: import: 10000 products in 612 chunks of 100 operations, 4.13s (2424 products/s); an unchanged re-sync 3.54s (2824 products/s)
```

The write-to-visible probe, 3,000 price changes at 300/s on the LSM, with
and without an import of 30,000 products beside it:

```sh
cargo run --release -p probe -- --dir DIR --writes 3000 --rate 300 [--import 30000 --import-chunk N]
```

| | ack p50 | ack p99 | stale reads | import |
|---|---|---|---|---|
| no import | 2.57 ms | 4.85 ms | 0 | — |
| import, chunks of 200, before the tenant lock let typed writes first | 72.35 ms | 452.98 ms | 0 | 2,661 products/s |
| import, chunks of 200 | 13–17 ms | 86–118 ms | 0 | 2,639–2,864 products/s |
| import, chunks of 100 | 6.82 ms | 39.58 ms | 0 | 2,571 products/s |
| import, chunks of 50 | 4.85 ms | 34.34 ms | 0 | 2,265 products/s |
| import, chunks of 20 | 4.13 ms | 27.66 ms | 0 | 1,483 products/s |

Every write was seen on every surface in every run.

### Cursor by segment, 2026-12-14 (#148)

A scan positioned in a table decoded the whole data block (about 4 KiB)
into a vector. A cursor now decodes only the restart segment it is in
([design §13](design.md#written-from-scratch-in-steps)). The change is
[#160](https://github.com/andrevnobre/commerce-db/pull/160). Both sides
below run the stack with the same Debezium image, repinned in
[#161](https://github.com/andrevnobre/commerce-db/pull/161) because the
old digest had been deleted from quay.io. The stack was not run.

Linux: one `c7g.4xlarge` per side (`crates/compare/linux/aws.sh`, as in
#136 and #139), before at `251e6d5` and after at `a956951`, both with
the repinned image. Three runs each, min–max, the engine's speed units
(`compare speed`, 1 to 256 clients, 10 s per level). Raw reports and
`summarize.py` are in [`results/148/`](results/148/).

Throughput in requests a second, at 1, 16 and 256 clients (the 64-client
level is in the raw reports):

| | before | after | after ÷ before |
|---|---|---|---|
| search, 1 client | 264 | 357–359 | 1.35× |
| search, 16 clients | 1,755–1,800 | 2,796–2,808 | 1.58× |
| search, 256 clients | 1,760–1,803 | 2,918–2,930 | 1.65× |
| listing, cold, 1 client | 699–703 | 1,341–1,372 | 1.94× |
| listing, cold, 16 clients | 3,768–3,832 | 8,461–8,766 | 2.26× |
| listing, cold, 256 clients | 3,851–4,070 | 8,683–9,260 | 2.23× |
| related, cold, 1 client | 2,683–2,836 | 3,947–4,079 | 1.44× |
| related, cold, 256 clients | 24,282–25,090 | 36,311–36,752 | 1.47× |
| page, cold, 256 clients | 25,868–26,419 | 29,215–29,816 | 1.13× |
| facet counts, 256 clients | 8,285–8,425 | 10,576–10,628 | 1.27× |
| warm pages, listings, related | | | 0.99–1.06× |

The warm reads do not move: a kept answer reads no products, so there
is no scan to save.

**Writes at 64 and 256 clients rose, and a rerun confirmed it.** One
tenant's writes, three runs each: at 16 clients, 2,004–2,029 before and
2,091–2,104 after (1.04×). At 64 clients, 2,912–3,086 before and 5,149–5,204
after (1.73×). At 256 clients, 3,042–3,301 before and 4,763–4,820 after
(1.52×). The first measurement (3,056–3,102 and 4,998–5,038 at 64) and the
rerun, on two more instances, agree. The raw reports of the rerun are in
[`results/148/rerun-before/`](results/148/rerun-before/) and
[`results/148/rerun-after/`](results/148/rerun-after/).

The cause is the tenant's write lock, not compaction. A write holds its
tenant's lock while it works out the index changes: two prefix scans over
the product's keys, and the scan that collects expired idempotency
records. Those scans use the cursor, which now decodes one restart segment
instead of the whole block, so the lock is held for less time. With one
tenant, every write queues on that lock once enough clients keep it busy.
At one client the log sync dominates, which is why nothing moves there.

What was measured, on the Mac, where the storage crate is the only
difference between v0.7.0 and this change:

- Engine writes over gRPC, two runs each. At 64 clients, 5,957–6,387 a
  second before and 7,931–8,135 after. At 256, 5,771–6,007 before and
  8,234–8,284 after. At 1 and 16 clients the runs overlap.
- Lock held per write, at 64 clients in steady state: about 150 µs
  before, about 85 µs after. Mean wait for the lock: about 3.5 ms before,
  about 1.2 ms after. These come from a temporary counter around the lock,
  which is not in the repository.
- Mutex waits in a 12-second sample of the server: about 233,000 samples
  before, 108,000 after, all of them in the tenant lock.
- Compaction backpressure is not the cause. The storage alone, with 64
  writers and no catalog, delayed no write in either version: level 0
  never reached the slowdown threshold of 8 tables.

The Linux rise is larger, 1.73× at 64 clients, and was not profiled there.
The same lock is the likely cause, but that is not measured on Linux yet.
The write row of the comparison stays as it was measured in v0.7.0: the
stack was not measured again on the same runs, so the rows would not be
comparable.

On the Mac, alone, the same change made search about 2.4 times faster at
64 clients (2,024–2,139 to 4,957–5,155 a second), with the same
command. The Linux gain is smaller because the search there is more
CPU-bound on the slower cores: 264 a second against 466 on the Mac, with
one client.

The Mac numbers came from `compare speed --mode warm --ops search`, with
the catalog from `stack export`. `compare export` gives a different
catalog and does not reproduce them.

### Backups: what a writer waits for (#173)

Machine: Apple M3 Pro, 36 GB, internal SSD, macOS 26.7.3. A writer thread
writes small price updates for the whole run, while five backups are taken
one after another, half a second apart. Each write is timed and counted as
"during a backup" if it overlapped one. Medians of three runs each; the
backup durations are the medians of all fifteen backups.

```sh
cargo run --release -p bench --example backup_pause -- --mib 64 --backups 5
cargo run --release -p bench --example backup_pause -- --mib 256 --backups 5
```

| | 64 MiB (28 tables) | 256 MiB (124 tables) |
|---|---|---|
| backup, median | 54.2 ms | 108.6 ms |
| writes outside a backup, p50 / max | 1.82 / 7.94 ms | 1.79 / 10.07 ms |
| writes during a backup, count | 13 | 16 |
| writes during a backup, p50 | 2.8 ms | 3.0 ms |
| writes during a backup, max | 57.9 ms | 113.7 ms |

The writes that wait are the ones that overlap a backup, and they wait for
the whole backup: the writer, flush and manifest locks are held from the
checkpoint to the end of the copy (`lsm/backup.rs`). The longest wait is
about the length of one backup.

Where the time goes, from one 256 MiB run with the phases timed (not kept in
the code):

- hard-linking the 124 tables: 85–91 ms;
- copying the active log segment up to the checkpoint: 4–7 ms;
- syncing the directories and writing the manifest: 6–11 ms.

Linking is the cost, not copying. On this disk one `link` takes about 0.4 ms
alone (124 links in 49 ms, timed in a loop with no storage around it), so
the pause grows with the number of tables, which grows with the data (28
tables at 64 MiB, 124 at 256 MiB). The design note that linking is "instant"
was wrong for this file system.

## Tenants

### Neighbours, 2026-12-06 (#81)

> **Inflated by the benchmark itself** — measured with an allocator that
> made every thread queue on shared counters; the ratios here are not the
> engine's. See [The measuring mistake](#the-measuring-mistake-2026-12-07-88).

The M4 baseline ([design](design.md#the-neighbours-benchmark)): 1,000
small tenants of 50 products, 4 of them probed at 20 price changes a
second for 30 s, alone and then beside a big tenant of 20,000 products
that imports 20,000 more, takes 50 price changes a second and is read by
4 threads. Machine: Apple M3 Pro, 36 GB, internal SSD, macOS 26.7.3. Two
runs of the same command, about three minutes each.

```sh
cargo run --release -p probe -- neighbours
```

Small tenants, second run (2,400 writes; latencies from when each write
was due):

| | alone p50 | alone p99 | beside p50 | beside p99 | p99 × |
|---|---|---|---|---|---|
| ack | 11.1 ms | 24.4 ms | 13.9 ms | 108.0 ms | 4.4 |
| read | 13.1 µs | 3.59 ms | 12.9 µs | 6.72 ms | 1.9 |
| → page | 13.6 ms | 26.6 ms | 16.2 ms | 113.8 ms | 4.3 |
| → listing | 24.4 ms | 32.6 ms | 41.9 ms | 140.5 ms | 4.3 |
| → related | 14.8 ms | 27.3 ms | 17.6 ms | 114.8 ms | 4.2 |
| → facets | 23.2 ms | 32.2 ms | 34.9 ms | 146.8 ms | 4.6 |
| → search | 22.7 ms | 31.9 ms | 30.9 ms | 133.7 ms | 4.2 |

The first run gave p99 ratios of 2.4 to 2.9 — its p99s alone were higher
(ack 41.7 ms), its p99s beside the same — so a ratio is read from the
median of three runs, not from one.

What the shared storage did, both runs alike:

| | alone | beside |
|---|---|---|
| stale reads | 0 | 0 |
| block cache hits | 100.0 % | 99.9 % (about 700 misses) |
| level 0 at most | 1 | 2 |
| writes delayed / stopped / busy | 0 / 0 / 0 | 0 / 0 / 0 |
| bytes logged | 0.5 MiB | 5.6–6.0 MiB |
| heap per small tenant | 17.8 KiB | 17.8 KiB |

- **Neither the cache nor backpressure hurts the small tenants.** What
  the big tenant adds is twelve times the bytes logged: import chunks
  are large synced batches, and a one-price write waits behind one at
  the single sync. The p50s barely move; the p99s are where a write
  lands behind a chunk.
- **Reads slow at the tail only**, from cores shared with the big
  tenant's readers and its import.
- **The big tenant falls behind itself.** Its own price changes had an
  acknowledgement p99 of 65–69 s against a schedule of 50 a second, and
  its import ran at 241–250 products/s, against 1,958 alone (#70).
- **A tenant costs about 18 KiB of heap** with 50 products, 2 KiB with
  2, outside the storage's own memory: it grows with the catalog, not with
  the number of tenants. A thousand small tenants hold about 18 MiB.

### Neighbours under an answer cap, 2026-12-07 (#87)

> **Inflated by the benchmark itself** — measured with an allocator that
> made every thread queue on shared counters; the ratios here are not the
> engine's. See [The measuring mistake](#the-measuring-mistake-2026-12-07-88).

The same benchmark with every tenant's answers capped at 8 MiB together,
so the big tenant's four readers fill the cap within seconds, run for
15 s a side. Same machine.

```sh
cargo run --release -p probe -- neighbours --seconds 15 --answer-memory 8
```

| | alone | beside |
|---|---|---|
| answers the 4 probed small tenants keep at the end | 295 (347 KiB) | 295 (347 KiB) |
| every tenant's answers | 0.3 MiB | 8.0 MiB, of 8.0 |
| answers pushed out by the cap | 0 | 6,676, all the big tenant's |
| heap per small tenant | 21.7 KiB | 21.7 KiB |

- **The small tenants keep every answer.** The cap is shared out among
  the tenants keeping answers, and the tenant furthest over its share
  gives back first: the big one, whose working set is the cap many times
  over. A global least-recently-used list would have pushed the small
  tenants' pages out between their reads.
- **Latency did not change with it**: small tenants' p99s beside were 3.1
  to 3.9 times alone, as in #81, for the reason #81 found — the shared
  sync — which #88 addresses.
- **The heap per tenant had grown to 21.7 KiB** from 17.8: the
  write-to-visible histogram of #84 was made at loading with every
  counter. It now grows to the highest bucket used, and the same run
  measured 19.8 KiB.

### Neighbours after group commit, 2026-12-07 (#88)

> **Inflated by the benchmark itself** — measured with an allocator that
> made every thread queue on shared counters; the ratios here are not the
> engine's. See [The measuring mistake](#the-measuring-mistake-2026-12-07-88).

The #81 benchmark, default settings, three runs of the same command
after group commit and fair backpressure (#88). Same machine.

| run | ack p99 alone | ack p99 beside | × | page × | listing × |
|---|---|---|---|---|---|
| 1 | 37.2 ms | 71.8 ms | 1.9 | 2.0 | 2.6 |
| 2 | 27.4 ms | 90.7 ms | 3.3 | 3.4 | 4.1 |
| 3 | 31.2 ms | 126.4 ms | 4.1 | 5.3 | 4.6 |

- **The median ratio is 3.3: M4's target of 2× is not met.** Before #88,
  runs gave 2.4 to 4.4 (#81) and 3.1 (#87).
- **Without the big tenant's import** (10 s, 100 small tenants), the
  ratio fell from 6.0 to 1.9: group commit removed the queue of syncs the
  big tenant's readers made worse. Without its readers it was 1.6 before
  any change; without both, 1.0.
- **What remains is the sync.** Timed inside the log beside the import,
  a group's sync took 3 to 34 ms; alone, 5 to 10. On macOS a sync is
  `F_FULLFSYNC`, which empties the drive's cache of everything the
  import's flushes and compactions left there. Syncing tables every MiB
  as they are written gave 3.0 to 3.2 and was not kept.
- Still no write delayed, stopped or refused with `Busy`, and no stale
  read. The big tenant's own ack p99 stays near a minute, behind its own
  import at its tenant lock.

### Neighbours on Linux, 2026-12-07 (#88)

> **Inflated by the benchmark itself** — measured with an allocator that
> made every thread queue on shared counters; the ratios here are not the
> engine's. See [The measuring mistake](#the-measuring-mistake-2026-12-07-88).

The same command on a temporary AWS `c7gd.4xlarge` (16 Graviton vCPUs,
Ubuntu 24.04, ext4), three runs on its local NVMe SSD and three on an
EBS gp3 volume — a durable network disk, what most deployments use. A
sync there is `fdatasync`, which flushes the file, not the drive's whole
cache.

| disk | ack p99 alone | ack p99 beside | × (three runs) | page × | listing × |
|---|---|---|---|---|---|
| local NVMe | 8.5–9.8 ms | 29.2–33.4 ms | 3.4, 3.5, 3.4 | 3.2–3.4 | 3.1–3.8 |
| EBS gp3 | 13.6–14.9 ms | 34.1–37.8 ms | 2.5, 2.5, 2.5 | 2.5–2.6 | 2.5–2.7 |
| *macOS, internal SSD (above)* | *27–37 ms* | *72–126 ms* | *1.9, 3.3, 4.1* | | |

- **The ratio is steady on Linux, and still over 2×**: 3.4 on NVMe, 2.5 on
  EBS. M4's target is not met there either.
- **In absolute terms the small tenants do far better**: their p99
  beside the big tenant is 29–38 ms, against 72–126 ms on the Mac, and
  the runs agree within a few milliseconds. The ratio is higher on NVMe
  because alone is so fast (8.5 ms) — the median moves too, from 4.3 to
  15.9 ms, so it is not a tail of slow syncs but a cost every write
  pays beside the big tenant.
- The big tenant's import ran at 520–690 products/s (240–250 on the Mac).
  Some writes stopped at level 0's limit (1–2 per run), none was refused
  with `Busy`, and no read was stale.

### The big tenant on a storage of its own, 2026-12-07

> **Inflated by the benchmark itself** — measured with an allocator that
> made every thread queue on shared counters; the ratios here are not the
> engine's. See [The measuring mistake](#the-measuring-mistake-2026-12-07-88).

Would cells help ([design](design.md#blast-radius-deferred--with-one-decision-taken-now))?
The same benchmark with the big tenant on a storage of its own — its own
log, memtables and compaction — in the same process, on the same
machine and disk. Three runs on the Mac.

```sh
cargo run --release -p probe -- neighbours --split
```

| run | ack p99 alone | ack p99 beside | × | page × | listing × |
|---|---|---|---|---|---|
| 1 | 29.8 ms | 71.8 ms | 2.4 | 2.5 | 3.3 |
| 2 | 23.9 ms | 71.3 ms | 3.0 | 3.0 | 3.7 |
| 3 | 28.3 ms | 70.8 ms | 2.5 | 2.6 | 3.2 |

- **A median of 2.5, against 3.3 sharing one storage**, and steadier: the
  p99 beside stayed at 71–72 ms in every run, where shared it ranged
  from 72 to 126.
- **Not 1.** The small tenants' own log took 0.5 MiB, as alone; what they
  still share with the big tenant is the drive, whose cache every macOS
  sync empties, and the cores. Separate storages in one process are not
  cells; how much of the rest a separate disk or machine removes was
  measured next, on Linux.

On the same temporary AWS `c7gd.4xlarge` as above, three runs of each,
with the shared runs from *Neighbours on Linux* for comparison. In the
last arrangement the two storages are on different disks: the small
tenants' on EBS, the big tenant's on the local NVMe SSD, so they share
only the process and its cores.

| small tenants' storage | big tenant's storage | write p99 × (three runs) | p50 alone → beside |
|---|---|---|---|
| EBS gp3 | the same | 2.5, 2.5, 2.5 | 9.6 → 20.2 ms |
| EBS gp3 | its own, same disk | 2.3, 2.2, 2.2 | 9.6 → 19.4 ms |
| EBS gp3 | its own, on the NVMe | 2.2, 2.2, 2.2 | 9.6 → 19.0 ms |
| NVMe | the same | 3.4, 3.5, 3.4 | 4.5 → 16.2 ms |
| NVMe | its own, same disk | 3.5, 3.1, 3.2 | 4.5 → 15.1 ms |

- **On Linux, separating storage buys little, and separating disks
  nothing more**: 2.5 → 2.2 on EBS, 3.4 → 3.2 on NVMe, and the same 2.2
  with the big tenant on another disk.
- **What is left is the process and its cores.** With nothing in common
  but them, the small tenants' median write still doubles beside the big
  tenant, whose four readers, import and compaction keep the cores busy.
- So isolating a big tenant's performance takes **cells on separate
  machines** — or, inside a node, a limit on the CPU a tenant's reads may
  take, which nothing bounds today. Separate storages in one process are
  not enough.

### The measuring mistake, 2026-12-07 (#88)

Every neighbours number above was measured with `stats_alloc` as the
probe's global allocator, installed by #81 to report the heap per
tenant. It adds to the same few atomic counters on every allocation and
every free, from every thread, so under many busy threads the counters'
cache line moves between cores on each one and the threads queue for it.
The big tenant's import and readers allocate a lot; every small tenant's
write waited in that queue too. Since #88 the probe and the storage
benchmark count the heap only while loading, when nothing else runs
(`measure::heap`), and never while anything is timed.

How it was found: before building a limit on a tenant's reads, the
benchmark was run with the big tenant's readers at 4, 2, 1 and 0 — a
limit can do no better than no reads. Three runs each, old allocator:

| big tenant's readers | write p99 × (three runs) | median |
|---|---|---|
| 4 | 2.4, 2.9, 2.9 | 2.9 |
| 2 | 2.5, 2.6, 2.4 | 2.5 |
| 1 | 2.4, 2.3, 2.5 | 2.4 |
| 0 | 2.3, 2.3, 2.0 | 2.3 |

Still over 2× with no readers at all. With the system allocator and the
same command, the ratio was 0.9, 0.9 and 1.0, the big tenant's import
ran at 5,300–5,800 products/s instead of about 250, and its own
acknowledgement p99 fell from about a minute to 18–20 ms. At that speed
the import of 20,000 products ended 4 s into a 30 s run, so the
benchmark now imports 200,000 by default, which lasts the whole run.

The default benchmark after the fix, three runs. Same machine (Apple M3
Pro, 36 GB, internal SSD, macOS 26.7.3).

```sh
cargo run --release -p probe -- neighbours
```

| run | ack p99 alone | ack p99 beside | × | read × | page × | listing × | search × |
|---|---|---|---|---|---|---|---|
| 1 | 25.2 ms | 69.2 ms | 2.8 | 1.8 | 2.7 | 2.5 | 2.6 |
| 2 | 25.2 ms | 41.7 ms | 1.7 | 1.8 | 1.6 | 1.6 | 1.6 |
| 3 | 25.0 ms | 31.9 ms | 1.3 | 2.0 | 1.3 | 1.2 | 1.2 |

- **The median write ratio is 1.7: M4's target of 2× is met**, beside
  an import of 200,000 products (5,250–5,340 products/s, 200 MiB
  logged in 38 s) and four readers. Reads stay within it (1.8; their
  p99 goes from about 28 to 52 µs). No write was refused with `Busy`.
- **What is left is level 0.** In every run about 28 writes waited at
  level 0's stop threshold while the import filled it; that is the tail
  of run 1. With the big tenant on a storage of its own, no write
  stopped:

```sh
cargo run --release -p probe -- neighbours --split
```

| run | ack p99 alone | ack p99 beside | × | page × | listing × |
|---|---|---|---|---|---|
| 1 | 24.5 ms | 27.9 ms | 1.1 | 1.1 | 1.1 |
| 2 | 25.0 ms | 27.4 ms | 1.1 | 1.1 | 1.0 |
| 3 | 24.1 ms | 26.7 ms | 1.1 | 1.1 | 1.1 |

- **A storage of its own isolates the big tenant almost fully** in one
  process: 1.1 in every run. The conclusion drawn above — that only
  separate machines would — came from the inflated numbers.
- **A small tenant still costs 20 KiB of heap.** The heap is counted the
  same way, only no longer during the timed run.
- The storage benchmark's numbers (M3) do not move: it times one thread
  at a time, so there was no queue. Re-run with the fix: heap held
  1.4 MiB (LSM) and 61.2 MiB (log), point reads 1.2 µs, writes 2.9 ms at
  the median, the import 1,890 products/s.
- The Linux numbers above were not re-measured.

### One tenant's write ceiling, 2026-12-10 (#136)

The comparison found one tenant stuck at about 350 writes a second
(#121, #123, #126). A timer around each part of a write (not
committed) showed why: 0.2–0.5 ms of work under the tenant's lock, and
1.6–3.1 ms of sync, also under it. #136 releases the lock once the
batch is in line for the log, so a tenant's writes that follow each
other share a sync ([design §14](design.md#the-tenants-lock-is-released-before-the-sync-136)).

MacBook Pro (M3 Pro, macOS, internal SSD), the engine run natively,
the probe's catalog, price changes on one tenant through gRPC. Before is
`main` at `29f6a01`, after is the #136 branch, with the same commands
(`docs/results/136/ceiling.sh`), three runs each, min–max:

| clients | before, writes/s | before p50 / p99 | after, writes/s | after p50 / p99 |
|---|---|---|---|---|
| 1 | 229–266 | 3.8–4.2 / 6.3–8.7 ms | 249–252 | 3.9–4.0 / 6.2–8.7 ms |
| 4 | 370–379 | 10–11 / 16–18 ms | 717–804 | 4.9–5.2 / 8.7–12.8 ms |
| 16 | 372–385 | 42–43 / 58–68 ms | 2,672–2,758 | 5.9–6.0 / 10.9–11.1 ms |
| 64 | 336–363 | 179–198 / 218–231 ms | **7,040–7,285** | 8.3–8.7 / 19.0–19.7 ms |
| 256 | 308–346 | 713–810 / 851–1,158 ms | 6,314–6,453 | 39–40 / 77–78 ms |

The #121 peak, 500 price changes a second for a minute, 8 writers,
counted from when each write was due:

| | acknowledgement p50 | p99 | max |
|---|---|---|---|
| before | 10–44 ms | 2.0–12.4 s | 2.3–13.2 s |
| after | 3.7–4.5 ms | 9.9–13.0 ms | 22–86 ms |

- **Every run shows every write on every surface at its
  acknowledgement**, before and after: no stale read, no write unseen.
  The sanity number did not move; only the waiting did.
- **One client gains nothing**, as expected: a lone write still pays
  its own sync. The gain is in writes that overlap.
- **The ceiling is now the work, and 64 clients find it.** At 256 the
  rate drops a little and the latency grows with the queue.

**On Linux**, the engine's units of the comparison were rerun after
#136 on the same kind of machine ([the Linux
machine](#the-machine-2026-12-10-126): a `c7g.4xlarge`, same kernel,
another instance), at commit `090605b`. The stack was not rerun. Raw
reports in [`results/136/linux/`](results/136/linux/); before is
v0.6.0's, in [`results/m6/linux/`](results/m6/linux/). Three runs each,
min–max.

Price changes on one tenant, a second (p50 / p99):

| clients | v0.6.0 | after #136 | stack, tuned (v0.6.0) |
|---|---|---|---|
| 1 | 289–291 (3.4–3.5 / 3.7 ms) | 302–321 (3.3–3.4 / 3.7–3.8 ms) | 435–440 (2.2 ms) |
| 4 | 328–329 (12 / 15 ms) | 673–678 (6.0–6.1 / 6.8–7.2 ms) | |
| 16 | 348–351 (46 / 51 ms) | 2,190–2,202 (7.7 / 10.0–10.5 ms) | 3.2k (4.8 ms) |
| 64 | 349–352 (183 / 190–193 ms) | **3,746–3,910** (15.4–15.7 / 29–30 ms) | |
| 256 | 348–350 (730–734 / 772–784 ms) | 3,443–3,487 (72–74 / 140–149 ms) | 3.9k (60–68 ms) |

The sale-like peak (500 a second for a minute, 8 writers), counted
from when each write was due:

| | | v0.6.0 | after #136 | stack, tuned (v0.6.0) |
|---|---|---|---|---|
| acknowledgement | p50 | 14 s | **6.0 ms** | 6.0–6.1 ms |
| | p90 | 40–41 s | 11.3–11.4 ms | 11–12 ms |
| | p99 | 46 s | 21.8–22.5 ms | 21–25 ms |
| page, listing, related | p50 | 14 s | 6.9–8.1 ms | 7.8–9.2 ms |
| | p99 | 46 s | 22.9–24.9 ms | 24–29 ms |
| search, facets | p50 | 14 s | 7.1–9.0 ms | 1.08–1.18 s |
| | p99 | 46 s | 23.1–26.7 ms | 2.14–2.75 s |
| stale reads after an ack | | 0 | 0 | 32 % of reads |

- **One tenant now takes about 3,800 writes a second on Linux**, 11
  times v0.6.0, and in reach of the tuned stack's 3,900. The Mac's
  7,000 does not carry over: a Graviton3 core does the work under the
  lock more slowly, as it does a search.
- **The engine keeps up with the peak**, as the stack does, and shows
  each write everywhere at its acknowledgement: no stale read in about
  0.8 million reads a run.
- **Nothing else moved.** Write-to-visible at 50 a second, read speed
  warm and cold, memory, CPU and disk are within a few percent of
  v0.6.0, reads slightly faster on this instance.
- **The restart**: the container was back in 261–275 ms and no read
  was stale, as before. In one run of three, the client's last failed
  call came 1.23 s after the kill, not 0.27 s, so the window's writes
  showed after 1.5 s. The calls failed at the kill and again about 1.2
  s later, with none between, while the engine was already serving. That
  points at the client's reconnection, not the engine's recovery: a
  connection attempt lost while the container was down is retried by
  TCP after 1 s. It was not traced further.
- [The comparison](comparison.md) shows v0.7.0's numbers, from the
  #139 run below, which includes this change.

### Search and facet counts, 2026-12-10 (#139)

The comparison left the engine at 1,400 facet counts and 1,600 searches
a second on Linux (#123). #139 was opened for the block cache's locks,
which a profile showed most threads waiting on. Measured first, on the
laptop with the engine alone, the locks were not the limit:

| | facets, 1 client | facets, most | search, 1 client | search, most |
|---|---|---|---|---|
| `main` | 2.61 ms | 2,668/s | 2.41 ms | 2,094/s |
| 256 shards instead of 16 | 2.62 ms | 2,651/s | 2.51 ms | 2,043/s |
| hits under a read lock, no LRU update | 2.65 ms | 2,696/s | 2.39 ms | 2,225/s |

The last row is the best any cache fix could do, and it gains 0–6 %.
The server used 11 of the 12 cores: the threads queued at the cache
because that is where they queue, and would have queued for a core
without it. On Linux, 8 cores ÷ 5.7 ms of CPU per facet count is 1,400
a second, the measured ceiling. So #139 cut the CPU per request
([design §14](design.md#where-search-and-facet-counts-spend-their-time-139)):

- **Price bands at two significant digits.** 85 % of a facet count was
  scanning the price keys of the whole shop at the benchmark's band
  edges (R$ 200 and R$ 400 fell inside one band of the 1-2-5 series):
  12,853 keys to count one category's 84 variants. Now every round
  price is an edge of the index's bands.
- **Cards from a summary.** A search, listing or related card read the
  whole product (names of every attribute value, every category, the
  related products' headers) to show a title, a price and whether it
  can be bought.
- **Wide bands beside the fine ones.** A range over many prices reads
  the bands of the 1-2-5 series that fit wholly inside it, and the fine
  bands only at its ends. Without them, a first rerun on Linux showed
  the freshness probe's reads costing a third more CPU: its catalog's
  facet bands span four decades, about 280 fine band lists each
  (`results/139/linux-7b9da71/`).

MacBook Pro (M3 Pro, macOS, internal SSD), the engine run natively and
alone, the benchmark catalog. Before is `main` at `893e162`, after is
the #139 branch at `158edd5`, alternating, three runs each, min–max
(`docs/results/139/speed.sh`):

| warm | before, a second | before p99 | after, a second | after p99 |
|---|---|---|---|---|
| facets, 1 client | 377–380 | 2.9 ms | **1,195–1,293** | 0.9 ms |
| facets, 64 clients | 2,607–2,676 | 126–140 ms | **11,077–11,262** | 11 ms |
| facets, most (256) | 2,674–2,707 | 237–246 ms | **11,489–11,596** | 39–40 ms |
| search, 1 client | 418–425 | 2.7–2.8 ms | 466–468 | 2.5 ms |
| search, most | 1,999–2,069 (64) | 122–131 ms | 2,051–2,094 (64) | 149–155 ms |

| cold | before, a second | after, a second |
|---|---|---|
| listing, 1 client (p50) | 689–713 (1.45 ms) | 813–880 (1.17–1.19 ms) |
| listing, most | 2,494–3,106 (64) | 3,132–4,227 (64) |
| related, most | 20,180–20,740 (64) | 24,675–27,685 (64) |

| price changes | before, a second | after, a second |
|---|---|---|
| 1 client | 229–237 | 227–236 |
| 64 clients | 6,367–6,984 | 6,237–6,514 |
| 256 clients | 6,283–6,495 | 5,985–6,123 |

- **Facet counts are 3.2–4.2 times faster**, alone and under load, and
  their p99 at 64 clients fell from over 120 ms to 11 ms.
- **Search gained about 10 % alone, and little under load.** Free cards
  would have made it 3 times faster (measured with cards left empty);
  the summary removed the names and the extra records, but each card
  still costs a scan, and each scan positions a cursor in every table,
  which decodes a whole block to read one key. That decode is the next
  cost, for search and for cold reads alike (#148).
- **Cold listings and related blocks gained 20–35 %**, from the summary.
- **Warm pages, listings and related blocks did not move** (kept
  answers read no products).
- **Price changes are 3–7 % slower under load:** a price now crosses a
  band edge more often, and a crossing of a 1-2-5 edge also moves the
  wide list. (An earlier pair of runs, before the wide bands, had after
  faster than before; the spread between runs is of the same size.)
- **A data directory written before #139 is refused**: the band lists
  changed, so load the data again.

**On Linux**, the engine's units of the comparison were rerun on the
same kind of machine ([the Linux machine](#the-machine-2026-12-10-126):
a `c7g.4xlarge`, another instance), twice. The stack was not rerun.

- At `7b9da71`, the fine bands alone (raw reports in
  [`results/139/linux-7b9da71/`](results/139/linux-7b9da71/)): facet
  counts and search were faster, but the freshness probe's reads cost a
  third more CPU, 519–528 ms per 1,000 reads against 381–398, and it
  made a fifth fewer reads. Its catalog's prices span four decades, so
  a facet band over the whole shop united about 280 fine band lists.
  This is why the wide bands exist.
- At `b9b6615`, with the wide bands (raw reports in
  [`results/139/linux/`](results/139/linux/)). Before is v0.6.0's, in
  [`results/m6/linux/`](results/m6/linux/), and #136's, in
  [`results/136/linux/`](results/136/linux/). Three runs each, min–max:

| | v0.6.0 | after #136 | after #139 | stack, tuned (v0.6.0) |
|---|---|---|---|---|
| facets, 1 client (p50) | 176–177 (5.67 ms) | 181 (5.51–5.54 ms) | **1,011–1,031** (0.95–0.97 ms) | |
| facets, most | 1,393–1,394 | 1,421–1,426 | **8,660–8,764** | 8.8k–9.0k |
| facets p99, 64 clients | 178–198 ms | 184–196 ms | **23–25 ms** | |
| search, 1 client (p50) | 225–227 (4.46–4.49 ms) | 235 (4.29 ms) | 270–272 (3.72–3.74 ms) | |
| search, most | 1,568–1,572 | 1,614–1,633 | 1,791–1,799 | 3.4k–3.5k |
| cold listing, most | 3,000–3,139 | 3,075–3,141 | 4,043–4,292 | |
| cold related, most | 20,856–21,182 | 21,567–21,705 | 25,965–26,269 | |
| price changes, most | 349–352 | 3,746–3,910 | 3,337–3,566 | 3.9k |
| peak, acknowledgement p50 / p99 | 14 s / 46 s | 6.0 / 22–23 ms | 6.2–6.3 / 26–28 ms | 6.0–6.1 / 21–25 ms |
| probe CPU per 1,000 reads | 395–398 ms | 381–383 ms | 395–398 ms | 619–628 ms |
| stale reads after an ack | 0 | 0 | 0 | 35 % |

- **Facet counts are 6.2 times v0.6.0's on Linux**, and reach the
  tuned stack's Elasticsearch (8.8k–9.0k). Their p99 at 64 clients fell
  from about 190 ms to 24 ms. The gain is larger than on the Mac's
  3.2–4.2 times: a Graviton3 core pays more for the scans that are gone.
- **Search is 14 % faster**, half of Elasticsearch's rate still; its
  cost is in positioning cursors (#148).
- **The freshness probe's CPU per 1,000 reads is back at v0.6.0's**,
  and write-to-visible, the restart and memory did not move.
- **Price changes lost 5–11 % against #136**, and the peak's p99
  acknowledgement grew from 22 to 26–28 ms. The peak's grew already in
  the `7b9da71` run, from the fine bands (a price crosses a band edge
  more often, and each crossing rewrites band blocks); the rate under
  load did not (3,594–3,902 there), so its loss is the wide lists'
  writes, as on the Mac (3–7 %). The engine still keeps up with the
  peak.
- [The comparison](comparison.md) shows the engine's numbers from this
  run since v0.7.0.

## Registered shapes

### Cost, estimated and measured, 2026-12-07 (#106)

What validating a shape estimates, against what keeping every answer it
can have measures, on the benchmark catalog (10,000 products, 300
categories). For each shape: every answer is computed and kept, and the
largest weighed; then the price of 300 products is changed one at a
time, counting the kept answers each change drops. Same machine as above.

```sh
cargo run --release -p bench --example shape_cost
```

| shape | answers, estimated | kept | bytes, estimated | largest | fan-out, estimated | most dropped |
|---|---|---|---|---|---|---|
| listing: a category, a page of 24 | 600 | 600 | 3,824 | 3,924 | 2 | 2 |
| related: a block of 4 | 10,000 | 10,000 | 792 | 500 | 10 | 8 |
| page: one product, with its description | 10,000 | 10,000 | 383 | 495 | 1 | 1 |

- **The bounds held, and were reached or nearly**: every answer the
  estimate counted could be kept, and one price change dropped up to the
  fan-out estimated, never more.
- **Bytes are an estimate**: the sample's average row against the
  largest answer, within 25% either way.
- The first run measured a fan-out of 0 for the second and third shapes:
  the example set the same prices in every round, so from the second on
  a "change" changed nothing and dropped nothing — correctly.

### Kept reads, built-in and registered, 2026-12-07 (#108)

`list_category_page` and `related_block` against the same shapes written
in the shape language (`listing`, `related`), on the benchmark catalog
(10,000 products, 300 categories). Every answer of both is first
compared: 900 listing pages and 10,000 related blocks answer the same
cards, with the same tags but the breadcrumb's and the shape's own. Then
kept reads are timed in alternating rounds, every answer warm (no read
missed). Same machine.

```sh
cargo run --release -p bench --example registered
cargo run --release -p server --example call_latency
```

In the engine — the built-in through `Engine::answer`; the registered
shape as the server calls it, looked up by name, its values bound, then
`Engine::call`:

| | p50 | p90 | p99 |
|---|---|---|---|
| `list_category_page` | 208 ns | 250 ns | 417 ns |
| `listing`, registered | 333 ns | 375 ns | 543 ns |
| `related_block` | 167 ns | 250 ns | 375 ns |
| `related`, registered | 293 ns | 335 ns | 501 ns |

Through the server, as a client reads them — a page of 24 cards, kept,
over gRPC on loopback, 20,000 alternating calls, three runs:

| | p50 | p90 | p99 |
|---|---|---|---|
| `ListCategoryPage` | 160.8 µs | 167.9–169.0 µs | 183.3–192.5 µs |
| `Call(listing)` | 164.9–165.9 µs | 172.0–173.1 µs | 188.4–198.7 µs |

- **Through the server, a registered shape's kept read is within 3% at
  the median and 4% at the p99** of the built-in it copies: M5's target
  of 10% is met where a client sees it.
- **In the engine it costs about 125 ns more (1.6×)**: finding the shape
  by name (about 40 ns) and binding its values (about 80 ns), which a
  typed method doesn't do. Sharing the values with the engine's key, so
  that keeping an answer copies a pointer rather than the values, did
  not change it. Against a call of 160 µs, it is noise.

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


## Against the typical stack

### The machine, 2026-12-10 (#126)

Every table in this part, except search quality, was measured on one
Linux machine, with both systems in containers, by one script. These
tables were first published from a MacBook with Docker Desktop. Those
raw reports stay in [`results/m6/`](results/m6/), beside the Linux ones
in [`results/m6/linux/`](results/m6/linux/), and what moved is listed
below.

**Machine.**

- An AWS `c7g.4xlarge` in `us-east-1`: 16 Graviton3 cores
  (Neoverse-V1), 32 GB, one thread per core.
- Ubuntu 24.04 (arm64, kernel 7.0) and Docker 29.1.
- One 100 GB EBS gp3 disk with ext4, at gp3's defaults (3,000 IOPS,
  125 MB/s). It is the kind of network disk a production database runs
  on, shared by both systems.
- Every container of the system being measured runs on cores 0–7
  (`docker update --cpuset-cpus`). The benchmark's clients, with the
  stack's backend inside them, run on cores 8–15 (`taskset`).
- The engine runs in its own container (`compose.yaml` at the root), as
  in #125, so both systems pay the same Docker networking.

**Commits.** The stack's runs are at `d1f78a7`. They also include the
loading fix that is now `278e872`: before it, `stack/run.sh` stopped when
the connector's first status came back as a 404, and about one load in
five failed. The engine's runs are at `93f5824`.

The engine's first runs, made beside the stack's, are not published.
The server had left Nagle's algorithm on, and Linux delays a TCP
acknowledgement by up to 40 ms. So each answer, written in two pieces,
waited 40 ms for the second piece to leave. A price change took about
a minute to acknowledge in the #121 load, and one client read 24 pages
a second. macOS's loopback hides this. The server now sets `TCP_NODELAY`
on every connection, and the engine's units were run again on a second
instance of the same type. Each half's `machine.txt` names its instance.

**To repeat it**, from a clean checkout of one of those commits, with
the AWS CLI logged in:

```sh
crates/compare/linux/aws.sh                  # everything, three runs each
UNITS="visible/engine-1 speed/tuned-2" crates/compare/linux/aws.sh   # only some
```

The script does this:

- It creates the instance, with a key pair and a security group open
  only to the caller's IP on port 22.
- It copies `git archive HEAD` across, installs everything
  (`setup.sh`), runs every unit (`runs.sh`) and copies the results into
  `docs/results/m6/linux/`.
- It deletes what it created when it ends, also on a failure or Ctrl-C.
  The instance also switches itself off after 12 hours.

Any Linux machine with 16 cores can run `setup.sh` and then `runs.sh`
directly. Each run starts on a freshly started, freshly loaded system,
and a run that fails can be run again on its own (`runs.sh
visible/tuned-2`). The full set takes about four and a half hours, and the
instance costs US$0.58 an hour on demand.

**What moved from the Mac:**

- **The stack got faster.** On the Mac, every call from the stack's
  backend to Redis and Postgres crossed Docker Desktop's VM. On Linux:
  - its acknowledgement went from 7 ms to 3.3 ms (tuned policy);
  - its pages, listings and related blocks are now about as fresh as
    the engine's;
  - one warm read takes 0.06 ms instead of 0.26–0.32 ms;
  - it keeps up with the sale-like peak.

  On the Mac, its tables lost ground that was the VM's, not the
  stack's.
- **The engine got slower on one core.** A Graviton3 core is slower
  than an M3 Pro's: one search takes 4.5 ms against 2.6 ms.
- **The engine falls behind at the peak in every run.** On the Mac, its
  runs disagreed. On Linux it acknowledges about 350 writes a second on
  one tenant (#136), and the peak sends 500.
- **What did not move** is what the design is about. The engine shows
  every write on every surface at its acknowledgement, with no stale
  read. The stack's search and facets stay about 1 s behind its
  acknowledgement, and the median policy's listings stay behind for
  the TTL.

### Write-to-visible, 2026-12-08 (#121)

How long a price change takes to show on each surface, for this engine
and for the typical stack (`stack/`: Postgres, Debezium and Kafka, a sync
worker, Elasticsearch, Redis) under its two write policies
([design §17](design.md#the-stack-as-a-target)). The raw reports are in
[`results/m6/linux/visible/`](results/m6/linux/visible/), one JSON per
run, with the sync worker's lag log beside each stack run.

It ran on [the Linux machine](#the-machine-2026-12-10-126).

**Workload.**

- 10,000 products, 24 per category, every product in one related block.
- 15,000 price changes at 50 a second, so the writes span one TTL
  (300 s), with Zipf skew 1.
- 4 readers keep caches warm, starting 30 s before the first write.
- 4 lookers per surface check each write on the schedule of
  [design §17](design.md#probing-over-the-network): every 5 ms, or
  every tenth of the write's age, for at most 360 s.
- Each run starts on a freshly loaded system.

`runs.sh` runs these commands, with the cores pinned:

```sh
cargo build --release -p compare
./target/release/compare export > probe.jsonl
# the engine, in its container
docker compose up -d
./target/release/compare load-engine --tenant t probe.jsonl
./target/release/compare probe --target engine --tenant t --json
# the stack, freshly loaded for each run
(cd stack && ./run.sh down; ./run.sh up && ./run.sh load ../probe.jsonl)
./target/release/compare probe --target stack --policy tuned --json   # or median, --ttl 60
```

**Write to visible**, three runs each, min–max across the runs:

| | | engine (gRPC) | stack, tuned | stack, median |
|---|---|---|---|---|
| acknowledgement | p50 | 3.5 ms | 3.3–3.4 ms | 2.5–2.6 ms |
| | p99 | 3.9–4.0 ms | 5.4–5.6 ms | 4.5–5.1 ms |
| product page | p50 | 4.1 ms | 4.6–4.7 ms | 4.1–4.4 ms |
| | p99 | 5.7–5.8 ms | 7.1–7.2 ms | 7.1–8.2 ms |
| | max | 7.0–18 ms | 13–19 ms | 11–16 ms |
| category listing | p50 | 5.6 ms | 5.5 ms | **156 s** |
| | p99 | 6.8–6.9 ms | 8.3–8.4 ms | **316–318 s** |
| | max | 9.1–20 ms | 13–19 ms | 328–330 s |
| related block | p50 | 4.1–4.2 ms | 5.3 ms | **154 s** |
| | p99 | 5.8–5.9 ms | 8.0–8.2 ms | **318 s** |
| | max | 8.0–18 ms | 14–19 ms | 329 s |
| facet counts | p50 | 5.6 ms | **1.04–1.05 s** | **1.04–1.05 s** |
| | p99 | 6.7–6.9 ms | 1.88–1.90 s | 1.86–1.91 s |
| | max | 9.7–20 ms | 2.16–2.28 s | 2.18–2.21 s |
| search | p50 | 4.3 ms | **1.04–1.06 s** | **1.05–1.06 s** |
| | p99 | 6.0 ms | 1.89–1.90 s | 1.87–1.90 s |
| | max | 7.5–20 ms | 2.16–2.31 s | 2.23–2.28 s |
| stale reads after an ack | | 0 | 1.02 million | 2.73–2.74 million |
| of all reads | | 0 % | 35 % | 46 % |
| writes never seen | | 0 | 0 | 0 |

- **The engine shows every write on every surface at its
  acknowledgement.** Write-to-visible is the acknowledgement plus one
  look, about 1–2 ms after it. In about 2.5 million reads a run, no
  read after an acknowledgement was stale.
- **The tuned stack is as fresh where it deletes.** Its pages, listings
  and related blocks show a change within a millisecond or two of the
  engine. Its acknowledgement (3.3 ms) is as fast as the engine's
  (3.5 ms), even with the reverse lookups and the deletes. On the Mac,
  it was about 6 ms behind on these surfaces, and that gap was Docker
  Desktop's VM.
- **Search and facets are about 1 s behind in both policies, on every
  write.** This is not a tail: the median is 1 s and the maximum
  2.3 s. The pipeline log below says where the time goes.
- **The median stack serves listings and related blocks for the TTL.**
  A change shows when the cached answer expires, at a uniform age
  between 0 and 300 s. So the median is about 150 s and the p99 about
  the TTL. The page is fresh, because the write deletes it.
- Stale reads count reads that began after an acknowledgement and
  showed an older price, on any surface. The probe reads hot products
  often, so the share is high. It measures exposure, not how many
  shoppers would see a wrong price.

**Shorter TTLs** (median policy, one run each):

| TTL | listing p50 / p99 / max | related p50 / p99 / max | stale reads |
|---|---|---|---|
| 300 s | 156 / 316–318 / 328–330 s | 154 / 318 / 329 s | 2.7 million (46 %) |
| 60 s | 32 / 63 / 66 s | 28 / 63 / 66 s | 2.3 million (57 %) |
| 30 s | 16 / 32 / 33 s | 14 / 32 / 33 s | 2.2 million (59 %) |

Staleness follows the TTL: half of it at the median, all of it at the
p99. A shorter TTL also makes the pipeline's 1 s a larger share of the
stale reads. So their share goes up, while each one lasts less. (The
writes still span 300 s, so with a 30 s TTL every cached answer is
filled again about ten times during the run.)

**The pipeline, step by step.** These are from the sync worker's log,
one line every 10 s, over the six main stack runs (174 windows). The
first line of each run, the catalog's initial snapshot, is left out.

| behind the Postgres commit | typical (median of p50s) | worst p99 in any window |
|---|---|---|
| in Kafka | 0.50 s | 1.00 s |
| at the worker | 0.51 s | 1.00 s |
| accepted by Elasticsearch | 0.51 s | 1.02 s |
| the worker's own work per batch | 8 ms | 45 ms |

The pipeline never fell behind. Almost all of its time is spent before
the change reaches Kafka, in Debezium; the worker adds milliseconds.
Once Elasticsearch accepts a document, it is searchable at the next
refresh (1 s). Search shows the pipeline plus the refresh: about 1 s,
and 2 s at worst. These are the Mac's numbers too (0.55 s and 1.0 s):
the pipeline's time is its configuration, not the machine.

**A sale-like peak**: 30,000 price changes at 500 a second (60 s), from
8 writers, each product always through the same writer. The rest is as
above. Three runs each:

```sh
./target/release/compare probe --target engine --tenant t --rate 500 --writes 30000 --writers 8 --json
./target/release/compare probe --target stack --policy tuned --rate 500 --writes 30000 --writers 8 --json
```

| | | engine (gRPC) | stack, tuned |
|---|---|---|---|
| acknowledgement | p50 | 14 s | 6.0–6.1 ms |
| | p90 | 40–41 s | 11–12 ms |
| | p99 | 46 s | 21–25 ms |
| page, listing, related | p50 | 14 s | 7.8–9.2 ms |
| | p99 | 46 s | 24–29 ms |
| search, facets | p50 | 14 s | 1.08–1.18 s |
| | p99 | 46 s | 2.14–2.75 s |
| stale reads after an ack | | 0 | 32 % of reads |

- **The engine falls behind and the stack does not.** Latencies run
  from when each write was due, so time spent queued before sending
  counts. The tuned stack acknowledges every write in milliseconds,
  because Postgres commits several of them in one flush.
- The engine acknowledges at most about 350 writes a second on one
  tenant (see #123 below), and fewer with readers. The peak sends 500
  a second, so a queue grows for the whole minute, and the last writes
  wait 46 s. All three runs gave the same numbers.
- **Why the engine.** A tenant's writes take its lock one at a time
  ([design §14](design.md#the-catalog-data-model), *one writer per
  tenant*), and they hold it through the disk's sync, so no two writes
  share a sync. §17 already noted that this sustains "a few hundred
  writes a second". #136 is the work to lift it. (It did, after these
  runs: rerun on Linux, the engine keeps up, with an acknowledgement
  p50 of 6.0 ms and p99 of 22 ms; see [One tenant's write ceiling](#one-tenants-write-ceiling-2026-12-10-136).)
- **On the Mac**, both fell behind, and the engine's three runs
  disagreed (p50 12 ms, 55 ms and 2.65 s). The stack's p90 there was
  5.3–5.7 s: Docker Desktop's VM. On Linux the stack keeps up, and the
  engine falls behind by the same amount in every run.
- **The engine still shows each write everywhere at its
  acknowledgement**, with no stale read in about 0.96 million reads a
  run. The stack's search and facets stay about 1 s behind its own
  acknowledgement. Its pipeline kept up: in Kafka 0.51 s typical and
  1.01 s worst p99; accepted by Elasticsearch 0.53 s and 1.04 s.

**On the Mac**, 2026-12-08 at commit `5a5a273`, the raw reports are in
[`results/m6/`](results/m6/). Two runs there were repeated:

- A first batch at commit `2180e10` lost one stack run. Docker paused
  the stack for about 44 s (the worker took 44 s on one batch, against
  10 ms otherwise), and Redis timed out. No run on Linux saw a pause.
- In the same batch, the peak showed a bug in our stack backend, not in
  the stack. A write read a product's set of cached keys, then deleted
  the keys *and the set*. A reader that refilled a key between those
  two steps added it to the set being deleted. That key was then in no
  set, out of reach of later writes, and stale for its whole TTL (page
  p90 294 s at the peak). It was fixed in `5a5a273`, with a test that
  forces the interleaving, and every run was repeated on that commit.

### When things break, 2026-12-09 (#122)

This measures what each system does when a part of it is killed. Does
a shopper meet an error (**down**) or an old price (**stale**)?

- The probe kills the part 30 s after the first write, with `SIGKILL`
  (`docker kill`), and starts it again. A restarted part starts at
  once; the sync worker starts after 30 s.
- A call with no answer within 1 s counts as failed. A failed write is
  sent again until it is acknowledged
  ([design §17](design.md#when-things-break)).
- The raw reports are in
  [`results/m6/linux/failures/`](results/m6/linux/failures/), with a
  second-by-second timeline, the sync worker's log and Kafka Connect's
  restarts.

It ran on [the Linux machine](#the-machine-2026-12-10-126). The
workload is 10,000 products and 6,000 price changes at 50 a second
(120 s) after 30 s of warmup, with skew 1, 4 readers and 4 lookers per
surface. Each run starts on a freshly loaded system.

```sh
# the engine's container, killed and started again
./target/release/compare probe --target engine --tenant t --writes 6000 \
  --kill "docker kill commerce-engine-engine-1" --start "docker start commerce-engine-engine-1"
# the stack: the sync worker for 30 s; or redis, or postgres, restarted
./target/release/compare probe --target stack --policy tuned --writes 6000 --fault-for 30 \
  --kill "docker kill commerce-stack-sync-1" --start "docker start commerce-stack-sync-1"
```

The *failure window* runs from the kill until the part is started
again or the last call fails, whichever is later. Three runs each,
min–max:

| failure | down: failed calls, and for how long | stale: the window's writes on search and facets | pages, listings, related | every write of the window shown | lost writes |
|---|---|---|---|---|---|
| **engine**: container killed, started again | 12 reads and 3 writes, the last 233–234 ms after the kill | none: 0 stale reads | max 315–317 ms | after 372–383 ms | 0 |
| **stack, tuned**: Postgres killed, restarted | 180–195 reads (nearly all facets, which look the category up in Postgres) and 3–5 writes, over 0.48–1.28 s | p50 **14–15 s**, max 15–16 s | max 0.51–1.26 s | after **15–17 s** | 0 |
| **stack, tuned**: Redis killed, restarted | none | p50 1.0–1.9 s, as without a failure | max 0.53 s (writes wait for the reconnection) | after 1.2–2.1 s | 0 |
| **stack, median**: Redis killed, restarted | 9–12 reads, within 30 ms of the kill; no write | p50 0.8–1.0 s | page max 0.53 s; a listing or related block up to the TTL | after **310 s** | 0 |
| **stack, tuned**: sync worker killed for 30 s | **none** | p50 **31–32 s**, max 49–50 s | max 9–18 ms | after **50 s** | 0 |

- **The engine is down, never wrong.** Killed with `SIGKILL`, it was
  back within about 0.3 s. Most of that is Docker starting the
  container: Redis takes as long. The engine's log replays at start,
  and the catalog is small. A handful of calls failed, and no read
  after an acknowledgement showed an older price. Every acknowledged
  write was there after the restart.
- **The stack's system of record restarts as fast, and its search pays
  for it.** Postgres was back in about half a second, but Debezium lost
  its replication connection. It waited its default 10 s before
  restarting the task, so search and facets showed the window's writes
  after 14–17 s. Pages were fine within about a second.
- **Only the stack has the sync worker's failure.** Nothing failed:
  every page answered, fresh. But search and facets went on answering
  with old prices for 50 s, not 30. A killed worker holds its Kafka
  partitions until its session times out (librdkafka's default, 45 s),
  so the new worker read nothing until 45 s after the kill. A clean
  stop would leave the group at once; a crash does not.
- **Redis restarting empties the cache** (no persistence), so it does
  not make anything staler. The tuned backend treats Redis errors as
  misses, like Rails. It only slowed down: writes took about 0.4 s
  while the connection manager reconnected. The median backend fails
  the request, like Django, so a few reads failed just after the kill.
- In every median Redis run, a listing or related block written just
  after Redis came back waited for the whole TTL. Readers had already
  filled it again, and the median policy never deletes a listing. That
  is the median policy (#121), not the failure.
- **No system lost an acknowledged write** in any run. Every write
  showed on every surface within the cap.

**On the Mac** (commit `5dcc588`, raw reports in
[`results/m6/failures/`](results/m6/failures/)), the engine ran as a
process, not a container. It was back within about 60 ms, with 4 reads
and 1 write failed. Every other row told the same story. One median
Redis run there was repeated: in the first try, about 76 s after the
kill, every call to every part timed out for about a second. That
includes search, which never touches Redis. It was the same kind of
Docker Desktop pause that #121 met, and it is kept as
`median-redis-2-stalled.json`.

### Read speed and write cost, 2026-12-09 (#123)

This is the benchmark we expected to lose
([design §5.4](design.md#54-performance-consequence-never-a-promise)):
how fast each system answers, and what a durable write costs.

It is a closed loop. N clients each send a request, wait for its
answer, and send the next one. It runs at 1, 4, 16, 64 and 256
clients, for 10 s each. The questions are the agreement check's, on
the benchmark catalog (10,000 products, 20,884 variants, 300
categories):

- a product page;
- a category's first listing page (24 cards);
- a related block (10 cards);
- a category's facet counts (every enum and bool attribute, and price
  bands);
- a search for a title word or two (the first page of 24);
- a variant's price change.

How it is set up:

- **Warm**: every item is read once first, then items are picked with
  Zipf's law (skew 1). The engine's tenant may keep 100,000 answers
  (512 MiB), as the stack's Redis has 1 GB. Both sides have a cache
  sized for the working set.
- **Cold**: nothing is kept before each level (the engine restarted,
  Redis flushed), then every item is read once.
- **Search and facet counts are never kept on either side.** The
  engine computes them on every request by design
  ([§14](design.md#14-structures-above-the-storage-layer)), and the
  stack's backend asks Elasticsearch every time. For them, warm is
  cold.
- **The stack's backend runs in the clients' process**, so the stack
  never pays the hop from a storefront to its backend, which a shop
  pays. The engine always pays one (gRPC). This favours the stack.

It ran on [the Linux machine](#the-machine-2026-12-10-126). Raw reports
are in [`results/m6/linux/speed/`](results/m6/linux/speed/).

The clients' ceiling, measured against a target that answers at once,
is 0.76 million requests a second with one client and 14.2 million with
256. No run below used more than 5.2 of the clients' 8 cores. Three runs
each, min–max.

```sh
./target/release/compare load-engine --tenant b --max-answers 100000 --max-answer-mib 512 bench.jsonl
./target/release/compare speed --target engine --tenant b --mode warm bench.jsonl
./target/release/compare speed --target engine --tenant b --mode cold --ops page,listing,related \
  --reset "docker kill commerce-engine-engine-1; docker start commerce-engine-engine-1" bench.jsonl
./target/release/compare speed --target stack --policy tuned --mode cold --ops page,listing,related \
  --reset "docker exec commerce-stack-redis-1 redis-cli FLUSHALL" bench.jsonl
./target/release/compare speed --target engine --tenant b --ops write bench.jsonl
```

**One client** (latency p50, nothing else in flight):

| | engine, warm | stack, warm | engine, cold | stack, cold |
|---|---|---|---|---|
| page | 198–203 µs | **59–61 µs** | **289–295 µs** | 473–485 µs |
| listing | 202–204 µs | **69–70 µs** | 2.3–2.4 ms | **1.1 ms** |
| related | 162–166 µs | **58–59 µs** | **399–410 µs** | 893–913 µs |
| facet counts | 5.7 ms | **2.5 ms** | (as warm) | (as warm) |
| search | 4.5 ms | **2.3–2.4 ms** | (as warm) | (as warm) |

**The most each served**, in requests a second, at the best number of
clients:

| | engine, warm | stack, warm | engine, cold | stack, cold |
|---|---|---|---|---|
| page | 39.6k–40.8k (256) | **383k–390k** (256) | 26.7k–26.8k (64) | **37.7k–44.9k** (256) |
| listing | 44.8k–45.4k (256) | **280k–285k** (256) | 3.0k–3.1k (64) | **10.0k–11.6k** (64) |
| related | 47.3k–48.2k (256) | **391k–397k** (256) | **20.9k–21.2k** (256) | 15.1k–16.8k (256) |
| facet counts | 1.4k (16) | **8.8k–9.0k** (256) | | |
| search | 1.6k (16) | **3.4k–3.5k** (64) | | |

(Cold listings are 300 categories a level, so those runs are short.)

**Price changes**, per second (p50 latency):

| clients | engine | stack, tuned | stack, median |
|---|---|---|---|
| 1 | 289–291 (3.4–3.5 ms) | 435–440 (2.2 ms) | **695–718 (1.4 ms)** |
| 16 | 348–351 (46 ms) | 3.2k (4.8 ms) | **4.0k (3.9 ms)** |
| 256 | 348–350 (730–734 ms) | 3.9k (60–68 ms) | **4.3k–4.5k (62–63 ms)** |

Where the engine loses, plainly:

- **Warm reads: the stack wins at every load.** On the Mac, the engine
  answered one kept page faster (0.17 ms against 0.26–0.32 ms). That
  lead was Docker Desktop's VM, sitting between the stack's backend and
  Redis. On Linux, Redis answers the backend's process in 0.06 ms,
  while the engine's answer through gRPC takes 0.20 ms. Under load the
  stack serves 7–9 times more: Redis passes 380,000 a second, and the
  engine stops at 40,000–48,000. Part of that is the hop the stack
  does not pay here.
- **Search and facet counts: about twice as slow alone, and 2–6 times
  fewer under load.** With one client, the engine takes 4.5–5.7 ms
  against Elasticsearch's 2.3–2.5 ms; on the Mac's faster cores the
  engine took 2.6–2.9 ms. From 16 clients on, the engine stops at
  1,400–1,600 a second, while Elasticsearch reaches 3,400–9,000.
  - A profile on the Mac, under 64 clients of facet counts, put most
    of the server's waiting on the storage's block cache, in `get`.
  - The cache has 16 shards, each with its own lock, but every hit
    takes its shard's lock to move the block in the LRU order.
  - The hot blocks (the same postings for many searches) sit on a few
    shards (#139).
  - **#139 measured otherwise.** The engine had been sharing the Mac
    with the stack's Docker VM. Alone, it used 11 of 12 cores, and the
    best a cache fix could do gained 0–6 %. The ceiling is the CPU per
    request: 8 cores ÷ 5.7 ms is the 1,400 a second here. #139 made facet
    counts 3.2–4.2 times cheaper on the Mac; see
    [Search and facet counts](#search-and-facet-counts-2026-12-10-139).
- **Writes: the engine does not get faster with more clients.** It
  stays near 350 a second. With more clients, Postgres commits several
  writes in one flush, and the stack reaches 3,900–4,500 a second. A
  tenant's writes take its lock one at a time and hold it through the
  sync, so no two of them share one (the peak in #121, and #136; since
  fixed: rerun on Linux, 3,700–3,900 a second at 64 clients, see
  [One tenant's write ceiling](#one-tenants-write-ceiling-2026-12-10-136)).
- **One write at a time, the engine is slower too: 3.4 ms against 2.2
  and 1.4 ms.** The disk is the same now. On the Mac, the engine's sync
  was macOS's `F_FULLFSYNC`, which empties the drive's whole cache. So
  on Linux this gap is the engine's own, not the operating system's.
  The median stack, deleting one key, is the fastest of all. It is
  also the policy that leaves listings stale for minutes (#121).

Where it wins: **a page or related block nothing is kept for.** A cold
page takes 0.29 ms against 0.47–0.49 ms, and a cold related block 0.40
ms against 0.89–0.91 ms. Under load, the engine serves more cold
related blocks (21,000 a second against 15,000–17,000). That is what a
shopper meets right after a price change, and in a shop with more
products than its cache. The lead is narrower than on the Mac (a page
0.22 ms against 1.6 ms), where every Postgres query crossed the VM. A
cold listing is now the stack's: 1.1 ms against 2.3 ms, and 10,000 a
second against 3,000.

The Mac's runs (commit `2100497`) are in
[`results/m6/speed/`](results/m6/speed/).

### Search quality, 2026-12-09 (#124)

The second benchmark we expected to lose: not how fast search answers,
but how good its answers are, against a search engine built for it
([design §4](design.md#4-scope-and-non-goals): advanced relevance is out of scope).
"Good" needs people's judgments: the [Shopping Queries Dataset](https://github.com/amazon-science/esci-data)
(ESCI, Amazon, Apache License 2.0) has real amazon.com queries, each with
a few dozen products judged **E**xact, **S**ubstitute, **C**omplement
or **I**rrelevant.

- **The sample**: 2,000 queries of the English (US) test split, drawn
  with a fixed seed (124); the catalog is every product judged for them,
  37,406 products, each with one variant. Title to title; description
  (HTML removed) and bullet points to description; brand and colour to
  text attributes. English only: the engine's analyzer knows Portuguese
  and English plurals, and the dataset's other languages are Spanish
  and Japanese.
- **The scores**: **NDCG@10**, the first ten results with the dataset
  authors' gains (E 1, S 0.1, C 0.01, I 0), against the best order of
  the judged products: ranking. **Recall@100**, the share of a query's
  Exact products in the first hundred: matching. A product nobody judged
  for a query counts as irrelevant, on both systems.
- **Elasticsearch four ways**: asked with every word (`cross_fields`,
  `and`, as the shop's backend asks it and the engine matches) and with
  any word (`multi_match` as it comes, BM25); each with its default
  analyzer (`standard`) and with `english`, which stems "running" to
  "run". Its index is built from the same catalog file
  (`compare quality --load`), not through the pipeline: the question is
  the ranking.
- **The engine as it is**: every word must match, scored by the field it
  matched in (title 4, attributes 2, description 1), plurals stemmed
  ([§14](design.md#search)).

On the MacBook of the first runs (MacBook Pro, M3 Pro), Elasticsearch
9.6 in Docker, commit `2ca9050`. It was not run again on Linux: the
scores do not depend on the machine.
Both systems are deterministic here: a second run gave the same scores
to the last digit, so one run each. Raw reports, the sample's checksums
and the commands in [`results/m6/quality`](results/m6/quality/).

```sh
python3 crates/compare/esci/prepare.py --data DIR --queries 2000 --seed 124 --out SAMPLE
./target/release/compare load-engine --tenant esci SAMPLE/catalog.jsonl
./target/release/compare quality --target engine --tenant esci SAMPLE/judgments.jsonl
./target/release/compare quality --target elasticsearch --index esci-english --analyzer english \
  --load SAMPLE/catalog.jsonl --operator or SAMPLE/judgments.jsonl
```

| | NDCG@10 | recall@100 | found nothing |
|---|---|---|---|
| engine | 0.477 | 0.458 | 382 (19 %) |
| Elasticsearch, every word, `standard` | 0.432 | 0.391 | 491 (25 %) |
| Elasticsearch, every word, `english` | 0.497 | 0.488 | 348 (17 %) |
| Elasticsearch, any word, `standard` | 0.588 | 0.794 | 14 (1 %) |
| Elasticsearch, any word, `english` | **0.620** | **0.835** | 13 (1 %) |

By words in the query (NDCG@10, and the queries that found nothing),
and by the dataset's own "hard" queries (those kept in its reduced
version):

| words | queries | engine | every word, `english` | any word, `english` |
|---|---|---|---|---|
| 1 | 92 | 0.484 (12) | 0.574 (12) | 0.571 (10) |
| 2 | 375 | 0.526 (56) | 0.546 (53) | 0.613 (2) |
| 3 | 571 | 0.512 (91) | 0.531 (85) | 0.633 (1) |
| 4 | 471 | 0.450 (87) | 0.467 (76) | 0.607 (0) |
| 5+ | 491 | 0.424 (136) | 0.436 (122) | 0.630 (0) |
| hard | 834 | 0.314 (220) | 0.330 (204) | 0.464 (6) |
| other | 1166 | 0.593 (162) | 0.618 (144) | 0.731 (7) |

The same 2,000 queries go to every system, so differences are compared
query by query: the standard error of a difference in mean NDCG@10 is
0.004–0.006 here (0.0205 ± 0.0037 between the engine and Elasticsearch
with every word and `english`; 0.143 ± 0.006 against its best).

Where the engine loses, plainly: **0.477 against 0.620**, and it finds
none of a query's Exact products far more often (recall 0.46 against
0.84). The loss has two halves of about the same size:

- **Every word must match** (about 0.077 of the 0.143). One query in
  five finds nothing at all, growing with the query's length: 136 of 491
  of five words or more. A sample of them: "carrhart jackets",
  "tesveratrol 500 mg", "natures way b-comples 100 ct" (typos);
  "twinkle toes skechers size 9", "shower handheld sprayer 6feet" (sizes
  and units written as no product writes them); "tree topper angel with
  moving wings" (a word no product has). Elasticsearch asked the same
  way finds nothing for nearly as many (17–25 %); asked with any word,
  for 1 %.
- **Ranking** (the other 0.066). On the 1,610 queries where both the
  engine and Elasticsearch with every word found something, the engine
  scores 0.591 against 0.608: with the same matching, BM25 and English
  stemming are worth about 0.02. Asked with any word, Elasticsearch
  scores 0.672 on those same queries: it also ranks products missing a
  word, some of them Exact. One-word queries show what a field weight
  leaves out: every product with the word in its title scores the same,
  and the tie goes to the newest, where BM25 prefers a short title that
  repeats it (0.484 against 0.57).

And where the engine does not lose: asked the way the shop asks
(every word), it beats Elasticsearch's default analyzer (0.477 against
0.432; it stems plurals, `standard` stems nothing) and is within 0.02
of the `english` one. The engine compares to a search engine configured
like a shop's filter; it loses to one configured like a search engine.
The largest single lever is matching, not BM25: answering a query that
finds nothing with the products matching most of its words. That
fallback was left out on purpose ([§14](design.md#search), decision 1),
"to be added if a store asks"; this is the measure of what it costs.

### What there is to run, 2026-12-09 (#125)

This puts the operational cost of
[design §5.3](design.md#53-productivity--time-to-a-correct-integration-secondary)
in numbers: the parts each system runs, what they take from the machine
at rest and under load, and the code written to make them agree.

- **Parts.** The stack runs six containers: Postgres, Redis,
  Elasticsearch, Kafka, Kafka Connect with Debezium, and the sync
  worker. Three of them are JVMs. The engine runs one container. Both
  also need the shop's own backend, which is not counted on either
  side.
- **Measured the same way.** The engine runs in a container too
  (`Dockerfile` and `compose.yaml` at the root), so every part is
  measured by the same counters (`compare resources`):
  - memory from `docker stats`, once a second: the container's memory
    less the page cache it could give back (a heap reserved up front
    counts);
  - CPU from each container's `cpu.stat`, before and after;
  - disk with `du` over each part's data directory, at the end.
- **Three moments**, each run on a fresh system:
  - **empty**: started, measured 30 s after;
  - **loaded**: the probe's catalog (10,000 products), measured 30 s
    after the load;
  - **under load**: the #121 write-to-visible run, on the tuned stack:
    50 price changes a second for 5 minutes, with four readers.

It ran on [the Linux machine](#the-machine-2026-12-10-126), with the
systems' containers on 8 cores. Three runs each, min–max. Raw reports
are in [`results/m6/linux/resources/`](results/m6/linux/resources/).

```sh
docker compose up -d                                  # the engine, in a container
./target/release/compare resources --label "engine, under load" \
  --parts commerce-engine-engine-1:/data \
  --run "compare probe --target engine --tenant t"
```

**Memory (MiB), CPU (s) and disk (MiB), per part:**

| part | empty | loaded | under load, mean (peak) | CPU under load | disk, loaded → after |
|---|---|---|---|---|---|
| **engine** | 4 | 31–32 | 85–86 (104–107) | 1,006–1,011 | 9 → 47 |
| postgres | 62 | 93 | 113 (116–117) | 277–278 | 70 → 70 |
| redis | 7–8 | 8 | 14–15 (16–17) | 61–62 | (none kept) |
| elasticsearch | 2,074–2,090 | 2,208–2,234 | 2,361–2,489 (2,388–2,550) | 1,242–1,257 | 17 → 5 |
| kafka | 395–396 | 508–510 | 621–622 (799–806) | 193–194 | 24 → 36 |
| connect (Debezium) | 629–1,116 | 815–1,259 | 955–1,294 (1,047–1,309) | 12 | (in Kafka) |
| sync worker | (starts with the load) | 24 | 23–24 | 2 | — |
| **stack, all parts** | 3.1–3.6 GiB | 3.6–4.0 GiB | 4.0–4.4 GiB (4.3–4.7) | 1,787–1,803 | 111 |

**Under load**, over the 5-minute run:

| | engine | stack |
|---|---|---|
| reads served | 2.54–2.55 million | 2.86–2.89 million |
| CPU of the parts | 1,006–1,011 s (3.0 cores) | 1,787–1,803 s (5.4 cores) |
| CPU per 1,000 reads, the parts | 395–398 ms | 619–628 ms |
| the same, with the client's process (the probe, and the stack's backend) | 547–550 ms | 826–833 ms |
| CPU at rest, loaded | 0 | 0.6–0.7 of a core, nearly all of it Kafka |

The readers send each read when the last one is answered, so each
system served as many as it could. CPU per 1,000 reads is the fair
line. The stack's backend runs in the client's process, so its work is
in the last line only.

**Code written for the shop**, counted by
`crates/compare/glue/count.py`. It counts lines that are not blank and
not only a comment. Tests and the benchmark's own tools (the catalog
loaders, the probe and its two targets) are left out on both sides.

| | stack | engine |
|---|---|---|
| keeping copies in agreement: the sync worker, the search document, the cache's reads and invalidation | 549 | 0 |
| reading and writing: queries, types, connections, errors | 528 | 36 |
| configuration: compose, scripts, image, schema, connector, Redis | 247 | 26 |

What it shows:

- **Memory: about 50 times less.** Under load, the engine takes 85–86
  MiB, against 4.0–4.4 GiB for the stack. Most of the stack's memory is
  three JVMs that reserve their heap at start: Elasticsearch alone holds
  2 GiB empty, and Kafka and Connect about half a gigabyte to a
  gigabyte each. Connect's memory varies the most from run to run.
  Postgres and Redis, the parts that hold the data, take about 130 MiB
  together.
- **CPU: about two thirds as much per read, and nothing at rest.**
  After every write's "ok", the stack does work that #123 did not
  count:
  - Debezium reads Postgres's log;
  - Kafka stores the change;
  - the worker reads the product again;
  - Elasticsearch indexes it.

  Elasticsearch is the largest part of the stack's CPU (it also serves
  the searches and counts). Kafka uses more than half a core even with
  nothing to do. The sync worker itself is cheap: 2 s in 5 minutes.
- **Disk: small on both sides.** The engine's directory grows from 9 to
  47 MiB over 15,000 price changes. The stack's Postgres holds 70 MiB,
  and Kafka keeps every change for its retention (7 days by default):
  24 to 36 MiB here.
- **Code: 549 lines exist only so the copies agree.** That is as many
  as all the reading and writing, and the engine has none: there, the
  shop's code is the client and its credential.
- **Images**: the engine's is 152 MB. The stack's six take about 6 GB:
  Connect 2.4 GB, Elasticsearch 1.7 GB, Kafka and Postgres 0.7 GB each,
  Redis 0.26 GB, and the worker 0.15 GB.

**On the Mac** (engine at commit `096a1ee`, stack at `5b5884c`, raw
reports in [`results/m6/resources/`](results/m6/resources/)), the
memory was the same: 75–78 MiB against 3.9–4.0 GiB. Each system served
fewer reads there (0.8 against 1.0–1.7 million), and per 1,000 reads
the engine's parts used 301–312 ms of CPU, the stack's 665–908 ms.

Found along the way: unless told otherwise, the Kafka image keeps its
log in `/tmp/kraft-combined-logs`. So the volume our compose file
mounted for it held nothing, and the topics were lost whenever the
container was recreated. `KAFKA_LOG_DIRS` now points at the volume
([`stack/SETTINGS.md`](../stack/SETTINGS.md)). The runs of #121–#124
on the Mac had the log in the container's own filesystem, and no
failure they ran touched it.
