# commerce-db

A database engine for e-commerce, written in Rust, where a change to price,
stock or availability is visible on every read surface — product page,
category listings, facets, search — within milliseconds, with no sync
pipeline to operate.

> **Status:** early. The storage layer (milestone M0) and the commerce core
> (M1) are done: products, categories and edges on a crash-tested log;
> three built-in read shapes kept materialized and invalidated before each
> write is acknowledged; typed, idempotent writes; a write-to-visible
> probe; and a gRPC server. Next are facets and search (M2). Not for
> production use.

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
  storage, and open questions
- [Roadmap](docs/roadmap.md) — milestones from the storage layer to the first
  public benchmark, tracked as
  [GitHub milestones](https://github.com/andrevnobre/commerce-db/milestones)

## Building

Requires [rustup](https://rustup.rs); the toolchain version is pinned in
`rust-toolchain.toml` and installed automatically.

```sh
cargo build
cargo test
```

To serve the engine over gRPC (the contract is
[`commerce.proto`](crates/server/proto/commerce/v1/commerce.proto)), in
memory or from a directory:

```sh
cargo run --release -p server -- --listen 127.0.0.1:50051 [--dir PATH]
```

From Go, through the [SDK](sdk/go):

```go
conn, _ := commercedb.Dial("127.0.0.1:50051")
store := conn.Store("loja-demo")
_ = store.SetPrice(ctx, "CB-M", commercedb.BRL(49_90))
page, _ := store.GetProduct(ctx, "camiseta-basica") // sees the new price
```

To browse, change and inspect a catalog in a browser, run the
[demo store](apps/demo-store).

To measure write-to-visible latency ([§17](docs/design.md#the-write-to-visible-probe)):

```sh
cargo run --release -p probe -- --writes 5000 --rate 500 [--dir PATH]
```

## Contributing

Pull requests are welcome. For anything larger than a small fix, open an
issue first, so the approach can be agreed before the code is written: the
design is still moving, and [the design document](docs/design.md) records
why things are the way they are. Run `cargo fmt`, `cargo clippy` and
`cargo test` before opening a pull request; CI runs all three.

## Licence

[AGPL-3.0-or-later](LICENSE).
