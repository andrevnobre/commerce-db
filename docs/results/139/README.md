# #139 runs: where search and facet counts spend their time

The raw reports behind [Search and facet counts, 2026-12-10](../../benchmarks.md#search-and-facet-counts-2026-12-10-139).

They were made on a MacBook Pro (M3 Pro, 12 cores, macOS, internal SSD)
by `speed.sh`, with the engine run natively, alone (no Docker running),
on the benchmark catalog (`stack/run.sh export`: 10,000 products, 20,884
variants), runs of before and after alternating:

- `before/`: commit `893e162` (`main` before #139).
- `after/`: the #139 branch at `158edd5`, with the wide bands.

Each holds, three runs each (`compare speed --json`, 1 to 256 clients,
10 s per level):

- `engine-warm-N.json`: every surface, warm.
- `engine-cold-N.json`: pages, listings and related blocks, cold (the
  engine restarted before each level).
- `engine-write-N.json`: price changes on one tenant.

`speed.sh BEFORE_BIN_DIR AFTER_BIN_DIR OUT_DIR` expects `bench.jsonl`
next to itself.

`linux-7b9da71/` is the engine's units rerun on the Linux machine
(`crates/compare/linux/aws.sh`, as in #136) at `7b9da71`, before the
wide bands. Its facet counts and searches were faster than v0.6.0's,
but the freshness probe's reads cost a third more CPU (519–528 ms per
1,000 reads, against 381–398): the probe's catalog has prices across
four decades, and its facet bands read about 280 fine band lists each.
That run is kept as the evidence for the wide bands
([design §14](../../design.md#where-search-and-facet-counts-spend-their-time-139),
decision 6).

`linux/` is the same rerun at `b9b6615`, with the wide bands: facet
counts 8,660–8,764 a second (v0.6.0: 1,393–1,394), search 1,791–1,799
(1,568–1,572), and the freshness probe's CPU back at 395–398 ms per
1,000 reads.
