# #122 runs, on the Mac

The first raw reports behind [When things break, 2026-12-09](../../../benchmarks.md#when-things-break-2026-12-09-122),
all at the commit in `COMMIT`.

They were made on a MacBook Pro (M3 Pro, macOS, internal SSD), with the
stack in Docker Desktop. The published tables now come from one Linux
machine, and their reports are in [`../linux/failures/`](../linux/failures/) (#126).

- `engine-restart-N.json`: this engine killed with `kill -9` and started
  again; `.server.txt` is its log.
- `tuned-postgres-N.json`, `tuned-redis-N.json`, `median-redis-N.json`:
  that container killed with `docker kill` and started again at once.
- `tuned-worker-N.json`: the sync worker killed for 30 s.
- `.pipeline.txt`: the sync worker's log (lag per step, every 10 s);
  `.connect.txt`: Kafka Connect's lines about restarting the Debezium
  task.
- `median-redis-2-stalled.*`: a run in which every part stopped
  answering for about a second, 76 s after the kill; repeated as
  `median-redis-2`.

Each report's `fault` object holds the failure window, failed calls per
surface, write-to-visible of the writes due in the window, and
`timeline`: one entry per second since the readers started, as
`[reads, failed reads, stale reads, writes acknowledged, failed write
attempts]`.
