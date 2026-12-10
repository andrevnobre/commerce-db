# #139 runs: where search and facet counts spend their time

The raw reports behind [Search and facet counts, 2026-12-10](../../benchmarks.md#search-and-facet-counts-2026-12-10-139).

They were made on a MacBook Pro (M3 Pro, 12 cores, macOS, internal SSD)
by `speed.sh`, with the engine run natively, alone (no Docker running),
on the benchmark catalog (`stack/run.sh export`: 10,000 products, 20,884
variants), runs of before and after alternating:

- `before/`: commit `893e162` (`main` before #139).
- `after/`: the #139 branch.

Each holds, three runs each (`compare speed --json`, 1 to 256 clients,
10 s per level):

- `engine-warm-N.json`: every surface, warm.
- `engine-cold-N.json`: pages, listings and related blocks, cold (the
  engine restarted before each level).
- `engine-write-N.json`: price changes on one tenant.

`speed.sh BEFORE_BIN_DIR AFTER_BIN_DIR OUT_DIR` expects `bench.jsonl`
next to itself.
