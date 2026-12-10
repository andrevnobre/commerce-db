# #126 runs: the comparison on Linux

The raw reports behind the tables of
[Against the typical stack](../../../benchmarks.md#against-the-typical-stack):
write to visible (#121), when things break (#122), read speed and write
cost (#123), and what there is to run (#125). They were made by
`crates/compare/linux/aws.sh` on an AWS `c7g.4xlarge` with a 100 GB EBS
gp3 disk ([the machine](../../../benchmarks.md#the-machine-2026-12-10-126)).
Search quality (#124) does not depend on the machine, and is only in
[`../quality/`](../quality/).

There were two runs, on two instances of the same type:

- **The stack's files**, everything not named `engine-*`, are from the
  first run, at commit `d1f78a7`, 2026-12-09. Its log is `runs.log` and
  its machine is `machine.txt`. Midway through, `stack/run.sh` and
  `stack/compose.yaml` were changed on the instance, and the log's
  `note:` lines say where. Loads that had failed were run again after
  each change.
  - The change that fixed the loads is `278e872`: `run.sh` no longer
    stops when the connector's status is a 404, which it is until Kafka
    Connect has created the connector.
  - A Postgres healthcheck over TCP came in too (also `278e872`).
  - One more change retried registering the connector. It made no
    difference and is not in the repository.

  No change touched what a run measures.
- **The engine's files**, `engine-*` and `peak-engine-*`, are from the
  second run, at commit `93f5824`, 2026-12-09/10. Its log is
  `runs-engine.log` and its machine is `machine-engine.txt`. The first
  run's engine reports were thrown away: the server left Nagle's
  algorithm on, and every answer waited up to 40 ms for Linux's delayed
  acknowledgement. In that run, a price change took 63–66 s to
  acknowledge (p50), and one client read 24 pages a second. `93f5824`
  sets `TCP_NODELAY`.

The layout is as in the Mac's directories:

- `visible/`: `engine-N`, `tuned-N`, `median-N`, `median-ttl60`,
  `median-ttl30`, `peak-engine-N`, `peak-tuned-N`, with the sync
  worker's log beside each stack run (`.pipeline.txt`). See
  [`../README.md`](../README.md).
- `failures/`: `engine-restart-N`, `tuned-postgres-N`, `tuned-redis-N`,
  `median-redis-N`, `tuned-worker-N`, with the engine's log
  (`.server.txt`), the sync worker's log and Kafka Connect's restarts
  (`.connect.txt`). See [`../failures/README.md`](../failures/README.md).
- `speed/`: `null`, `{engine,tuned}-{warm,cold}-N`,
  `{engine,tuned,median}-write-N`. See
  [`../speed/README.md`](../speed/README.md).
- `resources/`: `{engine,stack}-{empty,loaded,load}-N`, the probe's
  report (`.probe.json`) and the client's CPU (`.client.txt`) for each
  run under load, and the images' sizes (`images.txt`). See
  [`../resources/README.md`](../resources/README.md).

To make them again: `crates/compare/linux/aws.sh`, from a clean
checkout. `UNITS="visible/engine-1 …"` runs only those units.
