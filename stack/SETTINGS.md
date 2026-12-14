# Settings of the typical stack, and where each comes from

The comparison benchmark measures this engine against the stack of
[design §3](../docs/design.md#3-the-problem), "assembled with defaults and
reasonable tuning" ([§17](../docs/design.md#17-benchmark-honesty)). This
file is what makes that claim checkable: **every setting that is not the
product's default is listed here with its source**, which is one of:

- **docs** — the product's own documentation advises it (linked);
- **reason** — one written sentence says why.

Anything not listed is the default of the pinned version. A setting
found in `compose.yaml`, `redis/redis.conf`, `debezium/postgres.json` or
the index mapping and missing here is a bug: please open an issue.

If you run this stack in production and think a setting makes it slower
or staler than yours, that is exactly what we want to hear.

## Versions

Latest stable release of each on 2026-12-08, pinned by digest in
`compose.yaml`.

| Part | Version |
|---|---|
| Postgres | 18.7 (19.0 exists; most teams wait for a major's first minor release before upgrading) |
| Redis | 8.12.1 |
| Elasticsearch | 9.6.0 |
| Kafka | 4.4.0, one node, KRaft (no ZooKeeper) |
| Debezium (Kafka Connect) | 3.7.1.Final (quay.io pushes this tag again and deletes the image it replaces, so a pinned digest stops resolving: pinned again on 2026-12-09, 2026-12-10 and 2026-12-14, same version each time) |

## Postgres

| Setting | Value | Source |
|---|---|---|
| `wal_level` | `logical` | docs — required by Debezium's Postgres connector ([Debezium: setting up Postgres](https://debezium.io/documentation/reference/stable/connectors/postgresql.html#setting-up-postgresql)) |
| `shared_buffers` | `1GB` | docs — "a reasonable starting value … is 25% of the memory" ([Postgres: resource consumption](https://www.postgresql.org/docs/18/runtime-config-resource.html#GUC-SHARED-BUFFERS)), of the 4 GB this stack budgets for Postgres |
| `effective_cache_size` | `3GB` | docs — the memory the planner may assume for caching ([Postgres: query planning](https://www.postgresql.org/docs/18/runtime-config-query.html#GUC-EFFECTIVE-CACHE-SIZE)); the rest of the same 4 GB |
| `shm_size` (container) | `1g` | docs — Docker's 64 MB `/dev/shm` is too small for shared memory; the image's documentation says to raise it ([postgres image](https://hub.docker.com/_/postgres)) |
| `synchronous_commit`, `fsync` | default (`on`) | reason — a commit is durable before "ok", the same durability as this engine's synced writes |

## Redis

| Setting | Value | Source |
|---|---|---|
| `maxmemory` | `1gb` | reason — far more than the benchmark catalog's pages need, so nothing is evicted by memory pressure during a run |
| `maxmemory-policy` | `allkeys-lru` | docs — the policy advised for a cache ([Redis: key eviction](https://redis.io/docs/latest/develop/reference/eviction/)) |
| `save ""`, `appendonly no` | no persistence | reason — a cache; Postgres holds the truth, and persistence would only add disk work |
| `bind`, `protected-mode` | open on the container network | reason — the port is published on localhost only |

TTLs are set per key by the app, not here; they belong to #120.

## Elasticsearch

| Setting | Value | Source |
|---|---|---|
| `discovery.type` | `single-node` | docs — for one node ([Elasticsearch: install with Docker](https://www.elastic.co/docs/deploy-manage/deploy/self-managed/install-elasticsearch-docker-basic)) |
| `xpack.security.enabled` | `false` | reason — neither system in the comparison uses TLS or authentication on the benchmark's private network; TLS would add cost to one side only |
| container memory | 3 GB | reason — the JVM heap is then sized automatically (docs: about half the container's memory, [heap size](https://www.elastic.co/docs/reference/elasticsearch/jvm-settings#set-jvm-heap-size)) |
| `number_of_replicas` | `0` | reason — one node cannot hold a replica; the default (1) leaves the index yellow and changes nothing else |
| `refresh_interval` | default (`1s`) | — a new document is searchable at the next refresh, so about 1 s is the floor of search staleness. Lowering it is a common tuning question; Elastic advises against going below the default under indexing load ([tune for indexing speed](https://www.elastic.co/docs/deploy-manage/production-guidance/optimize-performance/indexing-speed)) |
| `index.search.idle.after` | default (`30s`) | — an index with no search for 30 s stops refreshing until the next search, which then waits for one. The benchmark searches continuously, so it does not apply; noted because a quiet test would see it |
| mapping `dynamic` | `strict` | reason — a field the worker did not mean to send is an error, not a new field |
| text analyzer | default (`standard`) | — the catalog mixes Portuguese and English. #124 measures search quality on its own indexes, built from the same catalog file with `standard` and with `english` (`compare quality --load`), and asks them with every word and with any word |
| `variants` | `nested` | reason — a product must count under a filter only if *one* variant passes all of it (size M *and* under 100), as this engine counts; plain arrays would mix one variant's size with another's price |

## Kafka

| Setting | Value | Source |
|---|---|---|
| KRaft, node 1 as broker and controller | (several `KAFKA_*` variables) | docs — the single-node example of the Apache Kafka image ([apache/kafka](https://hub.docker.com/r/apache/kafka)) |
| replication factors and min ISR | `1` | reason — one broker cannot hold more copies |
| `group.initial.rebalance.delay.ms` | `0` | reason — a consumer starting alone need not wait 3 s for others; it changes start-up only, not a running pipeline |
| `log.dirs` | `/var/lib/kafka/data` | reason — the image's default is `/tmp/kraft-combined-logs`, inside the container, so the volume mounted for Kafka's data held nothing and the topics were lost whenever the container was recreated. Found by #125, measuring disk; the runs before it kept Kafka's log in the container's own filesystem |

Producer batching (`linger.ms`, Kafka 4's default 5 ms) and every other
broker setting are defaults.

## Kafka Connect and Debezium

| Setting | Value | Source |
|---|---|---|
| storage topics' replication factor | `1` | reason — one broker |
| `plugin.name` | `pgoutput` | docs — the logical decoding plugin built into Postgres ([Debezium](https://debezium.io/documentation/reference/stable/connectors/postgresql.html#postgresql-output-plugin)) |
| `publication.autocreate.mode` | `filtered` | docs — a publication of only the included tables |
| `table.include.list` | products, variants, product_categories, categories | reason — the tables a search document is built from; `related` and `attributes` are not in it |
| `snapshot.mode` | default (`initial`) | — the first start sends every existing row, which is how the index is first filled |
| converters | JSON, `schemas.enable=false` | reason — the worker reads plain JSON; the schema in every message would only make it bigger |

`poll.interval.ms`, `max.batch.size` and the rest are defaults. One of
them shows in #122: after a retriable error, such as Postgres
restarting, Debezium waits 10 s before it restarts its task
(`retriable.restart.connector.wait.ms`; the wait is visible in Connect's
log as "Awaiting end of restart backoff period").

## The sync worker (`crates/stack`)

The glue code: our own, as every team's is.

| Setting | Value | Source |
|---|---|---|
| batch | the first event plus every event already received, at most 1,000 | reason — no waiting of its own: its latency is the parts around it |
| reading products | the current rows from Postgres, for every product an event touched | reason — the common pattern: events say *what* changed, the database what it *is*; order and repeats stop mattering |
| `enable.auto.commit` | `false`; commits after Elasticsearch accepts a batch | reason — at least once: a worker stopped mid-batch does it again |
| `auto.offset.reset` | `earliest` | reason — a new worker reads the snapshot from the start |
| consumer fetching | librdkafka defaults | — a fetch returns as soon as one message is there (`fetch.min.bytes` 1) |
| `session.timeout.ms` | default (45 s) | — the broker hands a killed worker's partitions to a new one only when the old one's session times out, so a worker killed and started again reads nothing until 45 s after the kill ([librdkafka configuration](https://github.com/confluentinc/librdkafka/blob/master/CONFIGURATION.md)). A clean stop leaves the group at once |

## The storefront backend (`crates/stack/src/app.rs`)

The code a shop runs on top of the parts: our own, as every team's is.
The benchmark runs it in its own process, next to the probe. That saves
the stack a network hop it would have in production.

| Setting | Value | Source |
|---|---|---|
| reads of pages, listings, related blocks | cache-aside: Redis, then Postgres, stored back with a TTL | reason — the most common caching pattern; its race (a reader storing an answer read before a write) is kept, as most backends keep it |
| search and facet counts | Elasticsearch on every request, not cached in Redis | reason — the search engine is their cache already, refreshed every second |
| TTL | 300 s | docs — Django's default cache timeout ([Django: cache arguments](https://docs.djangoproject.com/en/stable/topics/cache/#cache-arguments)); Rails, Laravel and Spring have none. #121 also runs other values |
| a price change, **median** policy | `UPDATE` the variant, then delete the product's page | reason — what most teams ship; listings and related blocks wait for their TTL |
| a price change, **tuned** policy | also delete every cached page of the product's categories, and every related block that shows it (reverse lookup on `related_shown`) | reason — what a careful team ships |
| finding the keys to delete | each cached key is remembered in a Redis set named after its owner (product, category) | reason — `KEYS`/`SCAN` by pattern is slow and discouraged ([Redis: KEYS](https://redis.io/docs/latest/commands/keys/)) |
| Postgres connections | 8, used in turn; one found closed is opened again before use | reason — enough that the probe's threads never wait for one; reopening is what a pool does after the database restarts |
| Redis connection | redis-rs's connection manager | docs — it reconnects after the server restarts ([redis-rs: ConnectionManager](https://docs.rs/redis/latest/redis/aio/struct.ConnectionManager.html)) |
| a Redis error, **median** policy | fails the request | docs — what Django does: its Redis cache raises, and django-redis ignores errors only if told to (`IGNORE_EXCEPTIONS`, off by default; [django-redis](https://github.com/jazzband/django-redis#memcached-exceptions-behavior)) |
| a Redis error, **tuned** policy | read Postgres as on a miss; skip a store or a delete that fails | docs — what Rails does: "if the Redis server is unavailable, no exceptions are raised. Cache fetches are all misses and writes are dropped" ([Rails: RedisCacheStore](https://api.rubyonrails.org/classes/ActiveSupport/Cache/RedisCacheStore.html)). With persistence on, a delete skipped this way would leave the old answer until its TTL; here Redis comes back empty |
| text search | every word must match, in any of title, description, text attributes, SKUs and enum values (`multi_match`, `cross_fields`, `operator: and`); a last word still being typed is a prefix (`bool_prefix`) | reason — the engine's rule, so that both find the same products; ranking stays Elasticsearch's own |
| facet counts | per facet, a nested aggregation over variants filtered by every *other* filter, counted back to products (`reverse_nested`) | reason — the engine's rule: a product counts if one variant has the value and passes the other filters |
| card price | the lowest price among variants in stock, or among all when none is | reason — the engine's rule |
