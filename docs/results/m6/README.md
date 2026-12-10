# #121 runs, on the Mac

The first raw reports behind [Write-to-visible, 2026-12-08](../../benchmarks.md#write-to-visible-2026-12-08-121),
all at the commit in `COMMIT`.

They were made on a MacBook Pro (M3 Pro, macOS, internal SSD), with the
stack in Docker Desktop. The published tables now come from one Linux
machine, and their reports are in [`linux/`](linux/) (#126).

- `engine-N.json`, `tuned-N.json`, `median-N.json`: the main load, three
  runs each (`compare probe --json`).
- `median-ttl60.json`, `median-ttl30.json`: the median policy with
  shorter TTLs.
- `peak-engine-N.json`, `peak-tuned-N.json`: 500 writes a second, 8
  writers.
- `*.pipeline.txt`: the stack's sync worker log for that run, one line
  per 10 s: how far behind the Postgres commit each step was. The first
  line is the initial snapshot of the catalog.
