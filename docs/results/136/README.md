# #136 runs: one tenant's write ceiling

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

`linux/`: the engine's units of the published comparison, rerun after
#136 on the same kind of machine (an AWS `c7g.4xlarge`, same kernel,
another instance) at commit `090605b`, by `crates/compare/linux/aws.sh`
with `UNITS` set to the engine's runs only: write-to-visible, the peak,
the restart, speed, and resources. `machine.txt` and `runs.log` say
where and when. The stack was not rerun; its numbers stay those of
`../m6/linux/`, which hold the engine's runs before #136.
