# The typical stack

The stack the comparison benchmark (M6) measures this engine against: the
one most commerce teams run, as [design §3](../docs/design.md#3-the-problem)
describes it.

```
app ──write──▶ Postgres ──WAL──▶ Debezium ──▶ Kafka ──▶ sync worker ──▶ Elasticsearch
 │
 └──cache-aside──▶ Redis
```

- **Postgres** is the system of record ([schema](postgres/schema.sql)).
- **Debezium** (on Kafka Connect) follows Postgres's logical replication
  and writes every changed row into **Kafka**.
- The **sync worker** ([`crates/stack`](../crates/stack)) reads the
  changes, reads the touched products from Postgres, and sends their
  documents to **Elasticsearch**, which serves search and facet counts.
- **Redis** caches product pages, category listings and related blocks
  for the app.

Every setting and its source: [SETTINGS.md](SETTINGS.md).

## Running it

Needs Docker with Compose v2 (about 6 GB of memory for the containers)
and `curl`.

```sh
./run.sh up        # build the worker, start everything, wait until healthy
./run.sh load      # the benchmark catalog (10,000 products) into Postgres,
                   # then wait until Elasticsearch holds every product
./run.sh status    # containers, connector state, documents indexed
./run.sh down      # stop and delete everything, data included
```

`EXPORT="--products 50000" ./run.sh load` loads a bigger catalog;
`./run.sh load FILE` loads a catalog file of your own (format:
[`crates/stack/src/file.rs`](../crates/stack/src/file.rs)).

Ports, on localhost only: Postgres 5432 (user, password and database
`stack`), Redis 6379, Elasticsearch 9200, Kafka Connect 8083.

## The catalog file

Both systems are loaded from the same file, one JSON object per line:
the attributes, then the categories, then each product with its
variants, stock, categories and related products. `./run.sh export`
writes the benchmark catalog; the same flags give the same file.

## Measuring it

The storefront backend on top of the stack is
[`crates/stack/src/app.rs`](../crates/stack/src/app.rs). The probe reads
and writes through it:

```sh
cargo build --release -p compare
../target/release/compare export > probe.jsonl      # the probe's catalog
./run.sh load probe.jsonl                           # on a fresh stack
../target/release/compare probe --target stack --policy median   # or tuned
```

Every run needs a freshly loaded stack (`./run.sh down`, `up`, `load`),
because a run changes prices. To check that the engine and the stack give
the same answers, load the benchmark catalog into both and run
`compare agree --tenant T FILE`.

## Over HTTP

`stack serve` puts the same backend behind a small HTTP server
([`crates/stack/src/serve.rs`](../crates/stack/src/serve.rs)), on
127.0.0.1:8090 by default. The side-by-side page of the
[demo store](../apps/demo-store#side-by-side) calls it:

```sh
../target/release/stack serve --policy tuned     # or median; --ttl SECONDS
curl localhost:8090/products/camiseta-basica
```
