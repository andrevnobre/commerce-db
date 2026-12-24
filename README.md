# commerce-db

[![CI](https://github.com/andrevnobre/commerce-db/actions/workflows/ci.yml/badge.svg)](https://github.com/andrevnobre/commerce-db/actions/workflows/ci.yml)
[![Licence: AGPL v3](https://img.shields.io/badge/licence-AGPL--3.0-blue)](LICENSE)

A database engine for e-commerce, written in Rust, where a change to price,
stock or availability is visible on every read surface — product page,
category listings, facets, search — within milliseconds, with no sync
pipeline to operate.

On one Linux machine, a price change shows on every surface in under
7 ms at p99, and no read after the acknowledgement is stale. On the
typical stack (Postgres, Redis, Debezium, Kafka, Elasticsearch), search
and facets take 1.9 s, and 35 % of reads are stale. The stack serves
cached reads and searches faster, takes a single write faster, and its
search ranks better:
[the full comparison](docs/comparison.md), losses included.

![Changing a price in the demo store: the listing shows it on the next read, and Inspect shows the write dropping the one answer that showed the old price](docs/images/demo-store.gif)

*The [demo store](apps/demo-store): a price changes in Manage; the listing
shows it on the next read; Inspect shows that write's closure — what it
changed, and the kept answers it dropped before it was acknowledged.*

> **Status: early — not for production.** Built so far (milestones M0 to
> M6): products, categories and edges; read shapes kept materialized and
> invalidated before each write is acknowledged, facet counts and search
> among them; typed, idempotent writes and a streaming bulk import; a gRPC
> server with Go and TypeScript SDKs; an LSM storage layer written here,
> crash-tested on a simulated file system, with group commit;
> multi-tenancy — tenants with their own settings and versions,
> credentials scoped to tenants and roles, an audited inspection API,
> quotas, and memory and writes shared fairly between tenants;
> **shapes a provider registers** in a small SQL-flavoured language
> ([shapes.md](docs/shapes.md)), checked against each tenant's schema,
> kept fresh like the built-in ones, with refusals that say why and what
> to write instead, a cost estimate before registering, and introspection
> of every shape and attribute; and **a comparison against the typical
> stack** ([comparison.md](docs/comparison.md)), measured on one Linux
> machine by one script, its losses published beside its wins. See the
> [roadmap](docs/roadmap.md).
>
> **Not built yet:** it runs on a single node, with no replication. It
> can take backups of the whole engine on a schedule, and copy them to an
> S3 bucket (`--backup-store`), where they can be restored from. A backup
> copied off the machine survives the loss of the disk, but not a regional
> outage of the provider, and it costs what the provider charges (see
> [design §13](docs/design.md#off-site-backups)). Acknowledged writes
> survive a crash (they are synced to disk first). Ingest from an existing
> database (CDC) is not built either.

## The problem

A typical commerce stack keeps the same data in several systems: a relational
database, a cache, a search engine, a CDN. When a price changes, each of them
learns about it at a different time. The product page shows the new price
while the listing still shows the old one; search returns an item that sold
out a minute ago. Keeping those systems in agreement is permanent engineering
work — lag dashboards, reindex jobs, reconciliation scripts — and it still
leaves seconds to minutes of staleness.

## The idea

Remove the systems instead of tuning the pipelines between them. One engine
holds the catalog, prices, stock, facets, search and cart, and because it owns
both the data and the relationships between them, it knows exactly what a
write makes stale and updates it before acknowledging the write.

What makes that tractable is a closed query surface: applications call named,
registered *shapes* with typed parameters, never ad-hoc queries. Each shape's
dependencies are known in advance, so correct invalidation is a lookup rather
than a research problem.

## Try it

Requires [rustup](https://rustup.rs) (the toolchain is pinned in
`rust-toolchain.toml`) and, for the demo store, Node 24.

```sh
export COMMERCEDB_TOKEN=$(openssl rand -hex 32) # the first admin credential
cargo run --release -p server                 # commerce-db on 127.0.0.1:50051, in memory
cd apps/demo-store && npm install             # (another terminal, same token)
npm run seed                                  # two stores: clothes and wine
npm run dev                                   # http://localhost:3000
```

Add `-- --dir PATH` to the server to keep the data on disk (a directory
written by v0.2.0 or earlier is refused: seed it again), and
`-- --answer-memory MIB` to cap the memory kept answers take, 1 GiB by
default.

From code, through an SDK — [Go](sdk/go) or [TypeScript](sdk/ts):

```ts
import { brl, connect } from "@commerce-db/sdk";

const store = connect("127.0.0.1:50051", { token }).store("loja-demo");
await store.setPrice("camiseta-basica-m", brl(2990));
const page = await store.getProduct("camiseta-basica"); // sees the new price
```

```go
conn, _ := commercedb.Dial("127.0.0.1:50051", commercedb.WithToken(token))
store := conn.Store("loja-demo")
_ = store.SetPrice(ctx, "camiseta-basica-m", commercedb.BRL(29_90))
page, _ := store.GetProduct(ctx, "camiseta-basica") // sees the new price
```

Every call carries a credential — a token scoped to tenants and roles;
on a server with none yet, `COMMERCEDB_TOKEN` becomes the first, admin
over every tenant. Writes are idempotent and atomic; a read after a write
through the same store sees it. The wire contract is
[`commerce.proto`](crates/server/proto/commerce/v1/commerce.proto).

To see the comparison on one screen — one price change sent to this
engine and to the typical stack (Postgres, Redis, Debezium, Kafka,
Elasticsearch), every surface watched on both
([demo store](apps/demo-store#side-by-side)):

```sh
apps/demo-store/side-by-side.sh               # http://localhost:3000/side-by-side
```

![One price change sent to commerce-db and to the typical stack: every engine surface shows it at the first read; the stack's search and facets about a second later](docs/images/side-by-side.gif)

To measure write-to-visible latency
([§17](docs/design.md#the-write-to-visible-probe)):

```sh
cargo run --release -p probe -- --writes 5000 --rate 500 [--dir PATH]
```

To measure the storage layer itself
([§17](docs/design.md#the-storage-benchmark), results in
[benchmarks.md](docs/benchmarks.md)):

```sh
cargo run --release -p bench -- --products 10000 [--json]
```

To measure small tenants alone and beside a big one that imports
([§17](docs/design.md#the-neighbours-benchmark), results in
[benchmarks.md](docs/benchmarks.md#tenants)):

```sh
cargo run --release -p probe -- neighbours
```

## What is here

| Path | What |
|---|---|
| [`crates/storage`](crates/storage) | the storage layer: an LSM with a write-ahead log and group commit, crash recovery, sorted table files, compaction, backpressure, a simulated file system for crash tests |
| [`crates/keys`](crates/keys) | order-preserving key encoding, tenant-prefixed |
| [`crates/postings`](crates/postings) | sets of ids as compressed bitmaps: the posting lists of the indexes |
| [`crates/text`](crates/text) | text analysis for search: product and query text into the same terms, Portuguese and English |
| [`crates/catalog`](crates/catalog) | the commerce data model, typed writes, idempotency, the attribute and term indexes, inspection |
| [`crates/define`](crates/define) | the shape language: `DEFINE SHAPE` text parsed into a syntax tree, with errors that point |
| [`crates/shapes`](crates/shapes) | the built-in shapes, materialized answers, the invalidation closure, facet counts |
| [`crates/server`](crates/server) | the gRPC server and the wire contract: credentials and roles, quotas, the inspection audit |
| [`crates/probe`](crates/probe) | the write-to-visible probe: page, listing, related block, facet counts and search; and the neighbours benchmark |
| [`crates/bench`](crates/bench) | the storage benchmark: a catalog's real batches replayed into each storage implementation |
| [`crates/compare`](crates/compare) | the comparison: loading both systems from one catalog file, the agreement check, read speed, search quality, resources, and the Linux runs |
| [`crates/stack`](crates/stack), [`stack/`](stack) | the typical stack it is compared with: Postgres, Redis, Debezium, Kafka, Elasticsearch, the sync worker and the storefront backend |
| [`crates/measure`](crates/measure) | latency histogram and seeded randomness shared by the probe and the benchmark |
| [`sdk/go`](sdk/go), [`sdk/ts`](sdk/ts) | client libraries |
| [`apps/demo-store`](apps/demo-store) | the demo store (Next.js): two stores, each with its own catalog and attributes, and a page that puts it side by side with the typical stack |

## What it is not

Not a general-purpose database, and not a replacement for everything a
platform runs. Payments, identity, analytics and billing stay where they are.
The design explains where the line sits and why.

## Who it is for

E-commerce platform providers — vendors, storefront products and agencies
running many stores on shared infrastructure. Multi-tenancy is built into the
storage layout from the start.

## Why it exists

It is a learning project about database internals — the storage layer is
written from scratch for that reason — and an open-source project meant to be
used. The reasoning is written down in full, including the parts that are not
solved yet.

## Documentation

- [Design](docs/design.md) — the problem, scope, data model, consistency,
  storage, every decision with its alternatives, and the open questions
- [Comparison](docs/comparison.md) — against the typical stack: the claim,
  the method, every result, the losses beside the wins
- [Benchmarks](docs/benchmarks.md) — every measurement in full, with the
  machine and the command that made it
- [Roadmap](docs/roadmap.md) — milestones from the storage layer to the first
  public benchmark, tracked as
  [GitHub milestones](https://github.com/andrevnobre/commerce-db/milestones)
- [Changelog](CHANGELOG.md)

## Contributing

Pull requests are welcome; for anything larger than a small fix, open an
issue first. Commits are signed off under the
[Developer Certificate of Origin](https://developercertificate.org/). See
[CONTRIBUTING.md](CONTRIBUTING.md), and report security issues privately as
described in [SECURITY.md](SECURITY.md).

## Licence

[AGPL-3.0-or-later](LICENSE).
