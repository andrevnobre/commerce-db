# #123 runs, on the Mac

The first raw reports behind [Read speed and write cost, 2026-12-09](../../../benchmarks.md#read-speed-and-write-cost-2026-12-09-123),
all at the commit in `COMMIT` (`compare speed --json`).

They were made on a MacBook Pro (M3 Pro, macOS, internal SSD), with the
stack in Docker Desktop. The published tables now come from one Linux
machine, and their reports are in [`../linux/speed/`](../linux/speed/) (#126).

- `null.json`: the clients against a target that answers at once.
- `engine-warm-N.json`, `tuned-warm-N.json`: every surface, warm.
- `engine-cold-N.json`, `tuned-cold-N.json`: pages, listings and related
  blocks, cold (the engine restarted, Redis flushed, before each level).
- `engine-write-N.json`, `tuned-write-N.json`, `median-write-N.json`:
  price changes.

Each holds, per operation and number of clients: requests, throughput,
latency percentiles, and the cores the clients' process used.
