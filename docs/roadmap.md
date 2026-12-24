# Roadmap

How the [design](design.md) gets built. Each milestone is a thin
slice that runs end to end and can be shown, not a layer finished in
isolation. Work inside a milestone is tracked as GitHub issues under the
milestone of the same name.

Everything here is phase 1 of [§4](design.md#4-scope-and-non-goals), on a
single node ([§10](design.md#10-deployment-topology)): the default
configuration, not a stripped-down one.

## M0 — Storage v0

**Done** on 2026-11-29 ([v0.1.0](../CHANGELOG.md)).

The simplest correct storage engine, written from scratch
([§13](design.md#13-storage-engine)).

- Cargo workspace, CI (format, lint, tests)
- The storage trait: get, put, delete, ordered range scan, atomic batch
- Write-ahead log: framed records with checksums, explicit fsync policy
- Ordered in-memory index from key to log offset
- Recovery by replay, truncating a torn tail at the first bad checksum
- Log rewrite to drop superseded versions
- Order-preserving key encoding, tenant-prefixed from the first key

**Done when** a crash at any byte offset of the log recovers to a consistent
state, checked by truncation tests, and the storage layer agrees with an
in-memory reference model under property tests.

## M1 — Commerce core

**Done** on 2026-11-29 ([v0.1.0](../CHANGELOG.md)).

The headline mechanism, on the smallest surface that shows it
([§5.2](design.md#52-correct-invalidation-by-construction-mechanism)).

- Product, variants, Category with materialized path, typed edges
  ([§6](design.md#6-data-model)), laid out as keys in storage
- Hard-coded shapes: `get_product`, `list_category_page`, `related_block`
- Typed writes (`set_price`, `adjust_stock`, `upsert_product`, …): atomic
  batches, idempotency keys, a version in every ack
  ([§7](design.md#writes-are-typed-domain-operations))
- Materialized shape results with a dependency function per shape
- Invalidation closure applied before a write is acknowledged
- gRPC server for the shapes, with the invalidation stream in the protocol
  even if not yet served ([§7](design.md#wire-protocol))
- Write-to-visible probe: the engine's own measurement of
  [§5.1](design.md#51-write-to-visible-latency-primary)

**Done when** no read after a write's acknowledgement returns the old value
from any shape, checked by tests that interleave writes and reads.

Added after M1, before M2: client libraries for Go and TypeScript, an
inspection API for operators, and a demo store that shows the mechanism
on screen ([§14](design.md#client-libraries)).

## M2 — Facets and search

**Done** on 2026-12-05 ([v0.2.0](../CHANGELOG.md)).

Every phase 1 read surface fresh
([§14](design.md#14-structures-above-the-storage-layer)).

- Bitmap index over attribute values, updated in the write path. The
  attribute schema it needs was built in M1, already per tenant.
- `facet_counts`
- Tokenizer and normalisation for Portuguese and English
- Term and prefix index in the same bitmap family
- `search_products`: text, filters and facet counts in one query, simple
  match score plus registered sort keys

**Done when** the write-to-visible probe covers product, listing, facets and
search, and none of them can be observed stale after acknowledgement.

What it took, issue by issue (#47–#54): the attribute index as posting
lists in the write path, range filters from bands and ordered keys, facet
counts and search computed per read from the index rather than kept,
Portuguese and English text analysis, a term index by field, both shapes
on the wire and in the SDKs, and the probe and demo store covering them.
Each decision is in [§14](design.md#14-structures-above-the-storage-layer).

## M3 — Storage becomes an LSM

**Done** on 2026-12-06 ([v0.3.0](../CHANGELOG.md)). The comparison with
v0 is in [benchmarks](benchmarks.md#m3-v0-against-the-lsm-2026-12-06-71).

The storage layer grows up without the layers above noticing
([§13](design.md#written-from-scratch-in-steps)).

- Ordered memtable, flushed to sorted files
- Read path merging memtable and files
- Compaction, and the strategy choice it forces
- Tombstones, and rank-in-key on hot paths
  ([§15](design.md#two-storage-level-hazards-specific-to-peak))
- Backpressure when writes outpace compaction
- Bulk import as a streaming RPC, closure per chunk — the write burst that
  justifies the LSM ([§7](design.md#bulk-import-is-a-separate-path))
- Storage benchmarks, v0 against LSM

**Done when** every test from M0–M2 passes unchanged on the new storage
layer, and the key index no longer has to fit in memory.

## M4 — Multi-tenancy

**Done** on 2026-12-07 ([v0.4.0](../CHANGELOG.md)). It closed with its
latency target reported as not met — small tenants' write p99 3.3 times
alone — but those numbers were inflated by the benchmark's own counting
allocator. Measured again in #88 (M5), the median of three runs is 1.7
beside a big tenant that imports 200,000 products and is read hard, and
1.1 with the big tenant on a storage of its own; reads stay within 2×,
no write was refused with `Busy`, and the generated test over every
call, role and tenant passes
([benchmarks](benchmarks.md#the-measuring-mistake-2026-12-07-88)).

The target user of [§2](design.md#2-target-user) as a first-class dimension
([§9](design.md#9-multi-tenancy)).

- Tenant named per request, routed through indirection, never node mapping
  ([§7](design.md#tenants-are-named-per-request),
  [§12](design.md#12-control-plane))
- Service credentials scoped to tenants and roles
  ([§7](design.md#applications-authenticate-as-services))
- Inspection API: read-only, audited, its own role
  ([§7](design.md#inspection-replaces-the-ad-hoc-query))
- Attribute schema per tenant, shapes validated against it
- Quotas and per-tenant eviction budgets
- Invalidation closure bounded per tenant

**Done when** small tenants' read, acknowledgement and write-to-visible
p99s stay within 2× of their p99s alone, with no busy refusals, while a
big tenant imports and is read hard — the median of three runs of the
neighbours benchmark ([benchmarks](benchmarks.md#neighbours-2026-12-06-81))
— and a generated test over every call, role and tenant shows no call
succeeds outside its credential.

## M5 — Shape registration

**Done** on 2026-12-07 ([v0.5.0](../CHANGELOG.md)). `list_category_page`
and `related_block`, written in the shape language, answer the same as the
Rust shapes with the same tags but the breadcrumb's, over the whole
benchmark catalog; the oracle passes over 256 generated shapes, and fails
when any one of ten tag recordings is removed; every refused construct has
a test that its message names it and an alternative, and appears in
[shapes.md](shapes.md); validating writes nothing, key for key. A
registered shape's kept read is within 3% of the built-in it copies
through the server, and 125 ns slower inside the engine
([benchmarks](benchmarks.md#kept-reads-built-in-and-registered-2026-12-07-108)).
Along the way, #88 found that M4's latency target had been met all along:
the benchmark's own allocator had made it look missed.

Providers define their own shapes ([§7](design.md#7-query-interface)).

- `DEFINE SHAPE` parser and compiler to the structures above
- Dependency function derived at registration
- Rejection messages that name the construct and the alternative
- Validate-only registration: dependencies, planned indexes, estimated cost
- Introspection of the shape catalogue with descriptions, and of the tenant's
  attribute schema

**Done when** the built-in listing and related block, written as `DEFINE
SHAPE`, give the same answers and tags as the Rust shapes on the benchmark
catalog; the oracle passes over at least 200 generated shapes and fails
when any single tag is removed; every rejected construct has a test that
its message names the construct and an alternative; validate-only
registration changes nothing; and a registered shape's kept read is within
10% of the built-in it copies.

## M6 — Comparison benchmark

**Done** on 2026-12-10 ([v0.6.0](../CHANGELOG.md)), published in
[comparison.md](comparison.md). On one Linux machine, every write showed
on every surface at its acknowledgement, with no stale read, while the
typical stack's search and facets stayed about 1 s behind. The engine
runs as one process in about 50 times less memory. It loses on raw
speed (cached reads, searches, writes to one tenant, a sale-like peak)
and on search quality. Those losses are in the same table as the wins,
and two are open issues (#136, #139). An issue labelled `fairness`
invites people who run the stack to say where its setup is unfair.

Both issues were closed in [v0.7.0](../CHANGELOG.md) on 2026-12-11:
one tenant's writes and the sale-like peak now keep up with the tuned
stack, and facet counts are level with its Elasticsearch. Cached
reads, searches under load, a price change with one client and search
quality are still losses.

The first public number ([§17](design.md#17-benchmark-honesty)).

- The typical stack from [§3](design.md#3-the-problem), assembled with
  defaults and reasonable tuning
- Probes across every surface, the same for both systems
- Published distribution, including where this engine loses

## M7 — Backup and restore

**Done** on 2026-12-18 (#167–#174), released with the changelog entry for
the next version. The engine takes backups of itself while it runs, on a
schedule, keeps the last few, and restores one into a new directory with
a new version secret. A backup is on the same disk as the engine and holds
all its tenants; copies off the disk are not built ([design §13](design.md#backup-and-restore)).
A write that overlaps a backup waits for it, about the length of the backup:
58 ms at 64 MiB, 114 ms at 256 MiB ([benchmarks](benchmarks.md#backups-what-a-writer-waits-for-173)).

## M8 — Off-site backups

Issues [#184](https://github.com/andrevnobre/commerce-db/issues/184)–[#189](https://github.com/andrevnobre/commerce-db/issues/189):
a finished backup is uploaded to an S3 bucket, incrementally, and the bucket
keeps the same number of backups as the disk does. A failed upload is retried
on the next tick. `restore --from s3://…` restores from the bucket. Credentials
come from the AWS environment; CI uses OIDC. The decisions are in
[design §13](design.md#off-site-backups). Released with the changelog entry for
the next version.

## Later

Cart, replication across nodes and regions, edge, CDC ingest, an MCP adapter
generated from introspection ([§7](design.md#7-query-interface)), and phase 2
(checkout and orders). Each waits on open questions in
the [design](design.md#open-questions) that the milestones above will inform.
