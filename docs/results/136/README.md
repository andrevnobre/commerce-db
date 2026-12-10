# #136 runs: one tenant's write ceiling, on the Mac

The raw reports behind [One tenant's write ceiling, 2026-12-10](../../benchmarks.md#one-tenants-write-ceiling-2026-12-10-136).

They were made on a MacBook Pro (M3 Pro, macOS, internal SSD) by
`ceiling.sh`, with the engine run natively, not in a container, on the
probe's catalog (`compare export`):

- `before/`: commit `29f6a01` (`main` before #136).
- `after/`: the #136 branch.

Each holds, three runs each:

- `engine-write-N.json`: price changes on one tenant, closed loop, 1 to
  256 clients, 10 s per level (`compare speed --ops write --json`).
- `peak-engine-N.json`: the #121 peak, 500 price changes a second for a
  minute, 8 writers (`compare probe --rate 500 --writes 30000 --writers 8
  --json`).

`ceiling.sh BIN_DIR OUT_DIR` expects `probe.jsonl` (from `compare
export`) next to itself, and uses that directory for the engine's data.

The published Linux tables (`../m6/linux/`) predate #136.
