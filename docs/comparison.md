# commerce-db against the typical stack

commerce-db claims one thing: **when a price, stock or availability
changes, every read surface shows it by the time the write is
acknowledged.** That covers the product page, the category listings,
the related blocks, the facet counts and search. There is no sync
pipeline to run.

This page checks that claim against the stack a shop would build
instead. It also shows where this engine loses: the losses are in the
same table as the wins. Every row links to its full table in
[benchmarks.md](benchmarks.md#against-the-typical-stack). The reasoning
behind each choice is in [design §17](design.md#17-benchmark-honesty).

![One price change sent to commerce-db and to the typical stack: every engine surface shows it at the first read; the stack's search and facets about a second later](images/side-by-side.gif)

*The [side-by-side demo](../apps/demo-store#side-by-side): one price
change sent to both systems. It is a showcase, not a measurement. The
numbers below are the measurements.*

## The short answer

Measured on one Linux machine, an AWS `c7g.4xlarge`. The engine's
numbers are v0.7.0's (commit `b9b6615`, 2026-12-11), except search and the
cold listings and related blocks, which are from the runs of
[#148](benchmarks.md#cursor-by-segment-2026-12-14-148) on `a956951`
(2026-12-14). The stack's were
measured for v0.6.0 (2026-12-09 and 2026-12-10), on another instance
of the same type, and were not measured again: nothing on its side
changed. Search quality does not depend on the machine. Where three
runs were made, the range shows the lowest and highest result.

| | commerce-db | the typical stack (tuned) | better |
|---|---|---|---|
| **Freshness** ([full table](benchmarks.md#write-to-visible-2026-12-08-121)) | | | |
| a price change on the page, listing and related block, p99 | 5.5–6.6 ms | 7.1–8.4 ms | about even |
| a price change in search and facet counts, p99 | 5.7–6.8 ms | **1.88–1.90 s** | commerce-db |
| reads that showed an old price after the acknowledgement | **0** | 35 % (median policy: 46 %) | commerce-db |
| listings with the median policy, p50 | — | **156 s** (TTL 300 s) | commerce-db |
| **When a part crashes** ([full table](benchmarks.md#when-things-break-2026-12-09-122)) | | | |
| until every write of the failure window shows everywhere | 0.38–0.41 s (process killed) | 15–17 s (Postgres killed), 50 s (sync worker killed for 30 s) | commerce-db |
| acknowledged writes lost | 0 | 0 | even |
| **Running it** ([full table](benchmarks.md#what-there-is-to-run-2026-12-09-125)) | | | |
| parts to run | 1 | 6 | commerce-db |
| memory under load | 85–86 MiB | 4.0–4.4 GiB | commerce-db |
| CPU per 1,000 reads | 395–398 ms | 619–628 ms | commerce-db |
| CPU at rest | 0 | 0.6–0.7 of a core | commerce-db |
| lines of code written only so copies agree | 0 | 549 | commerce-db |
| **Speed** ([full table](benchmarks.md#read-speed-and-write-cost-2026-12-09-123), [v0.7.0's](benchmarks.md#search-and-facet-counts-2026-12-10-139)) | | | |
| a cached page, one client | 0.19 ms | **0.06 ms** | the stack |
| cached reads under load, a second | 40k–50k | **280k–397k** | the stack |
| a page nothing is cached for, one client | **0.27–0.29 ms** | 0.47–0.49 ms | commerce-db |
| a listing nothing is cached for, under load, a second | **9.4k–9.6k** (64) | 10.0k–11.6k (64) | the stack, by about 5–25 % |
| a related block nothing is cached for, under load, a second | **36.3k–36.8k** (256) | 15.1k–16.8k (256) | commerce-db, by more than 2× |
| searches under load, a second | 2.9k | **3.4k–3.5k** | the stack, by about 1.2× |
| facet counts under load, a second | 8.7k | 8.8k–9.0k | about even |
| price changes, one client | 3.4 ms | **2.2 ms** | the stack |
| price changes under load, a second | 3.3k–3.6k | 3.9k | the stack, by 9–17 % |
| a sale-like peak (500 changes a second), acknowledgement p50 | 6.2–6.3 ms | 6.0–6.1 ms | about even |
| **Search quality** ([full table](benchmarks.md#search-quality-2026-12-09-124)) | | | |
| NDCG@10 on 2,000 judged queries (Amazon ESCI) | 0.477 | **0.620** | the stack |
| recall@100 | 0.46 | **0.84** | the stack |

In short:

- **Freshness is what the design is for, and it holds.** commerce-db
  never served an old price after an acknowledgement, on any surface,
  in any run. The tuned stack is as fresh where its backend deletes
  cached answers: pages, listings and related blocks. Its search and
  facets are always about a second behind, because they wait for the
  pipeline. A crash makes it worse: 15–17 s after Postgres restarts,
  50 s after the sync worker does.
- **It is cheaper to run.** One process and about 50 times less memory.
  No code keeps copies in agreement, because there are no copies.
- **It is slower at raw speed.** Redis serves a cached page faster,
  Elasticsearch searches twice as fast, and Postgres takes a single
  write faster and a little more of them under load. Facet counts and
  a sale-like peak are about even.
- **Its search ranks worse.** Half the gap is queries that find nothing,
  because every word must match. The other half is ranking. The first
  thing to add is a fallback for queries that find nothing, not BM25
  ([design §17](design.md#search-quality)).

## How it was measured

**The typical stack** is the one from [design §3](design.md#3-the-problem),
in [`stack/`](../stack). It runs:

- Postgres 18 as the system of record;
- Redis 8 as a cache-aside with a 300 s TTL;
- Debezium 3 and Kafka 4 for change data capture;
- a sync worker that keeps Elasticsearch 9 following Postgres.

Everything is pinned by digest. Every setting that is not a default is
listed with its source in [`stack/SETTINGS.md`](../stack/SETTINGS.md).
The stack's storefront backend (`crates/stack/src/app.rs`) writes to
Postgres and deletes cached answers in one of two ways:

- **median** deletes only the product's page, as most shops do;
- **tuned** also deletes every listing and related block that shows the
  product.

**The same questions on both sides.** Both systems load the same catalog
file: 10,000 products, 20,884 variants and 300 categories.
`compare agree` checks that they give the same answers before anything
is timed.

**The probe** writes price changes and watches every surface on both
systems with the same rules. A read that begins after an
acknowledgement and shows an older price counts as stale. Each figure
is a distribution (p50, p99, max), not a mean. Each table is three runs
on freshly loaded systems.

**Where the setup favours the stack:**

- The stack's backend runs inside the benchmark's own process, so it
  never pays the hop from a storefront to a backend. The engine always
  pays one (gRPC).
- Writing the probe turned up three bugs that could only hurt the stack:
  - a look taken before the acknowledgement;
  - caches that expired in step;
  - a search filter that hid writes an index held.

  All three were fixed before publishing
  ([design §17](design.md#write-to-visible-against-the-stack)).

**The machine.** One AWS `c7g.4xlarge`: 16 Graviton3 cores, 32 GB and a
100 GB EBS gp3 disk, which is the kind of network disk a production
database runs on. Both systems run in containers on cores 0–7. The
clients run on cores 8–15. The raw reports are in
[`results/m6/linux/`](results/m6/linux/).

## Run it yourself

From a clean checkout of a tagged release, with the AWS CLI logged in:

```sh
crates/compare/linux/aws.sh   # creates the machine, runs everything, deletes it
```

The script takes about four and a half hours and costs about US$3. Any
Linux machine with 16 cores can run `setup.sh` and then `runs.sh`
directly ([the machine](benchmarks.md#the-machine-2026-12-10-126)).
To see the difference on a laptop in a minute, use
`apps/demo-store/side-by-side.sh`.

## Tell us where it is unfair

A comparison written by one side is always suspect. If you run Postgres,
Redis, Debezium, Kafka or Elasticsearch in production and would set
something up differently, please say so in an issue labelled
[`fairness`](https://github.com/andrevnobre/commerce-db/issues?q=label%3Afairness).
The most useful form is "I'd set X to Y, because Z". Every suggestion
will be measured again and published, even when it makes this engine
look worse.

## Since first published

This page was first published with
[v0.6.0](https://github.com/andrevnobre/commerce-db/blob/v0.6.0/docs/comparison.md)
on 2026-12-10. Two of the losses it showed were opened as issues and
fixed in v0.7.0, then measured again on the same kind of machine:

- **Writes to one tenant** ([#136](https://github.com/andrevnobre/commerce-db/issues/136)).
  They stopped at about 350 a second, because each held the tenant's
  lock through the disk sync, and at a sale-like peak the engine fell
  14 s behind. Now writes that follow each other share a sync: 3.3k–3.6k
  a second, and the peak is acknowledged in about 6 ms
  ([One tenant's write ceiling](benchmarks.md#one-tenants-write-ceiling-2026-12-10-136)).
- **Search and facet counts** ([#139](https://github.com/andrevnobre/commerce-db/issues/139)).
  They were limited by the CPU per request, not by the block cache's
  locks. Finer price bands and lighter cards took facet counts from
  1.4k to 8.7k a second, and search from 1.6k to 1.8k
  ([Search and facet counts](benchmarks.md#search-and-facet-counts-2026-12-10-139)).

- **Search and cold reads under load**
  ([#148](https://github.com/andrevnobre/commerce-db/issues/148)). A cursor
  that decodes one restart segment of a block, not the whole block, took
  search from 1.8k to 2.9k a second, and cold listings from 3.9k to 9.4k
  at 64 clients, and cold related blocks past the stack's on the same
  machine ([Cursor by segment](benchmarks.md#cursor-by-segment-2026-12-14-148)).
  The stack still searches faster, by about 1.2×. Warm reads did not move.

The write row is v0.7.0's. A rerun of writes on two more instances
reproduced a rise of 1.5–1.7× at 64 and 256 clients. The cause is the
tenant's write lock, which the shorter reads shorten ([the
explanation](benchmarks.md#cursor-by-segment-2026-12-14-148)). The row stays
as measured, since the stack was not measured again on the same runs.
