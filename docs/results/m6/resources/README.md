# #125 runs, on the Mac

The first raw reports behind [What there is to run, 2026-12-09](../../../benchmarks.md#what-there-is-to-run-2026-12-09-125).
The engine's runs at the commit in `COMMIT`, the stack's at the commit
in `COMMIT-stack` (Kafka's log moved into its volume; the stack's
earlier runs had it in the container's filesystem and were run again).

They were made on a MacBook Pro (M3 Pro, macOS, internal SSD), with the
stack in Docker Desktop. The published tables now come from one Linux
machine, and their reports are in [`../linux/resources/`](../linux/resources/) (#126).

Per run N, each on a freshly started system:

- `engine-empty-N.json`, `stack-empty-N.json`: 30 s after starting.
- `engine-loaded-N.json`, `stack-loaded-N.json`: 30 s, 30 s after
  loading the probe's catalog.
- `engine-load-N.json`, `stack-load-N.json`: during the #121
  write-to-visible run (`compare probe`, the stack with the tuned
  policy).
- `engine-load-N.probe.json`, `stack-load-N.probe.json`: that run's
  probe report (reads served, latencies).
- `engine-load-N.client.txt`, `stack-load-N.client.txt`: `/usr/bin/time
  -l` of the probe's process, which holds the stack's backend.

Each `compare resources` report holds, per container: every memory
sample (bytes, once a second), their mean and peak, the CPU seconds
used (`cpu.stat`), and the bytes in its data directory at the end.

`images.txt`: the images' sizes.

The code counts come from `python3 crates/compare/glue/count.py`.
