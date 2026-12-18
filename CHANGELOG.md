# Changelog

Releases mark milestones of the [roadmap](docs/roadmap.md). Until 1.0
every release may change the wire protocol, the storage format and the
SDKs without notice: nothing here is for production yet.

## v0.8.0 — Backup and restore — 2026-12-18

M7: the engine can copy itself while it runs, on a schedule, keep the
newest copies, and restore one into a new directory. A backup is on the
same disk and holds every tenant. Copies off the machine are not built
yet ([design §13](docs/design.md#backup-and-restore)).

- `commerce-db --backup-dir PATH [--backup-every SECS] [--backup-keep N]`
  takes a backup every interval (default one hour) into a new directory
  per backup, and keeps the newest N (default 7). A tick with nothing
  written since the last backup takes none. Ticks that pass while a
  backup runs are skipped, not queued (#169, #170).
- `commerce-db restore --from BACKUP_DIR --to NEW_DIR` starts a new
  database from a backup. The copy gets a new version secret, so clients
  refuse versions from the original after the backup. The destination
  must not exist; a failed restore leaves it to delete (#168).
- A backup holds a single moment: the writes that returned before it
  started, and no later ones. Writes that overlap a backup wait for it,
  about its length: 58 ms at 64 MiB and 114 ms at 256 MiB on the reference
  machine. Linking the tables is most of that, and it grows with their
  number ([benchmarks](docs/benchmarks.md#backups-what-a-writer-waits-for-173)) (#167, #173).
- Checked on a simulated disk that is cut off after every step of a
  backup, a restore and a prune, and on a real disk in CI, where a
  backup taken during writes and compactions restores to exactly the
  writes before it (#171, #172).

**Changed behaviour.** `open` refuses a directory that has files but no
`MANIFEST`, which is what an unfinished backup looks like; before, it
started an empty storage in it. No data format changed: a directory
written by v0.7.0 opens as before.

**Not built.** Copies off the disk, per-tenant backup, point-in-time
recovery, replication.

## v0.7.0 — 2026-12-11

Three of the losses the comparison published (v0.6.0) are closed,
rerun on the same Linux machine. Writes to one tenant share a sync, so
one tenant takes 3,300–3,900 price changes a second instead of about
350, and a sale-like peak is acknowledged at p99 22–28 ms instead of
46 s, as the tuned stack does (#136). Facet counts read fewer, wider
lists and cost less CPU per request: 8,700 a second instead of 1,400,
level with Elasticsearch, and search is 14 % faster (#139). Cached
reads, searches under load, a price change with one client and search
quality are still losses (`docs/comparison.md`). The engine's
freshness is unchanged: every write showed on every surface at its
acknowledgement, with no stale read. A data directory written by an earlier version is
refused on open; load the data again.

### One tenant's write ceiling (#136)
- A write to a tenant releases the tenant's lock once its batch is in
  line for the log, and waits for the sync without it. Writes to one
  tenant that follow each other closely now share a sync, as writes to
  different tenants already did (#88). On a laptop, one tenant's price
  changes went from about 350 a second to about 7,000 at 64 clients,
  and the #121 peak (500 a second) is acknowledged at p99 10–13 ms
  instead of falling 2–12 s behind. Rerun on the comparison's Linux
  machine, one tenant takes 3,700–3,900 writes a second (about 350
  before; the tuned stack 3,900), and the peak is acknowledged at p50
  6.0 ms and p99 22 ms instead of 14 s and 46 s, as the stack does
  (`docs/benchmarks.md`, *One tenant's write ceiling*).
- `storage`: `Storage::submit` puts a batch in line and returns a
  `Pending`, durable once `Pending::wait` returns. A batch can be
  chained to an earlier one (`Link`): it is written only if that one
  was. `Wal::append_chained` does the same within a group.
- `catalog`: a write reads the tenant's batches still in flight on top
  of its snapshot. The observer hears every write in the tenant's order,
  one at a time, no longer under the tenant's lock.

### Search and facet counts (#139)
- Facet counts are 6.2 times faster on the Linux machine (1,400 →
  8,700 a second, level with the tuned stack's Elasticsearch; p99 at 64
  clients from about 190 ms to 24 ms) and 3.2–4.2 times on a laptop.
  Search is 14 % faster on Linux. The block cache's locks, blamed by
  #123's profile, were measured not to be the limit: the CPU per
  request was (`docs/benchmarks.md`, *Search and facet counts*).
- `catalog`: range bands are cut at every number of two significant
  digits (1, …, 9, 10, 11, …, 99, 100, 110, …), not at 1, 2, 5, 10, …,
  so round price edges (R$ 150, 250, 400) are whole bands and a facet
  count no longer scans the whole shop's prices. Each value is also in a
  wide band of the 1-2-5 series, so a range over the whole shop reads a
  dozen lists, not hundreds; without them the freshness probe's reads
  cost a third more CPU on Linux.
- `postings`: `Container::union_all` unites many containers in one pass.
- `catalog`: `Reader::summary` reads what a card shows (title, status,
  each variant's price, stock and availability) without attribute
  names, categories or related products; search, listings and related
  blocks build their cards from it. Search is about 10 % faster alone,
  cold listings and related blocks 20–35 %. Price changes are 3–7 %
  slower under load.
- **Breaking:** a data directory with a tenant written before #139, or
  by `main` between PR #147 and the wide bands, is refused on open
  (`index_format` on the tenant's record, now 2); load the data again.

### Tools
- `crates/compare/linux/aws.sh` says when its cleanup fails, and prints
  the commands that finish it by hand, instead of reporting a machine
  terminated that was still running (#150).

## v0.6.0 — 2026-12-10

M6: the comparison against the typical stack. The same catalog, probes
and rules run against this engine and against Postgres, Redis, Debezium,
Kafka, a sync worker and Elasticsearch, on one Linux machine, by one
script anyone can run. Every write showed on every surface at its
acknowledgement, with no stale read; the stack's search and facets
stayed about a second behind, and longer after a crash. The engine runs
in about 50 times less memory, with no code to keep copies in
agreement. It loses on raw speed (cached reads, searches, writes to one
tenant, a sale-like peak) and on search quality, and those losses are
in the same table as the wins: `docs/comparison.md`. Full tables in
`docs/benchmarks.md`.

### Comparison benchmark (M6)
- `docs/comparison.md`: the claim, the method, every result with the
  losses beside the wins, how to run it again, and where to say the
  setup is unfair (issues labelled `fairness`). The README's headline
  gives the freshness number with its cost (#128).
- `stack/`: the typical stack of design §3, started with one command.
  It runs Postgres 18, Redis 8, Elasticsearch 9, Kafka 4 and Debezium 3,
  pinned by digest. Every setting that is not a default is listed in
  `SETTINGS.md` with its source (#119).
- The `stack` crate: the catalog file both systems are loaded from
  (`stack export`), the Postgres loader (`stack load`), and the sync
  worker that keeps Elasticsearch following Postgres (`stack sync`)
  (#119).
- The probe runs against a `Target`, so the same rules measure any
  system. A schedule of looks (5 ms, or a tenth of a write's age, and
  once more at the acknowledgement) keeps each result precise to the
  larger of the two. A write not seen within a cap counts as never seen
  (#118).
- The `compare` crate. `compare export` writes the probe's catalog as a
  catalog file. `compare load-engine` imports it into a tenant over gRPC.
  `compare probe --target engine` checks the tenant holds the catalog as
  loaded, then probes it over gRPC (#118).
- The stack's storefront backend (`stack::app`). It reads pages,
  listings and related blocks cache-aside with a 300 s TTL, and search
  and facets from Elasticsearch. A price change deletes cached answers
  under a median or a tuned policy. `compare probe --target stack`
  measures it. `compare agree` checks that the engine and the stack give
  the same answers on a fresh catalog. The probe gained a warmup, and
  it no longer looks before an acknowledgement (#120).
- Write-to-visible compared and published (`docs/benchmarks.md`, raw
  reports in `docs/results/m6/`). The sync worker logs how far behind
  the Postgres commit each step is. The probe asks search and facets
  from the oldest write not seen yet, which an index always behind a hot
  product had hidden. It also gained concurrent writers
  (`--writers N`), each product always through the same one. A stack
  write no longer deletes the owner sets of cached keys, which left keys
  a reader refilled out of reach of later writes (#121).
- Runs with a failure: `compare probe --kill CMD --start CMD` kills a
  part 30 s after the first write (`--fault-at`) and starts it again
  `--fault-for` seconds later. Failed calls are then counted, not fatal:
  a call with no answer within 1 s fails, a write is sent again until
  acknowledged. The report adds failed calls, the failure window, stale
  reads in it, the time until its writes show everywhere, and a timeline.
  The stack's backend reconnects to Postgres and Redis, and on a Redis
  error the median backend fails the request (Django) while the tuned one
  reads Postgres (Rails). Results in `docs/benchmarks.md` (#122).
- `compare speed`: read speed and write cost in a closed loop, warm and
  cold, at 1 to 256 clients, on the benchmark catalog; `--target null`
  measures the clients' ceiling. `compare load-engine --max-answers N
  --max-answer-mib N` sizes the tenant's kept answers. Results in
  `docs/benchmarks.md`, losses stated: under load the stack serves more
  warm reads, searches and writes (#123).
- `compare quality`: search quality on judged queries, NDCG@10 and
  recall@100, against Elasticsearch asked with every word or any word,
  with its `standard` or `english` analyzer. `crates/compare/esci/prepare.py`
  draws a sample of Amazon's Shopping Queries Dataset (ESCI). Results in
  `docs/benchmarks.md`, the loss stated: 0.477 against 0.620, half of it
  queries that find nothing because every word must match (#124).
- `compare resources`: memory, CPU and disk per container while a
  command runs. A `Dockerfile` and `compose.yaml` at the root run the
  engine in a container. `crates/compare/glue/count.py` counts the code
  each side needed. Results in `docs/benchmarks.md`: under the #121 load
  the engine takes 75–78 MiB and 0.7 of a core, the stack's six parts
  3.9–4.0 GiB and 2.7–3.4 cores; 549 of the stack's lines only keep its
  copies in agreement (#125).
- The stack's Kafka keeps its log in its volume (`KAFKA_LOG_DIRS`); the
  image's default put it in `/tmp` inside the container (#125).
- The comparison published from Linux. `crates/compare/linux/aws.sh`
  creates an AWS `c7g.4xlarge` with an EBS gp3 disk and runs #121,
  #122, #123 and #125 there (`setup.sh`, then `runs.sh`), each run on a
  fresh system, with the systems and the clients on separate cores. It
  then copies the results back and deletes what it created. A failed
  run can be run again on its own. The tables in `docs/benchmarks.md`
  now come from this machine (raw reports in
  `docs/results/m6/linux/`); the Mac's stay. On Linux the stack is as
  fresh as the engine on pages and as fast to acknowledge, and the
  engine falls behind at the 500-writes-a-second peak (#126).
- The server sets `TCP_NODELAY` on every connection. Without it, Linux
  delayed every answer on a quiet connection by up to 40 ms; macOS
  hid this (#126).
- `stack/run.sh load` no longer fails when Kafka Connect answers the
  connector's first status with a 404, which it does until the
  connector exists. About one load in five failed. Postgres's
  healthcheck goes over TCP, so it no longer passes during the image's
  initialisation. Debezium's image is pinned to its current digest,
  after quay.io pushed the tag again (#126).
- The side-by-side demo: `/side-by-side` in the demo store sends one
  price change to the engine and to the typical stack. It then shows,
  on each side, when the page, listing, related block, search and facet
  counts first show the new price. `stack serve` puts the stack's
  backend (`stack::app`) behind HTTP. `npm run catalog-file` writes the
  demo store's catalog as a catalog file for both systems.
  `apps/demo-store/side-by-side.sh [tuned|median]` starts everything
  with one command and checks the two agree first. `npm run record`
  records `docs/images/side-by-side.gif` with headless Chrome and
  ffmpeg (#127).

## v0.5.0 — 2026-12-07

M5: shapes a provider registers. A small language — `DEFINE SHAPE`,
SQL-flavoured, with domain verbs (`IN CATEGORY`, `TRAVERSE`, `MATCHES`) —
checked against each tenant's attributes; its answers kept fresh by the
same closure as the built-in shapes, or computed from the indexes. SQL it
doesn't have is refused with why and what to write instead. Validating
tells what a shape would cost before it is registered; introspection lists
every shape and attribute. And M4's latency target turned out to be met:
the benchmark had been slowing itself. The language is in
`docs/shapes.md`; numbers in `docs/benchmarks.md`.

### Shape registration (M5)
- The `define` crate: `DEFINE SHAPE` parsed by a hand-written recursive
  descent parser into a syntax tree, printed back in one canonical
  layout; common SQL the language refuses (joins, `OR`, aggregates,
  subqueries, `LIKE`, `OFFSET`…) recognized so that it can be explained;
  errors with line and column (#101).
- A checker against the tenant's schema: parameter types inferred from
  use, every problem reported with why and what instead; plans built only
  from reads the catalog already does — kept walks (one product, a
  category's members, a related block) and index plans computed per
  call (#102).
- Registered shapes run through the engine like the built-in ones:
  kept, coalesced, budgeted and dropped by the closure, each step
  recording what it read (#103).
- `Shapes.ValidateShape`, `RegisterShape`, `DropShape`, with the
  `validate` and `register` roles: shapes stored per tenant as text,
  compiled again after a start, versioned; renaming an enum value a
  registered shape names is refused (`FAILED_PRECONDITION`); refusals as
  a `ShapeRefused` detail (#104).
- `Storefront.Call`: a registered shape by name, every parameter by name
  as a typed value; rows of typed cells with their columns. Go
  `Store.Call`, TypeScript `store.call` (#105).
- What a shape would cost — answers it can keep, bytes per answer,
  fan-out of one product write — from a census of the tenant's index
  records; checked against keeping every answer on the benchmark catalog
  (#106).
- `Shapes.ListShapes` and `GetSchema`: every built-in and registered
  shape with its parameters, description and method, and every
  attribute with its values. The demo store builds its filters from each
  store's schema and shows a registered shape (#107).

### Fixed
- The neighbours benchmark slowed itself: its counting allocator added
  to shared counters on every allocation of every thread, and the
  threads queued on them. The probe and the storage benchmark now count
  the heap only while loading (`measure::heap`, replacing `stats_alloc`).
  Measured again, small tenants' write p99 beside a big tenant is 1.7
  times alone (median of three runs), within M4's target of 2× that
  v0.4.0 reported as not met; 1.1 with `--split`. The benchmark's big
  tenant now imports 200,000 products, enough to last the run (#88).

## v0.4.0 — 2026-12-07

M4: many stores on one engine. Each tenant has its own settings,
versions, credentials, quotas and fair share of memory, and every
inspection names who looked. Small tenants beside a big one that imports
and is read hard keep their answers in memory and read as fast as alone;
their writes are 2.5 to 3.4 times slower at the p99 than alone, against
a target of 2 — open, and the first thing M5 carries (#88). Numbers in
`docs/benchmarks.md`.

### Multi-tenancy (M4)
- `probe neighbours`: small tenants measured alone and beside a big one
  that imports and is read hard, with the ratio of their p99s and what
  the shared storage did; the probe reports read latency too (#81).
- Tenant settings in the node's own storage: `Admin` reads a tenant
  (`GetTenant`), replaces its settings (`SetTenantSettings`, for now the
  most answers it may keep) and suspends or resumes it
  (`SetTenantStatus`). Changes apply at once and survive a restart. A
  suspended tenant's Storefront and Writes calls fail with
  `FAILED_PRECONDITION` and a `TenantSuspended` detail; its data is kept.
  Every change takes the node's next config version, reported by Admin
  and `GetStats`. Both SDKs have the calls and the error (#82).
- Versions per tenant: a version counts only its tenant's writes, so it
  no longer tells a tenant how busy its neighbours are. A version names
  its tenant and database, and `at_least` from another tenant, another
  database or an older server fails with `INVALID_ARGUMENT` instead of
  `UNAVAILABLE` forever; the demo store reads without a stale cookie's
  version on that code. Versions from earlier servers are refused: read
  without one, or write again (#85).
- Credentials and roles: every call carries a bearer token,
  `authorization: Bearer <token>`, scoped to tenants and to roles (read,
  write, import, inspect, admin; validate and register for M5). Tokens
  are stored as SHA-256 hashes and shown once. `Admin` creates, lists and
  revokes credentials. On a server with none, `COMMERCEDB_TOKEN` becomes
  the first admin credential, or a new token is printed once. No or an
  unknown token is `UNAUTHENTICATED`; a call outside the credential is
  `PERMISSION_DENIED`. The server listens only on loopback unless
  `--allow-plaintext`: TLS belongs to a proxy. Both SDKs take a token
  (`WithToken`, `{ token }`), and the demo store sends
  `COMMERCEDB_TOKEN` (#83).
- The inspection audit names its caller: one line on standard error per
  Inspection call, written once the call is decided, with the
  credential's name and id, the tenant, what was asked and the outcome —
  refused calls and calls without a credential too, never the token. The
  server's library takes another sink (`Service::audited`) (#84).
- Write-to-visible per tenant, from the node itself: from when an `Apply`
  arrives to its ack, kept per tenant since the server started, within
  12.5%. `GetStats` reports it as `write_to_visible` — count, p50 to
  p99.9, maximum and buckets — and both SDKs and the demo store's Inspect
  page show it (#84).
- Quotas per tenant: a write rate in operations a second and a storage
  quota in bytes, as tenant settings (unset: no limit). An `Apply` over
  the rate fails with `RESOURCE_EXHAUSTED` and a retry-after; an import
  waits for its turn instead. At or over its storage quota, a tenant's
  writes that may add data fail; price, stock and availability changes,
  moves, renames and deletes still go through. Stored bytes come from a
  new `Storage::approximate_size`, which the LSM answers from its table
  indexes and memtables without reading data. `GetStats` reports each
  tenant's usage; the SDKs expose the settings and a `QuotaExceeded`
  error detail (#86).
- Fair memory: kept answers are weighed in bytes, and a tenant's budget
  is in bytes as well as in answers (`max_answer_bytes`, 64 MiB by
  default). The node caps every tenant's answers together
  (`--answer-memory`, 1 GiB by default); past the cap, the tenant
  furthest over its fair share gives back first. A write that changes
  more than 4,096 tags clears its tenant's answers instead of looking
  each up. `GetStats` reports bytes kept per tenant and in all, the cap,
  and what it pushed out. `probe neighbours --answer-memory` shows the
  small tenants keeping every answer beside the big one (#87).
- The latency histograms grow to the highest bucket they record: a
  tenant's write-to-visible distribution takes about 1.8 KiB instead of
  3.9 (#87).
- Fair writes: typed writes to the LSM share a sync (group commit), each
  write waiting in order for the group that logs it; bulk batches go
  alone. Beside a big tenant read by four threads, small tenants' write
  p99 fell from six times their p99 alone to about two; with the big
  tenant also importing, the neighbours benchmark gives 1.9 to 4.1 (median
  3.3), so M4's target of 2× is not met yet. Under a slowdown, a tenant is
  delayed by its share of the recent bytes written, which the catalog
  keeps per tenant; the stop thresholds hold everyone alike. New
  `Storage::admit_share` and `Storage::write_admitted` (#88).
- The neighbours benchmark on Linux, on AWS: small tenants' write p99
  beside the big one is 3.4 times alone on a local NVMe SSD and 2.5 on
  EBS gp3, steady across runs (#88).
- The demo store seeds two stores, clothes and wine, each with its own
  attributes (#89).

### Fixed
- The heap counter of `bench` (and now `probe`) counted every
  reallocation's growth twice. The v0.3.0 comparison was re-measured: on
  100,000 products the LSM holds 13 MiB where the log holds 604 (24 and
  852 as published with v0.3.0) (#81).

## v0.3.0 — 2026-12-06

M3: the storage layer becomes an LSM, and nothing above it noticed. On a
100,000-product catalog it holds 24 MiB of memory where the log held
852, reopens in 83 ms instead of 8.3 s, and keeps 94 MiB on disk where
the log kept 6 GiB until rewritten by hand; it reads slower, in
microseconds still, and every number is in `docs/benchmarks.md`.

### Storage becomes an LSM (M3)
- A storage benchmark (`bench` crate): a generated catalog's real batches
  recorded once and replayed into a storage implementation, reporting
  load and write latency, point reads, missing-key reads and scans as
  percentiles, reopen time, the heap the open storage holds, bytes on
  disk and write and space amplification. The `LogStorage` baseline is in
  `docs/benchmarks.md` (#63).
- The probe's latency histogram and seeded generator moved to a `measure`
  crate shared with the benchmark.
- The storage layer does all its I/O through a `FileSystem` trait, with
  the operating system's (`RealFs`) and a simulated one (`SimFs`) that
  keeps files in memory and, on a crash, loses or tears whatever was not
  synced. Generated histories now crash `LogStorage` through it, in the
  middle of writes and log rewrites too (#64).
- Sorted table files (`storage::table`): prefix-compressed 4 KiB blocks,
  a Bloom filter over the keys, an index held in memory, a checksummed
  footer; versions with sequence numbers and deletions, read by key at a
  snapshot or by a cursor in either direction (#65).
- CRC-32C is computed eight bytes at a time: 3 µs per 4 KiB instead of
  11.5 µs.
- `LsmStorage`: writes go to the log and a memtable, full memtables are
  flushed to tables in the background, a manifest names the live tables,
  and reads merge memtables and tables at their snapshot; a block cache
  keeps checked data blocks. Only the log after the flushed point is
  replayed on open, and keys no longer live in memory. The server and
  the probe use it (#66).
- **Breaking:** a data directory written by v0.2.0 is refused; load the
  data again. `bench --storage lsm` measures the new storage.
- Compaction: leveled, with level 0 merged as a group, on a background
  thread of its own; old versions and deletions nothing below can hide
  are dropped; a table that overlaps nothing below moves down unwritten.
  Compaction reads around the block cache. The benchmark reports exact
  write amplification for the LSM (#67).
- The memtable prunes as it is written: versions no live snapshot can
  see go, and a deletion that hides nothing older goes too, so a
  best-sellers listing whose ranks keep changing no longer walks over
  dead keys. Page 1's p99 under continuous rank changes stays under
  300 µs, where it reached 1.03 ms (`bench --example ranks`). A memtable
  is also frozen once its log reaches four times its size (#68).
- Backpressure: when flushes and compaction fall behind, writes are
  delayed past a slowdown threshold and wait past a stop one, counted
  in level 0 tables, bytes compaction owes and frozen memtables, and give
  up after 10 s with the new retryable `Error::Busy`. `Storage::write_with`
  takes a `Priority`: bulk writes slow down first and wait before the
  writer lock, one at a time, stepping aside for typed writes. During a
  write burst, level 0 stays at most 14 tables and read p99 under 150 µs
  (`bench --example burst`) (#69).
- Bulk import: `Writes.Import`, a bidirectional stream of chunks, each
  applied as one request at bulk priority and acknowledged after its
  closure; resumed by sending it again, chunks already applied replay.
  `Store.Import` (Go) and `store.import` (TypeScript), 100 operations per
  chunk by default. Merge keeps products a dump omits; replace deletes
  them, only when the count the client sends matches what the server saw.
  The write path leaves out writes that change nothing, so a re-sync of an
  unchanged catalog writes only its idempotency records. A tenant's write
  lock lets typed writes go before import chunks, and writes are admitted
  by the storage before taking it. The probe runs beside an import
  (`--import N`), and the benchmark reports import speed (#70).
- The LSM's log no longer starts a segment at every memtable freeze:
  syncing a freshly started file was slower, and writes were measured
  1.3 ms slower for it. A segment may now hold batches on both sides of a
  flush, and recovery applies only those after it. The comparison with
  `LogStorage`, on 10,000 and 100,000 products, is published in
  `docs/benchmarks.md`; `bench --example write_latency` shows where a
  write's time goes (#71).

## v0.2.0 — 2026-12-05

M2: facets and search, as fresh as a product read. Every read surface of
phase 1 — product page, listing, facet counts, search — is checked by the
write-to-visible probe, and none is observed stale after a write's
acknowledgement.

### Facets and search (M2)
- An attribute index: for each enum and bool attribute value, the
  variants that carry it, plus which are active and which purchasable,
  as compressed bitmaps written in the same batch as each product write
  (#47).
- Range filters over prices, per currency, and integer attributes: exact,
  inclusive bounds, from 1-2-5 bands and ordered keys kept by the same
  index (#48).
- Signed integers in the key encoding (`keys`), ordered and in the fewest
  bytes.
- The `facet_counts` shape: for a category and its subcategories, under
  the ticked filters, how many products carry each value of each facet
  asked for, with disjunctive counts and price and integer bands, computed
  per read from the index (#49).
- Text analysis for search (`text` crate): Portuguese and English product
  and query text into the same terms — accent folding, plural stemming,
  stopwords dropped from queries, the word being typed kept as a prefix
  (#50).
- A term index: the terms of each variant's title, description, text
  attributes and SKU, by field, kept in the write path, with prefix lookup
  over the sorted keys and enum value names searchable through a
  dictionary that a rename rewrites without touching products (#51).
- The `search_products` shape: every word typed, the last as a prefix,
  combined with filters and facet counts, ordered by a weighted match
  score, newest, price or category rank, a stable page at a time, computed
  per read (#52).
- Facet counts and search over gRPC (`Storefront.FacetCounts`,
  `Storefront.SearchProducts`) and in the Go and TypeScript SDKs, with
  read-your-writes; the engine's `computed` statistic in `EngineStats`
  (#53).
- The write-to-visible probe reads facet counts and search too, five
  surfaces in all, with the same stale-read accounting; the demo store has
  a search box and facet filters on the category page (#54).

### Changed
- Every variant now has a document number in the attribute index. Data
  written by v0.1.0 has none, and writes to its products are refused:
  load it again.

## v0.1.0 — 2026-11-30

The first release: the storage layer (M0), the commerce core (M1), and
what was built on them before M2.

### Storage (M0)
- A write-ahead log in segments, with checksummed records, explicit fsync
  and recovery that tells a torn write from corruption.
- An ordered in-memory index over the log, with snapshots, and a log rewrite
  that runs alongside reads and writes.
- Order-preserving key encoding, prefixed by tenant.
- Tested against a crash at every byte offset of the log, and against an
  in-memory reference model.

### Commerce core (M1)
- Products with variants, typed attributes, categories in a tree, and
  edges, laid out as keys; per-tenant write locks.
- Typed writes as atomic requests, idempotent per key for 24 hours, each
  acknowledged with a version for read-your-writes.
- Three built-in shapes — `get_product`, `list_category_page`,
  `related_block` — kept materialized in memory per tenant, with
  dependencies declared as tags while they are computed.
- The invalidation closure: every write drops the answers it changes,
  under the tenant's lock, before it is acknowledged.
- A gRPC server (`commerce.v1`), with the invalidation stream defined in
  the protocol but not yet served.
- A write-to-visible probe that measures, from outside, how long each
  write takes to show on every surface, and fails on any stale read.

### Since M1
- Go and TypeScript SDKs: a store per tenant, idempotency keys reused
  across retries, read-your-writes by default, typed errors.
- An inspection API for operators: records and their stored keys, what an
  answer is made from, recent closures, statistics.
- A demo store in Next.js to browse, manage and inspect a catalog.
