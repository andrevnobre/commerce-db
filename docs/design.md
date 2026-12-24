# Design

> **Status:** milestones M0 to M6 are built and released (v0.7.0);
> nothing here is for production yet. Most sections describe what is
> built, and the decisions record why. Parts still to come are named as
> such: the cart, replication, CDC ingest and phase 2
> ([roadmap](roadmap.md#later)), and the
> [open questions](#open-questions) at the end.
>
> **Intent:** two aims, held together. It is a learning project about database
> internals, and it is an open-source project meant to be used: built in
> public, with its reasoning written down, so the ideas are visible and the
> engine can earn adopters on its merits.
>
> There is no company behind it. The market framing in this document — target
> user, positioning, adoption — is nonetheless meant literally: it decides what
> gets built first and what gets refused. That discipline matters more here
> than in most projects, because the long-term aim in
> [§4](#4-scope-and-non-goals) is broad.

## 1. What this is

A specialized, open-source database engine for e-commerce workloads, written in
Rust, deployed as a standalone server, multi-tenant by design.

The long-term aim is that a commerce platform keeps all of its commerce data in
one engine, so there is nothing left to keep in sync
([§4](#4-scope-and-non-goals)).

It is not a general-purpose multi-model database. The domain specialization is
not a marketing angle — it is the mechanism that makes the core feature
(dependency-aware cache invalidation) possible at all.

## 2. Target user

The primary ICP is **e-commerce technology providers**: platform vendors,
storefront products, and agencies that operate many stores on shared
infrastructure.

Not the in-house team of a single e-commerce. That team benefits and is a
welcome user, but it does not drive design decisions.

Rationale: few adopters, high contract value, technically sophisticated enough
to evaluate a new engine on its merits, and each one brings dozens or hundreds
of stores behind it. For open-source infrastructure this is a better wedge than
many individual teams.

The consequence is structural and appears throughout this document:
**multi-tenancy is a day-1 dimension of the storage layout**, not a later
feature. See [§9](#9-multi-tenancy).

## 3. The problem

**What shoppers see.** A change to price, stock or availability takes seconds
to minutes to reach every place it appears. The product page shows the new
price while the category listing still shows the old one; search returns an
item that sold out a minute ago; a facet offers a size the product page says is
gone. Shoppers read this as the store being broken, and some of it costs money
directly — an oversold item, a price honoured at the wrong value.

**What engineers see.** The sync between systems is something to operate: lag
dashboards, reindex jobs, reconciliation scripts, alerts when the search index
falls behind, and someone on call to act on them. None of it is product work,
and all of it is permanent.

Both come from the same place. E-commerce teams do not have a database problem.
They have an *integration* problem. The typical production stack is:

- Postgres as the system of record
- Redis in front of it for read latency
- A search engine (Elasticsearch/Meilisearch/Algolia) for text search and
  catalog facets, fed by a CDC or queue pipeline
- Something ad-hoc for "bought together" / related products
- A CDN layer for global read latency
- Hand-written cache invalidation and sync jobs gluing all of it together

Each system in the list is good at its job. The staleness lives in the gaps
between them, and every gap is a pipeline someone has to run. Tuning pipelines
narrows the gaps; only removing systems closes them.

The last item is where the bugs live. When a price changes, what goes stale?

- the product page
- every category listing containing it
- every "bought together" block that references it
- price-range facet counts
- search results that rank or filter by it
- carts that already contain it

Redis cannot know this. It does not hold the relationships. The search engine
learns of the change only when the pipeline delivers it. So teams write manual
invalidation, set conservative TTLs, and ship wrong-price bugs.

For a provider running this stack across many stores, the problem multiplies:
the same fragile invalidation logic has to be correct for every tenant, and a
cache bug is a cross-customer incident.

## 4. Scope and non-goals

### The aim

The long-term aim is that a commerce platform keeps all of its **commerce
data** in this engine: catalog, prices, stock, search, cart, and eventually
checkout and orders. Every system removed from the stack is a sync pipeline
that no longer exists ([§3](#3-the-problem)).

That is broad, so it is phased, and the phases are part of the design rather
than a schedule: each must stand on its own and be worth adopting even if the
next never happens.

### Phase 1 — the read side, always fresh

Catalog, variants, attributes, categories, relationships, prices, stock and
availability, facet state, text search, and cart.

The bar for this phase: a write to price, stock or availability is visible on
every read surface — product page, listings, facets, search results, cart —
within milliseconds, with no pipeline to operate. See
[§5.1](#51-write-to-visible-latency-primary).

### Phase 2 — checkout and orders

Checkout as one atomic transaction across inventory, cart and order: reserve
the stock, create the order, clear the cart, or none of these. Today this is a
saga across several systems, with compensations for partial failures and
reconciliation jobs for the ones the compensations miss. Inside one engine it
is a transaction.

Not designed yet. It depends on the inventory work recorded as open in
[§15](#15-behaviour-under-load), and it does not start before phase 1 holds its
bar.

### Outside, permanently

These stay external, integrated through defined boundaries rather than
absorbed:

- **Payment capture.** Money moves through a payment provider. In phase 2 the
  engine may hold an order's payment *state*; it does not move money.
- **Auth and identity.** Served by the identity provider the platform already
  runs.
- **Analytics and reporting.** No ad-hoc queries ([§7](#7-query-interface)).
  Served by exporting to the customer's warehouse.
- **Advanced search relevance.** Text search is in scope
  ([§14](#14-structures-above-the-storage-layer)); learned ranking,
  synonyms, typo tolerance, personalisation and semantic search are a separate
  discipline. A provider that needs them keeps a search engine for that layer.
- **Billing and accounting.** ERP territory.

### Non-goals

Refusing scope is what separates this from the multi-model graveyard
(ArangoDB, OrientDB, FaunaDB), and a broad aim makes the refusals more
important, not less:

- **Not** a general-purpose database. Commerce data only, through commerce
  primitives.
- **No** ad-hoc queries. Every read goes through a registered shape
  ([§7](#7-query-interface)).
- **No** transactional writes at the edge. Multi-master inventory decrement is
  a distributed-systems research problem, not a roadmap item.
- **Not** competing with SurrealDB on generic multi-model. If the only
  differentiator were "document + graph in one engine", this project should not
  exist. Why consolidation scoped to one domain is a different bet is argued in
  [§5.5](#55-consolidation-scoped-to-one-domain).

"The platform's database" is still not a claim we make: auth, payments and
analytics live elsewhere. "The platform's commerce database" is the claim, and
phase 1 has to earn it.

## 5. Positioning

Ranked by how defensible each claim is.

### 5.1 Write-to-visible latency (primary)

The headline claim, and the number the benchmark harness exists to measure
([§17](#17-benchmark-honesty)): the time from a write being acknowledged until
no read surface — product page, category listing, facet counts, search results,
cart — still returns the old value.

In the typical stack ([§3](#3-the-problem)) this is the sum of a CDC hop, a
queue, an indexer, the search engine's refresh interval and whatever TTL each
cache layer carries: seconds on a good day, minutes on a bad one, unbounded
when a pipeline stalls. Here the target is milliseconds within the tenant's
home region. Replicas in other regions add replication delay — the network
round trip, hundreds of milliseconds rather than minutes — and there is no
pipeline that can stall.

The second half of the claim matters as much as the number: there is nothing
to operate. No lag dashboard, no reindex job, no reconciliation script. The
engineering time that went into keeping systems in agreement is the cost being
removed.

Two mechanisms carry it: the invalidation closure for everything that is
materialized ([§5.2](#52-correct-invalidation-by-construction-mechanism)), and
indexes — facets and text search — updated in the write path rather than by a
downstream consumer ([§14](#14-structures-above-the-storage-layer)).

### 5.2 Correct invalidation by construction (mechanism)

An engine that owns both the data and the relationship graph can compute the
**invalidation closure** of a write and propagate it. It is not available to
any cache sitting in front of a general-purpose database, because the cache
does not know the relationships.

What makes it tractable here is the closed query surface in
[§7](#7-query-interface). Generically, this is incremental view maintenance
over arbitrary predicates — a research problem. Over a finite set of known
query shapes, it is a hand-written dependency function per shape.

### 5.3 Productivity / time to a correct integration (secondary)

The metric is not queries per second. It is how long it takes a team to get
catalog + facets + search + relations + caching correct — and how much glue
code and how many pipelines they own afterwards.

For the provider ICP the same argument scales: one correct implementation
instead of per-customer cache tuning and per-customer sync monitoring.

### 5.4 Performance (consequence, never a promise)

We will not beat a well-tuned Postgres + Redis stack on raw numbers, and
claiming otherwise dies at the first third-party benchmark.

The honest and still-valuable claim: we beat the *median* stack teams actually
run in production — the one with hand-rolled invalidation and defensive TTLs.

Write-to-visible latency ([§5.1](#51-write-to-visible-latency-primary)) is not
a throughput claim and does not contradict this. It measures how long the
system is wrong, not how fast it serves.

### 5.5 Consolidation, scoped to one domain

The aim in [§4](#4-scope-and-non-goals) — all commerce data in one engine —
sounds like the all-in-one promise that ArangoDB, OrientDB and FaunaDB made and
the market did not buy. The difference is the whole bet, so it is worth stating.

Those engines promised *arbitrary* queries across every model they carried,
which demands a planner excellent at everything; they ended up adequate at each
([§14](#14-structures-above-the-storage-layer)). This engine carries several
structures too, but every read is a registered shape
([§7](#7-query-interface)) and each shape gets its structure chosen at
registration time. Breadth of data is affordable. Breadth of query is what
kills.

The domain does the rest. Every structure added must be one that commerce read
paths need, and [§4](#4-scope-and-non-goals) lists what stays outside.

### 5.6 Rejected framings

- **"All-in-one", unqualified** — the exact promise of ArangoDB, OrientDB, and
  FaunaDB. The market has heard it and did not buy. The claim here is narrower
  ([§5.5](#55-consolidation-scoped-to-one-domain)) and should never be
  shortened to this.
- **"Faster than Postgres"** — unwinnable as a headline, and it invites the one
  comparison we lose.

## 6. Data model

Domain primitives the engine understands natively, rather than generic
document/graph types the user must assemble.

Every primitive below is tenant-scoped.

### Product

Semi-flexible document:

- fixed fields: `id`, `sku`, `status`
- `attributes`: typed map (color, size, material) — natively indexed, because
  faceting is a first-class query, not an afterthought
- `variants[]`: each references the parent and overrides attributes, price, and
  stock

### Category

Hierarchical node with a materialized path (ltree-style), **not** generic graph
traversal. Breadcrumbs and facet rollups are the hot path and a materialized
path serves them faster than a general traversal.

### Edge

Generic structure, but with types the engine understands semantically:

| Type         | Semantics known to the engine                     |
|--------------|---------------------------------------------------|
| `VARIANT_OF` | structural; participates in invalidation closure  |
| `IN_CATEGORY`| structural; drives facet rollups                  |
| `RELATED_TO` | editorial; invalidates referencing blocks         |
| `BOUGHT_WITH`| weighted counter; increment-only, write-heavy     |

Knowing that `BOUGHT_WITH` is an incrementing counter lets the engine optimize
it as such. A generic graph database cannot make that assumption.

`VARIANT_OF` is the one type not stored as an edge: a variant's keys sit under
its product's, so the layout itself is the edge
([§14](#the-catalog-data-model)).

Edges never cross tenants.

### A note on `BOUGHT_WITH` volume

It is the clearest illustration of typed edge semantics, and it is used as the
example throughout this document for that reason. It is **not** a high-volume
write path, and no storage decision should rest on it.

The arithmetic: an order with 5 items yields 10 pairs. A store at 10k
orders/day produces roughly one increment per second. A provider with a
thousand such stores lands around 1,200 writes/second — real work, but not
enough to force any engine decision.

Real recommendation systems also tend to compute co-occurrence in a nightly
batch, in which case this is not an online write path at all. Real-time
co-occurrence demos well and does not measurably improve recommendation
quality, so batch loading is the likely default.

### Per-field consistency levels

Product description and images may be arbitrarily stale. Price and stock have
financial and legal consequences when wrong.

The schema declares this per field, and the engine honors it across the entire
replication mesh. No general-purpose database exposes this.

## 7. Query interface

### The reasoning

Maintaining a cached read correctly under arbitrary writes is incremental view
maintenance. Over a general query language this is genuinely hard — it was
Noria's thesis (now ReadySet) and it is Materialize's entire product. Either
you evaluate arbitrary predicates against each write, or you approximate
coarsely and invalidate far too much, which is the conservative-TTL behaviour
this project exists to replace.

A finite, known set of query *shapes* removes the problem instead of solving
it. Each shape carries a hand-written dependency function: exact, cheap, no
research required.

So the restricted query surface is not the price paid for specialization. It is
what makes the headline feature possible.

The precedent is good company: Firestore restricted its query language
specifically to support real-time listeners; DynamoDB requires access patterns
to be known up front; Noria required the query set ahead of time to build its
dataflow graph. Same trade-off, all three adopted at scale.

### Closed at request time, open at deploy time

Requests name a **registered shape** plus parameters. There is no path to send
an arbitrary query.

Providers register their own shapes ahead of time. Registration compiles the
shape, builds the indexes it needs, and derives its dependency function.

Registration has a validate-only mode with no side effects: it returns what
registering would do — the dependency set, the indexes it would build, and an
estimate of their size — or the rejection, and registers nothing. Registering
for real has a cost the whole tenant pays; seeing that cost should be free.
Validating and registering are separate permissions
([§7](#applications-authenticate-as-services)).

Built-in shapes cover the obvious commerce paths so that day-1 usage requires
no registration: `get_product`, `list_category_page`, `facet_counts`,
`search_products`, `related_block`, `get_cart`.

### The registration DSL

SQL-flavoured, because the audience reads SQL and a structured-config-only
surface reads as "not a real database" to the technical public this targets.

```sql
DEFINE SHAPE list_category_page (category_id, page, filters) AS
  SELECT product.id, product.title, product.price, product.media[0]
  FROM product
  WHERE product IN CATEGORY $category_id
    AND product MATCHES $filters
  ORDER BY product.rank
  PAGE $page SIZE 24;

DEFINE SHAPE related_block (product_id, limit) AS
  TRAVERSE BOUGHT_WITH FROM $product_id
  ORDER BY edge.weight DESC
  LIMIT $limit;
```

Domain verbs (`IN CATEGORY`, `TRAVERSE`, `MATCHES`) rather than joins, because
the engine must recognize the access pattern to derive dependencies from it.

The grammar, as the parser reads it (#101). Keywords are case-insensitive;
names are case-sensitive; `[ ]` is optional, `{ }` repeats, `|` is a
choice:

```
shape      = 'DEFINE' 'SHAPE' name '(' [ name { ',' name } ] ')'
             [ 'DESCRIPTION' string ] 'AS' body [ ';' ] ;
body       = select | traverse ;
select     = 'SELECT' fields 'FROM' name
             [ 'WHERE' condition { 'AND' condition } ]
             [ 'ORDER' 'BY' order { ',' order } ] [ size ] ;
traverse   = 'TRAVERSE' name 'FROM' value
             [ 'ORDER' 'BY' order { ',' order } ] [ size ] ;
fields     = '*' | path { ',' path } ;
condition  = name 'IN' 'CATEGORY' [ 'TREE' ] value
           | name 'MATCHES' 'TEXT' value
           | name 'MATCHES' value
           | path '=' value
           | path 'IN' ( '(' value { ',' value } ')' | parameter )
           | path 'BETWEEN' value 'AND' value
           | 'PURCHASABLE'
           | '(' condition { 'AND' condition } ')' ;
order      = ( path | name ) [ 'ASC' | 'DESC' ] ;
size       = 'LIMIT' value | 'PAGE' value 'SIZE' value ;
path       = name { '.' name } [ '[' value ']' ] ;
value      = parameter | string | number | 'TRUE' | 'FALSE' ;
parameter  = '$' name ;
string     = "'" { any character, '' for a quote } "'" ;
number     = [ '-' ] digit { digit } [ '.' digit { digit } ] ;
```

Comments run from `--` to the end of the line. What a shape may *mean* —
which entities, fields, orders and sizes, and which parameters take which
types — is the checker's, not the grammar's
([§14](#the-shape-language)).

### Managing the SQL-familiarity risk

The cost of SQL flavour is that it implies full SQL support, and every
unsupported construct then reads as a bug rather than a design boundary. Two
mitigations, both load-bearing:

1. **`DEFINE SHAPE` framing.** The statement is visibly a declaration, not a
   query. Nothing in the surface suggests an interactive SQL session exists.
2. **Rejection messages are a documented feature.** When a shape cannot be
   maintained incrementally, the error names the offending construct, explains
   why its dependency set is unbounded, and points at the supported
   alternative.

The second is the real mitigation and deserves genuine engineering effort. It
is also a capability no relational database offers: SQL accepts any query and
lets you discover the performance problem in production. Here the engine tells
you at deploy time that an access pattern cannot be cached correctly.

### What gets rejected

Shapes whose dependency set cannot be bounded: unbounded traversal, arbitrary
joins across unrelated entities, correlated subqueries, aggregation without a
bounding scope.

### Shapes are validated per tenant schema

A shape referencing `vintage` is valid for a wine store and rejected for a shoe
store. Providers register shapes per store type, validated against the tenant's
attribute schema ([§9](#9-multi-tenancy)).

### Introspection

The engine exposes, per tenant:

- **the shape catalogue**: names, parameters, types, and a description stated
  at registration of what each shape is for. Names and types say how to call a
  shape, not when to.
- **the attribute schema** ([§9](#9-multi-tenancy)): which attributes the
  tenant's products carry, their types, and their value domains where those are
  enumerable. Without it, a caller can see that `list_category_page` takes
  filters but not which filters exist.

Needed for typed client generation and for anything exploring the surface
without prior knowledge of it.

### A property worth noticing: this surface suits generated callers

Not a feature, and nothing here is built for it — but the consequence is real
enough to record.

A caller that does not already know the schema cannot go far wrong here. It can
only invoke registered shapes with typed parameters; there is no free-form
expression surface in which to produce something syntactically valid and
semantically wrong. That failure mode — plausible query, wrong answer, no
error — is the standard hazard of generating SQL against an unfamiliar schema,
and this design removes the room for it rather than mitigating it.

The registration path has the same property in stronger form. A generator
proposing a new shape meets a validator that either accepts it or explains why
its dependency set is unbounded ([§7](#7-query-interface), rejection
messages). That is a correction loop rather than a guess.

Two things follow, and both are boundaries rather than plans:

1. **No bespoke language for machine callers.** The instinct inverts the
   incentive: a novel DSL is, by construction, one nothing has seen before,
   which makes it worse to generate than SQL. Structured, typed invocation
   against a published catalogue is the shape that already works. We have that.
2. **No agent-specific features.** Introspection, explanatory errors, and
   idempotent writes are ordinary API rigour, and they are on the list because
   they are correct, not because of who or what is calling. The same holds for
   schema introspection, shape descriptions and validate-only registration
   above: a developer new to a tenant needs each of them as much as a
   generator does.

Two consequences are worth stating, because they are where a machine caller
differs in practice.

**Permissions, not features.** What separates an agent from a developer is
how far its actions should reach unreviewed. The roles in
[§7](#applications-authenticate-as-services) already express this: an agent
exploring production holds read and validate, never register; a shape it
proposes is promoted by a person or a pipeline. Nothing new is built for it.

**MCP lives outside the engine.** The protocol agents use to discover tools
today is not something the engine speaks. A thin adapter reads introspection
and exposes each shape as a tool, generated rather than hand-written, and runs
as a separate process with its own credential. It stays optional and out of
the core, so the engine never depends on how agents happen to connect this
year.

### Wire protocol

gRPC with typed request/response. The ICP integrates from code, not from a
human at a REPL, so a typed surface is more productive than a textual one at
request time. That code is a client library per language, built on the
generated code ([§14](#client-libraries)).

**Streaming is designed into the protocol from the start, implemented in v2.**
Because the engine already computes the invalidation closure, it can push
invalidations rather than wait to be asked — which is what a provider needs to
drive their own CDN and cache tier. The implementation is deferred; the
protocol shape is not, because retrofitting streaming later is painful.

### How applications connect

Shapes cover reads. An application also writes, loads catalogs in bulk,
authenticates, and — when something goes wrong — needs to look inside. Each of
those is part of the surface, and each is as closed as the read path.

The browser never talks to the engine. The callers are the provider's
services:

| Caller | Does | Through |
|---|---|---|
| Storefront backend | reads product, listings, facets, search, cart | registered shapes |
| Back office / admin | individual writes: price, stock, product edits | typed writes |
| ERP or catalog sync | bulk loads, store onboarding, nightly re-syncs | bulk import |
| CDN or cache tier | receives invalidations | the stream, [wire protocol](#wire-protocol) |
| Operator | inspects a tenant's data when debugging | inspection API |

#### Writes are typed domain operations

Writes are named operations on commerce primitives — `set_price`,
`adjust_stock`, `set_availability`, `upsert_product`, `link`, `unlink` — not
generic document upserts.

The reason is the invalidation closure. A typed write states exactly what
changed; a generic upsert makes the engine diff the old and new document to
find out, on every write, before it can compute anything. Typed writes also
carry the per-field consistency levels of [§6](#6-data-model) without
inspection: `set_price` is a strict field by definition.

Stock is written as a delta (`adjust_stock(-1)`), not as an absolute value,
because concurrent decrements must compose and the inventory work in
[§15](#15-behaviour-under-load) depends on it.

Three properties hold for every write request:

- **Atomic batches.** A request may carry several writes; they apply together
  or not at all. A batch never spans tenants.
- **Idempotent.** Each request carries an idempotency key; a retry with the
  same key returns the original outcome instead of applying twice.
- **Acknowledged after the closure.** The ack is sent once every affected
  shape reflects the write ([§8](#8-consistency-architecture)), and it returns
  a version the client can present later for read-your-writes
  ([§10](#10-deployment-topology)).

#### Bulk import is a separate path

Onboarding a store with millions of products cannot be millions of single
writes, each computing its own closure. Bulk import is a streaming RPC per
tenant: records arrive in chunks, are written as large batches, and the
closure is computed per chunk rather than per record.

A full re-sync is the harder case, because most of the dump is usually
unchanged. Either way it is the write burst [§13](#13-storage-engine) cites
as the case for an LSM, and the trigger for the write stalls in
[§15](#15-behaviour-under-load). #70 built it (`Writes.Import`,
`Catalog::import_chunk`, `Store.Import` in Go, `store.import` in
TypeScript). Five decisions:

1. **A chunk is a request.** The client streams an `ImportStart`, then
   chunks of operations, then an `ImportFinish`; the server applies each
   chunk as one request — one atomic batch, one closure — and answers it
   with an Ack once it is durable and every answer it changed is dropped,
   with the version that reads it back. Nothing about freshness is new:
   it is what a request already promised. A chunk's idempotency key is the
   import's id and the chunk's number, so a broken import is sent again
   from the start and the chunks already applied replay for free; the
   SDKs do that themselves on `UNAVAILABLE`. A stream that ends without
   its finish is abandoned: what it applied stays.
2. **Chunks at bulk priority, and the tenant lock typed writes first.**
   Chunks go to the storage as `Priority::Bulk` ([§13](#backpressure)).
   That was not enough: the write-to-visible probe, run beside an import
   of 30,000 products, saw storefront writes' acks go from 4.85 ms at p99
   to 453 ms. A request holds its tenant's write lock while it reads,
   indexes and syncs, a chunk for some 37 ms, and every storefront write
   to the tenant queued behind every chunk — and when the storage held a
   chunk back, it held it back under that lock. Now the catalog admits a
   write against the storage's thresholds before taking the tenant lock
   (`Storage::admit`), and the lock lets typed writes go first: bulk
   writes line up behind a gate, one at a time, and the one at the front
   steps aside while a typed write waits, as the storage's own writer lock
   does. Then a storefront write waits for at most the chunk under way.
3. **100 operations per chunk by default, at most 1,000.** Measured with
   the probe beside the import, storefront ack p99 against import speed:

   | operations per chunk | storefront ack p99 | import |
   |---|---|---|
   | 200 | 86–118 ms | 2,864 products/s |
   | 100 | 40 ms | 2,571 products/s |
   | 50 | 34 ms | 2,265 products/s |
   | 20 | 28 ms | 1,483 products/s |

   100 is the knee: below it, little latency is won for much speed lost.
   The Go SDK waits for each chunk's ack before sending the next; the
   TypeScript one streams them, its transport pacing the sends.
4. **A re-sync is a diff, made by the write path for every write.** A
   write whose value is already stored — a put of the same bytes, a
   deletion of a missing key — is left out of the batch. The closure
   already compared each key with its value before, to drop no answer a
   write did not change; now the storage is spared it too. An unchanged
   catalog re-synced writes two keys per chunk, its idempotency record
   and its entry in the time index. A staged snapshot swapped in would be
   atomic for readers, but it writes everything again, changed or not,
   needs twice the space during the load, loses or must replay the
   storefront writes made while it loads, and needs an indirection from
   tenant to space.
5. **Missing products are kept, unless the import says replace — and
   proves it saw everything.** In `IMPORT_MODE_MERGE`, the default,
   products the import does not mention stay. In `IMPORT_MODE_REPLACE`
   they are deleted when it finishes, but only if `ImportFinish.products`,
   counted by the client — the SDKs count the distinct products they
   send — is how many distinct products the import upserted: a dump cut
   short fails the check and deletes nothing. The server keeps one bit per
   product id seen, since ids are small and dense: 625 KB for five
   million products. The deletions go in batches of 100 at bulk priority,
   each keyed by a hash of the products it deletes, so a finish run again
   replays them.

Checked: importing a generated catalog in chunks leaves the same keyspace,
idempotency records aside, as the same operations applied one by one; the
probe beside an import of 30,000 products saw no stale read and every
write; the benchmark reports import speed — 1,954 products/s on the LSM,
2,424 on `LogStorage`, against one request per product at a sync each —
and an unchanged re-sync at 2,266 products/s, its time spent in the
catalog's reads and one sync per chunk rather than in writes
([benchmarks](benchmarks.md#bulk-import-2026-12-06-70)). Seven bugs were
planted, and each was caught. One, leaving out some writes that did
change a value, first looked missed: the run's output was misread, and on
a second look a dozen tests failed on it. It also showed that the test
comparing an import with single writes cannot catch a bug in the write
path, since both catalogs share it, so a test now checks the rule itself
on keys of every length.

#### Tenants are named per request

The proposed form: every request names its tenant, and the engine routes it.
A provider's backend serves many stores from one process; a connection per
tenant would mean thousands of connection pools in that process for no
benefit. Routing stays inside the engine, so the indirection
[§12](#12-control-plane) requires holds.

#### Applications authenticate as services

User identity stays outside ([§4](#4-scope-and-non-goals)). The engine still
has to know which of the provider's services is calling and what it may do.
Each service holds a credential scoped to a set of tenants and to roles: read
shapes, write, bulk import, validate shapes, register shapes, inspect. A
storefront backend cannot write; an ERP connector cannot inspect. The
credentials are bearer tokens ([§14](#credentials-and-roles)).

#### Inspection replaces the ad-hoc query

With no ad-hoc queries, debugging production needs another way in. An
inspection API, read-only, audited, and behind its own role:

- read a record raw, by key or by commerce id
- list a tenant's keys in a range
- explain a shape result: which records and edges it was built from
- show the invalidation closure of a recent write
- report write-to-visible latency per tenant
  ([§5.1](#51-write-to-visible-latency-primary))

It is a closed set of operations like everything else here — a set of
questions an operator needs answered, not a query language through the back
door.

## 8. Consistency architecture

E-commerce data has an asymmetry that largely dictates the design:

### Catalog plane

Products, variants, attributes, categories, relationship edges, facet counts,
search indexes.

Read constantly, written rarely. Most of it tolerates staleness — a
description, an image. Price, stock and availability do not: they carry the
freshness bar of [§5.1](#51-write-to-visible-latency-primary), through the
per-field levels in [§6](#6-data-model).
→ globally replicated, read-local, eventually consistent across regions;
within a tenant's home region, the strict fields are visible on every read
surface once the write is acknowledged.

### Transaction plane

Inventory and reservations, and in phase 2 orders as well — checkout is the
transaction that spans all three ([§4](#4-scope-and-non-goals)).

Written under contention; staleness causes oversell.
→ single region or Raft, writes go to the leader, no exceptions.

### Cart (the interesting middle)

A cart is naturally sticky to one user. It lives at the edge with session
affinity and lazy sync, and is **promoted** to a strong transaction at
checkout.

This promotion is a domain primitive no general-purpose engine provides.

## 9. Multi-tenancy

Driven by the provider ICP in [§2](#2-target-user). Tenancy in the storage
layout is like the consistency boundary: implementation can be staged, but
retrofitting it is painful enough to count as irreversible.

### Isolation is structural

Tenant is a key prefix in the storage layout, not a predicate applied at query
time. A query cannot accidentally cross tenants, because cross-tenant keys are
not reachable — isolation does not depend on every code path remembering to
filter.

### Per-tenant attribute schemas

One store sells shoes (`size`, `color`, `width`); another sells wine
(`vintage`, `region`, `varietal`). The typed attribute map is therefore
**defined per tenant**, and secondary indexes are built per tenant schema.

This is a real constraint on the design and worth getting right early: a single
global attribute schema would make the engine unusable for the primary ICP.

### Invalidation closure is tenant-bounded

A useful property rather than a limitation: the closure computation never
escapes a tenant, so blast radius is capped by construction. A pathological
catalog cannot produce cross-customer invalidation storms.

### Noisy neighbor is a cache problem here

Catalog sizes skew hard — one tenant with 50 SKUs, another with 5M. If the
edge working set (see [§11](#11-edge-architecture)) is a global LRU, a large
tenant's traffic evicts a small tenant's entire hot set and destroys its
latency.

Eviction must therefore be **budgeted per tenant**, not globally ranked.
How the node does it for kept answers: [§14](#fair-memory).

### Quotas

Per-tenant limits on write rate and stored bytes. Needed less for fairness than
for the provider's own capacity planning and pricing. How they are counted and
what a tenant at its limit may still do: [§14](#quotas-1).

## 10. Deployment topology

Reads scale globally. Inventory writes deliberately do not. That asymmetry is
what [§8](#8-consistency-architecture) buys: separating the planes confines the
part that cannot be replicated to a small, well-identified piece of the data.

### Three tiers

**Home region.** Authoritative for a tenant — full catalog, the Raft group for
inventory, and the destination of every write. Each tenant has exactly one,
chosen at provisioning.

**Read regions.** Asynchronous replicas of the catalog plane. Serve reads
locally, forward writes home. This tier scales close to linearly, and there is
nothing novel in it.

**Edge locations.** Hot working set only, placed per tenant. See
[§11](#11-edge-architecture).

Inventory never leaves the home region.
[§4](#4-scope-and-non-goals) refuses multi-master decrement in writing, and that
refusal is what keeps the rest tractable. A shopper in Brazil browsing a
European store gets product pages from São Paulo, and pays one cross-Atlantic
round trip at the moment stock is committed — once per purchase, against
hundreds of page views.

### Sharding follows the key layout

Because keys are sorted and tenant-prefixed, a tenant is **already a contiguous
range of the keyspace**. Range sharding therefore yields shards aligned to
tenant boundaries with no hash function and no separate routing table, and
splitting a busy shard is choosing a split point in a sorted keyspace — the
mechanism Spanner, CockroachDB and TiKV all use.

This was not the motivation for tenant prefixing ([§9](#9-multi-tenancy) was),
and a structural decision paying off twice is a good sign about the decision.

For the provider ICP the common case is many small tenants, which this handles
directly. **The hard case is a tenant larger than a node** — a marketplace with
100M SKUs — where split points land inside a tenant's range, and per-tenant
accounting, quotas and eviction budgets then have to aggregate across shards.
Standard range-split-and-rebalance work, well understood elsewhere, and not
designed here.

### Single-node is the default configuration, not a degenerate case

The engine must run as one process on a laptop with every tier collapsed: one
binary, no control plane, no mesh. Scaling out is configuration — not a
different deployment mode, and not a different build.

A distributed system that cannot run single-node has no story for local
development, none for tests, and none for its first user. Under the
derived-store adoption path in [§16](#16-adoption-strategy) the first deployment
is one box beside a Postgres, so that has to be the default case rather than a
stripped-down one.

### Read-your-writes is the failure mode users actually notice

A merchant edits a price, reloads the storefront, and sees the old one. Eventual
consistency makes this routine, and to the person seeing it it reads as a bug
rather than as a trade-off. It is the most common complaint against
read-replica architectures generally.

The mechanism is known: the client carries a version watermark, and a replica
behind that watermark either waits or forwards to a fresher node. It is the same
shape as the configuration versioning in [§12](#12-control-plane). It is not
currently designed.

### Per-field consistency across the mesh needs a mechanism

[§6](#6-data-model) declares consistency per field and states that the engine
honors it across the entire replication mesh. Rendering one product page at an
edge location makes the consequence concrete: title and images come from the
local working set, price and stock cannot. A single render therefore fans out
across two consistency paths with different latencies, and shape compilation
([§7](#7-query-interface)) has to know which fields are which in order to emit
that.

This is the most differentiated claim in [§6](#6-data-model), and it currently
rests on an unspecified mechanism.

### Failover

Not designed. Raft covers the inventory group. Catalog replicas are
asynchronous, so promoting one accepts a window of lost writes, and how large a
window is acceptable is a policy nobody has chosen.

## 11. Edge architecture

### Working-set replication

Turso/libSQL replicate the whole database to each location. For commerce that
breaks down at marketplace scale (100M SKUs will not fit in a PoP) and wastes
capacity everywhere else, since the long tail of a catalog is barely read.

The model here: each edge location holds the **hot subset** and falls back to
the region on miss.

### Tenant-aware placement

A store's traffic is usually geographically concentrated — a Brazilian
storefront serves Brazil, a Portuguese one serves Iberia. Replicating every
tenant's working set uniformly to every PoP is mostly waste.

Placement is therefore per tenant: a tenant's hot set goes to the locations its
customers are actually in. Generic edge databases replicate uniformly and
cannot make this decision, because they do not know where a dataset's readers
are.

For the provider ICP this is also a direct cost argument, not only a latency
one.

**Placement is a reconciliation loop, not a deploy-time decision.** Desired
state is declarative (this tenant should be resident in these locations);
observed state is where the working set actually is and where reads actually
originate; a control-plane loop closes the gap continuously. See
[§12](#12-control-plane).

This matters for implementation: it rules out computing placement imperatively
at provisioning time, which would leave placement stale the moment a tenant's
traffic shifts.

### Edge-ready, not edge-deployed

v1 designs the replication log, the consistency boundaries, and the tenant key
layout — those are the irreversible decisions. v1 does **not** build the global
mesh. That part is deferrable, and it is where six months disappear before the
first user exists.

## 12. Control plane

Much of what this document already describes is control plane work without
using the name: shape registration and compilation ([§7](#7-query-interface)),
per-tenant attribute schemas and quotas ([§9](#9-multi-tenancy)), edge
placement ([§11](#11-edge-architecture)), index builds, tenant provisioning,
version rollout, backup orchestration.

None of it is on the request path. That is the definition.

This section fixes the **boundary and its rules**. It does not design the
control plane itself, which is premature. As with the edge, what is expensive
to retrofit is the split, not the implementation.

### Static stability is the binding constraint

If the control plane is unavailable, every node — and every edge location —
keeps serving reads and writes from the configuration, compiled shapes, and
working set it already holds. No new tenants, no shape registration, no
placement changes. No outage.

The design rule that follows applies from the first line of code:

> The data plane pulls configuration and persists it locally. It never resolves
> configuration synchronously on the request path.

An engine that fetches a tenant's attribute schema or a shape definition from a
central service per request has a hard availability dependency that is painful
to remove later.

### Configuration propagation must be versioned

Config reaches nodes asynchronously, which creates a failure mode worth naming:
a provider registers a shape, and for some window some nodes know it and others
do not. Requests then fail non-deterministically depending on which node
answers.

Each node therefore reports the configuration version it is running, and
clients can require a minimum version. Rollout is observable rather than
hoped-for.

### Not self-hosted, deliberately

The pattern in the literature is to run the control plane on your own product —
it removes the bootstrapping problem and makes the team feel customer pain
first.

We should not. A control plane wants strong consistency, transactional
metadata, low volume, and ad-hoc queries for operations. By
[§4](#4-scope-and-non-goals) we offer none of those: no ad-hoc queries, and an
eventually consistent catalog plane.

**The control plane runs on Postgres.** Our own non-goals disqualify our own
engine, and accepting that is the test of whether the scope discipline is real.
Forcing self-hosting here would be exactly the all-in-one mistake
([§5.6](#56-rejected-framings)).

### Blast radius, deferred — with one decision taken now

Tenant prefixing isolates *data*, not *failures*. Cell-based isolation, where
groups of tenants fail independently, is a different mechanism and is premature
to build.

One cheap decision must be taken now, because it is expensive later: **tenants
are addressed through indirection, never by a client-visible mapping to a
node.** If a client can learn that tenant X lives on node Y, moving tenants
into cells later breaks clients.

M4 asked whether cells are also needed for performance, not only for
failures. The first answer, measured at the end of M4, was yes, and on
separate machines: beside a big tenant that imports and is read hard,
small tenants' writes stayed over twice as slow even with the big
tenant on a storage and a disk of its own. That answer came from numbers
the benchmark itself inflated — its counting allocator made every thread
queue on shared counters — and is withdrawn
([benchmarks](benchmarks.md#the-measuring-mistake-2026-12-07-88)).
Measured again, small tenants' write p99 beside the big tenant is 1.7
times alone sharing one storage, and 1.1 with the big tenant on a
storage of its own in the same process. So inside a node, separating a
big tenant's storage is enough to isolate its performance; cells on
separate machines remain a question of failures and size, not of
fairness.

## 13. Storage engine

- **LSM-tree as the working assumption, to be validated before implementation.**
  The catalog read path is overwhelmingly read-dominated, which is B-tree
  territory. The case for LSM rests on the two genuinely write-heavy paths:
  - **Bulk catalog ingest.** Providers re-sync catalogs from merchant ERPs,
    often nightly and often as full dumps rather than deltas. Onboarding a 5M
    SKU store, or re-syncing a thousand stores overnight, is a large write
    burst against an otherwise read-mostly system.
  - **Cart mutations.** Every add, every quantity change, across sessions that
    are abandoned roughly 70% of the time. Far higher write volume than orders.

  `BOUGHT_WITH` is *not* part of this argument. See [§6](#6-data-model).
- Keys are tenant-prefixed at the lowest level, so isolation, quotas, and
  per-tenant eviction all read from the same structure.
- Native secondary indexes over `attributes`, per tenant schema — faceted
  filtering (color + size + price range) must not degrade into a full scan.

### Written from scratch, in steps

The storage layer is written here, not taken from a crate. That is the learning
aim at the top of this document applied where it teaches most: durability,
recovery and compaction are the internals worth understanding first-hand.

The cost is that a complete LSM is months of work before any commerce feature
exists. Two decisions contain it:

1. **Start with the simplest correct storage layer.** A write-ahead log, an
   in-memory index from key to log offset, and recovery by replaying the log on
   startup — the shape Bitcask uses, with one change: the index is ordered
   rather than hashed, because range scans carry most of the read paths in
   [§14](#14-structures-above-the-storage-layer). It is durable and small, and
   lets the commerce layer above start early. Its limit is known in advance:
   the whole key index has to fit in memory, and old versions accumulate until
   the log is rewritten.
2. **Grow it into an LSM one step at a time.** Ordered memtable flushed to
   sorted files, then compaction, then the hazards [§15](#15-behaviour-under-load)
   names: write stalls and tombstones on hot keys. Each step is a self-contained
   unit of work and of learning, and the benchmark harness
   ([§17](#17-benchmark-honesty)) measures each against the last.

The interface between storage and everything above it is a trait from the
first line: ordered key-value operations, range scans, atomic batches. The
storage layer changes underneath it several times; the layers in
[§14](#14-structures-above-the-storage-layer) must not notice.

### The storage contract

Six decisions fix what every implementation behind the trait guarantees. They
are taken once, at the start, because everything above depends on them and
changing any of them later changes every caller.

1. **A write that returned is durable.** No mode trades durability for
   latency: price and stock have financial consequences
   ([§6](#6-data-model)) and the engine acknowledges writes to clients
   ([§7](#writes-are-typed-domain-operations)). Throughput comes from group
   commit — concurrent writers sharing one sync — which is an implementation
   detail, not a weaker contract. On macOS this means `F_FULLFSYNC`; plain
   `fsync` there does not flush the drive's cache.
2. **Reads go through explicit snapshots, identified by sequence number.**
   Every batch gets the next number; a snapshot at `n` sees exactly batches
   `1..=n`, however many reads it serves. Materializing a shape reads several
   records, and without one snapshot behind them it could mix states that never
   coexisted. The same number is the version a write acknowledgement returns
   for read-your-writes ([§10](#10-deployment-topology)), and it is how an LSM
   keys its internal versions, so the M3 migration starts from the right
   shape. Scans are lazy and run in either direction, since a best-sellers
   listing is descending order.
3. **Shared access, one writer, concurrent readers.** Every method takes
   `&self`. Writers are serialized — the sync bounds write throughput anyway,
   and a single writer gives sequence numbers a trivial total order — while
   readers never wait on them. At peak ([§15](#15-behaviour-under-load)), slow
   writes must not stall reads.
4. **Keys and values are bytes.** Ordered byte-wise; encoding structure into
   keys belongs to the layers above. Empty keys are rejected, and size limits
   are part of the contract because the log format depends on them. Values
   come back as reference-counted buffers, so reading from files later does
   not force a copy.
5. **Errors say what to do next.** A missing key is not an error. I/O failures
   may be retried; corruption must never be served; invalid input is a caller
   bug. A failed sync is fatal: after `fsync` fails, the kernel may already
   have dropped the unwritten pages, and a later `fsync` can succeed for data
   that is gone — the failure Postgres met in 2018. The storage stops
   accepting writes until recovered from its log.
6. **Synchronous.** Disk I/O gains little from async without io_uring, and
   async complicates lifetimes and iterators considerably. The gRPC server is
   async and calls storage on a blocking thread pool.

An in-memory implementation of the same contract — every version kept, nothing
durable — is the reference model the durable implementations are tested
against.

### The write-ahead log

Every durable implementation starts from the same log. Six decisions fix its
format and behaviour:

1. **One record per batch.** The checksum covers the whole batch, so a batch
   is either entirely in the log or not at all, with no begin and commit
   markers to reconcile on recovery. The price is a limit on batch size,
   64 MiB encoded, so a record can be built in memory; the batches of typed
   domain writes are small, and bulk loads have their own path.
2. **Fixed-width, little-endian layout.** A record is a CRC-32C, a length and
   a payload holding the sequence number and the operations. Varints would
   save a few bytes per operation at the cost of code that is harder to get
   right and a file that cannot be read by eye. The sequence number is stored
   rather than implied by position, which checks recovery and leaves the log
   rewrite free to drop records. Each file starts with a magic number and a
   format version. Every value also carries a checksum of its key and value,
   so a read verifies one value without reading its batch, and a value read
   through a wrong position fails rather than being served as another key's.
3. **CRC-32C, implemented here.** It guarantees detection of the small errors
   storage produces most and is the standard of ext4, iSCSI and RocksDB. A
   table-driven version is a few dozen lines and far faster than a sync per
   write needs; hardware instructions can replace it behind the same function
   if a benchmark ever shows the checksum.
4. **A torn write is dropped; anything else is corruption.** Each write waits
   for its sync before the next starts, so a crash can tear only the last
   record, which was never acknowledged. An invalid record is treated as torn
   only if it is in the active segment, no valid record follows it and it is
   no longer than one record; otherwise the log refuses to open. The search
   for a following valid record catches a flipped bit in a length field,
   which would otherwise make a damaged record in the middle look like a torn
   one at the end and silently drop acknowledged writes after it. The one
   case left is a complete final record damaged after it was acknowledged,
   which is indistinguishable from a torn write.
5. **Segments.** The log is a directory of files of up to 64 MiB, each named
   after its first sequence number. A closed segment never changes, which is
   what lets the log rewrite work beside live appends, and a position in the
   log is a segment and an offset. A lock file keeps a second process out.
6. **A sync per write, and failures that say what to do.** Each append syncs
   before returning; a new segment syncs its directory too, or the file can
   vanish in a crash. A failed write, such as a full disk, is cut back off the
   segment and reported as retryable. A failed sync is fatal, as the contract
   says. Group commit will share one sync among concurrent writers without
   changing the format.

### The first durable storage

The first implementation behind the trait keeps values in the log and an
ordered index of every key in memory. Five decisions shape it:

1. **The index holds positions, not values.** Only keys and a location per
   version live in memory; a read is one positioned read from disk, which the
   page cache serves from memory for hot values. Every key must fit in memory
   — the limit the LSM removes — but values need not, and an LSM's index
   points to disk too, so the step to M3 does not undo this one.
2. **Each read is verified.** The value checksum in the log is checked on
   every read, so damage that appears after the log was opened is reported,
   never served, at the cost of four bytes per value.
3. **Versions live as long as a snapshot can see them.** Snapshots register
   their sequence number while they exist, and are unregistered when dropped.
   A write prunes the versions of the keys it touches down to what the oldest
   live snapshot can see, so without long snapshots each key holds one
   version, however often its price or stock changes. Pruned values stay in
   the log until it is rewritten.
4. **Scans copy the index in chunks.** A scan takes the locations of 256 keys
   at a time under the index lock and reads their values with no lock held,
   resuming after the last key on the next chunk. Memory stays constant
   however large the range, and writes between chunks cannot change the
   result, because the scan reads at its snapshot's sequence number and the
   snapshot keeps those versions from being pruned.
5. **Reads never wait for a sync.** A write syncs the log holding only the
   writer lock, then takes the index lock for the microseconds it takes to
   insert the batch's versions and publish its sequence number. Nothing reaches
   the index before it is durable, and no snapshot sees half a batch. Reads
   find a location under the index lock and read the disk after releasing it.

### The log rewrite

Superseded values and deletions stay in the log until a rewrite copies what
is still live into a new file and deletes the old ones. Five decisions shape
it:

1. **Triggered by hand, measured all the time.** `compact()` is an explicit
   call; nothing runs in the background. Choosing *when* is a policy, and a
   threshold picked before there is real load to measure would be a guess;
   an explicit call also lets crash tests stop a rewrite at a chosen step.
   The mechanism is ready for a policy: the index counts, per file, the bytes
   of puts whose version it has dropped, rebuilds the count on replay, and
   reports it with each file's size.
2. **Live is what the index holds; the rewrite covers a prefix.** A record
   survives if the index still holds its key at its sequence number and
   location — the latest version of every key, and the older ones an open
   snapshot can still see — so there is one definition of live, and
   snapshots keep working across a rewrite. The rewrite always covers a
   prefix of the log: the last compacted file and every closed segment. Any
   older version of a key sits earlier in the log, so a deletion dropped from
   the prefix takes every value it hid with it, and nothing can come back on
   replay. Picking files by how much of them is dead would rewrite less, but
   deletions would then have to outlive every older file, tracked per key.
   Of that prefix, only the compacted file the index uses and the segments
   after what it covers are read. Files it covers that a failed rewrite left
   behind are removed unread: a deletion has no location to tell its copies
   apart, so each copy would look live.
3. **One compacted file, committed by a rename.** The live records go to
   `compacted-<X>.wal`, where X is the last sequence number the prefix
   covers, also stored in its header. It is written under a temporary name,
   synced, renamed, and the directory synced, and only then are the old
   files deleted; the rename is the commit point. On open, a temporary file
   is deleted, and the newest compacted file replaces every file it covers,
   which is deleted too, so a crash at any step leaves a log that opens with
   nothing lost. What survives of a batch keeps its original sequence number
   with only its live operations, so the log has gaps — allowed only inside a
   compacted file, where numbers must still increase and stay within X. The
   first segment after it must start at X + 1, so the segments that receive
   appends are still checked for gaps. A manifest listing the files would
   allow several output files per rewrite; the LSM will need one in M3, and
   the X in the header becomes its entry.
4. **Reads in flight keep the old files open.** Every read already holds the
   file it reads from, taken from the index together with the location, and
   on Unix an open file outlives its name. So the old files are deleted right
   after the index stops pointing into them, and a read that started before
   finishes on the old bytes, which are the same. Deferring deletion until no
   reader holds a file would be a second reference count beside the kernel's,
   needed only on Windows, which positioned reads (`std::os::unix`) already
   rule out: the storage layer runs on Unix only.
5. **Copy concurrently, switch over by compare-and-swap.** A version that has
   left the index never returns: new writes get new sequence numbers, and a
   new snapshot sees only the latest versions. So the only race is a version
   that dies after it was copied. The copy checks liveness under brief read
   locks; the switch then points each copied version at its new location
   only if the index still holds it at the old one, a chunk of 256 keys per
   write lock, and counts the copies of versions that died as dead. Between
   chunks some versions point into the new file and some into the old ones,
   which hold the same bytes and are both open. Before deleting, the rewrite
   checks that no version points into the old files. One rewrite runs at a
   time, and none starts once the log has failed, since a batch could then be
   durable without being in the index.

### Key encoding

The layers above store tuples — tenant, record type, ids, names — and the
storage layer orders bytes. The `keys` crate encodes a tuple so that byte
order is tuple order, and so that the encoding of a tuple's first fields is a
prefix of exactly the keys that start with those fields. Six decisions shape
it:

1. **No type tags.** A field is only its encoding; a key is read with the
   schema it was written with. A tag byte per field would make keys
   self-describing, at one byte per field in an index that lives in memory —
   20 MB for 5M four-field product keys alone. The record type, one field
   near the front that the data model (#9) adds, names the schema of the
   rest, so a debugging tool can still decode any key, and one Rust type per
   record keeps schemas from being mixed up.
2. **Bytes and strings end with an escaped terminator.** Each `00` in the
   data becomes `00 FF`, and the field ends with `00 01`, as in CockroachDB.
   The comparison is settled inside the field whatever follows it, which an
   untagged format needs: FoundationDB's single `00` terminator relies on
   the next field's tag. Every field is terminated, the last one too, or a
   tenant's prefix would match a longer tenant's keys. Groups of 8 bytes with
   a marker (TiKV's memcomparable) avoid escaping but cost 9 bytes for a
   short string, and short ids and slugs are the common case. Strings order
   by their UTF-8 bytes, which is code point order; ordering by a language's
   collation is for the layers above, as a stored sort key.
3. **Unsigned integers as an ordered varint.** A length byte, 0 to 8, then
   the value big-endian in the fewest bytes, so an id below a million takes
   4 bytes instead of 8. Edge and index keys hold two or three ids each, and
   there are tens of millions of them. A leading zero is rejected on decode,
   so each value has one encoding. Signed integers came with range filters
   (#48) as a field type of their own, which, with no tags, changed no
   existing key: the length byte is 8 for zero, 8 + n for a positive value
   of n bytes and 8 − n for a negative one, whose magnitude bytes are
   inverted, so −1 is `07 FE` and 5 is `09 05`. Flipping the sign bit and
   writing the result as an unsigned varint would also order correctly,
   but every small value, positive or negative, would take 9 bytes.
4. **Descending fields are deferred.** Reverse scans already give
   descending order overall; per-field descending order is only needed for
   mixed orders, and no query asks for one yet. It will invert the bits of a
   field's encoding, keeping the varint's length, and adding it changes no
   existing key. Writing `u64::MAX - x` instead would turn every small value
   into a 9-byte one.
5. **The tenant is a numeric id, and id 0 is the system.** Every key starts
   with its space, encoded as a varint: a tenant id, or 0 for data that
   belongs to no tenant, such as the table from tenant names to ids. A name
   in every key would cost its length in memory per key and make a rename
   rewrite every key of the tenant. `TenantId` wraps a `NonZeroU64` and has
   no `Default`, so a tenant id cannot point into the system's space, even by
   a forgotten default. No key starts with a byte from `09` to `FF`, which
   leaves room for spaces not yet thought of.
6. **A crate of its own.** The encoding lives in `crates/keys`, which does
   not depend on `storage` and is not a dependency of it, so the storage
   layer keeps seeing only bytes and cannot start depending on tenants by
   accident. The data model joins the two, passing encoded prefixes to
   `KeyRange::prefix`.

Property tests check the three laws against a model of tuples: byte order is
tuple order, keys read back, and a key starts with exactly the encodings of
its prefixes.

### Testing against crashes

M0 is done when a crash at any byte of the log recovers to a consistent
state, and the storage layer agrees with the in-memory model under property
tests ([roadmap](roadmap.md)). Consistent means: every acknowledged batch is
back, whole, and nothing after a batch that is missing; the batch in flight
at the crash may be either way. Six decisions shape the tests:

1. **A crash is a cut log.** Every write syncs before it returns, and a
   segment is complete before the next is created, so the log on disk at any
   instant is a prefix of what was appended: cutting it at a byte is the
   crash at the moment it was that long. A second variant fills the torn
   record with zeros, as a file system can after the file grew but before
   its data landed. Below the length the log had at the last rewrite, a cut
   describes no instant that existed, since the compacted file kept only what
   was live then, so cuts start there. A file system that loses unsynced
   writes in any order, simulated beneath every call, is the stronger test;
   it came in M3 ([below](#the-file-system-underneath)).
2. **Faults at named steps, from the code itself.** Each step that can fail
   in a way worth testing calls `fault::inject` with its name: writing and
   syncing a record, creating a segment, and each step of a rewrite. Outside
   tests the call compiles to nothing; a test arms one step on its own
   thread. A failed step is not a crash, since what was written before it
   stays, so the hand-built states of an interrupted rewrite stay too: they
   cover the temporary file a crash leaves and an error removes.
3. **A failed sync is tested now.** The fatal path of
   [the write-ahead log](#the-write-ahead-log) was reachable by no test
   before: a write whose sync fails is `Failed`, so is every write after it,
   even an empty one, the rewrite refuses to start, and after reopening the
   unacknowledged batch may be there or not.
4. **Generated histories against the model.** Proptest generates sequences
   of writes, reads, scans, snapshots, rewrites, reopenings, crashes and
   faults, applied to the storage and to `MemoryStorage`, and shrinks a
   failing one to the shortest history that still fails. A crash cuts the log
   at a generated point and rolls the model back to the batches that end
   before it. It replaces the two hand-rolled random tests, which ran one
   fixed history and could not shrink.
5. **Every byte of a fixed log, and generated cuts of many.** A log of
   several segments, with and without a rewrite, is cut at every byte, with
   both variants; the generated histories add cuts in logs of every shape.
   Recovery syncs, so the cuts run on several threads.
6. **Failures are kept.** Proptest saves each failing case under
   `proptest-regressions/`, committed, and replays it first. Cases default
   to 64 per run; `PROPTEST_CASES` sets more.

The generated histories found three bugs that the tests written by hand had
missed: an empty write returned `Ok` on a failed log; after a rewrite dropped
the last batch, reopening put snapshots before that acknowledged batch; and a
rewrite after one that failed to remove its old files copied their deletions
a second time, leaving a compacted file that recovery refused.

### The file system underneath

The byte-cut tests above rest on one fact: the log on disk is always a
prefix of what was appended. An LSM writes many files — segments, tables,
a manifest — and creates, renames and deletes them, so a cut no longer
describes a crash. And even for the log, a cut cannot crash a rewrite
halfway. #64 puts a file system under the storage that can. Five
decisions:

1. **A trait object, not a type parameter.** The storage keeps a
   `Dir` — an `Arc<dyn FileSystem>` and a path — and does every read,
   write, sync, rename and listing through it. A type parameter would
   travel up into every type that holds a storage; an object keeps
   `LogStorage` and, later, the LSM the same types whatever is underneath,
   which is the M3 rule. The call through a pointer costs nanoseconds
   against microseconds for the cheapest real call; the storage benchmark
   shows no difference.
2. **The calls the storage makes, and no more.** Creating, opening,
   reading whole, renaming, removing and listing files, syncing a
   directory and locking one; on an open file, positioned reads, appends,
   length changes and syncs. Every file method takes `&self`, so one handle
   serves readers and the writer. `RealFs` maps them to `std::fs`; a sync
   there is `fsync`, which the standard library makes `F_FULLFSYNC` on
   macOS.
3. **A cruel crash.** `SimFs` keeps files in memory with their synced and
   latest bytes, and directories with their synced and latest entries. A
   crash keeps what was synced and decides the rest with a seed: each
   unsynced directory change survives or not, independently; each file
   gets its synced length, its latest one or one in between; each 512-byte
   sector where unsynced bytes differ holds old or new bytes; bytes never
   synced read as zeros; a file left with no name is gone. Real file
   systems mostly keep directory changes in order, so this produces states
   they do not, but never misses one they do — and the storage must
   survive all of them anyway, since POSIX promises nothing more. A crash
   can also stop the machine after a chosen number of changes, in the
   middle of a write or a rewrite; every handle and lock from before it
   dies.
4. **Named fault points stay.** "The 37th change fails" can replace them,
   but a failing test that names `CompactRename` reads better than one
   that counts calls, and the points also carry what an error leaves
   behind (half a record), which is not a crash. `SimFs` adds crashes;
   the points keep errors.
5. **A new history test; the old ones stay.** Generated histories of
   writes, rewrites, reopenings and crashes — between operations or after
   any number of changes inside one — run on `SimFs`, and after each crash
   every acknowledged batch must be back, and the one in flight whole or
   absent. The byte-cut tests stay on the real file system: they cover
   every byte of a fixed log, which random crashes do not. To check the
   new test, five syncs were removed one at a time: the one per write, the
   directory sync after creating a segment, the compacted file's sync, the
   directory sync after its rename, and the sync after recovery cuts off a
   torn tail. It failed on each in under a second; the byte-cut and model
   tests passed every one at 1,000 cases. The last is worth telling: an
   unsynced cut can be undone by a crash after the next write has rolled
   to a new segment, leaving a torn record in the middle of the log, which
   recovery rightly refuses.

### The table file

The LSM flushes its memtable to sorted, immutable files and compaction
merges them; #65 writes and reads one such file on its own, before any
storage uses it (`storage::table`). The layout is the one LevelDB made
common: data blocks, a Bloom filter, an index of the blocks, and a fixed
footer at the end pointing back to both. A table holds versions — key,
sequence number, put or deletion, value — sorted by key, then newest
first, so a snapshot reads a table the way it reads the in-memory index
today, and a deletion stays in the file to hide older versions in older
files. Five decisions:

1. **4 KiB blocks, a restart point every 16 keys.** Keys are
   prefix-compressed against the previous one, with a full key every 16
   entries so a block can be binary-searched. Measured on the benchmark
   catalog's 223,000 live keys (`cargo run --release -p bench --example
   table`): the file is 8.6 MiB for 7.9 MiB of keys and values at any
   block size, prefix compression paying for the 8 bytes of sequence
   number and kind each version carries; a `get` takes 1.9 µs with 1 KiB
   blocks, 3.4 µs with 4 KiB and 9.2 µs with 16 KiB, while the index held
   in memory shrinks from 747 KiB to 401 KiB to 307 KiB. 4 KiB is the
   middle, and the page size.
2. **Our own Bloom filter, one per file, 10 bits per key.** Seven probes
   from one 64-bit hash by double hashing, about 1% false positives
   (tested). The filter hashes the user key alone, since a `get` does not
   know which version it will find. A read of a missing key took 42 ns,
   touching no block. One filter per file is simplest; per-block or
   partitioned filters are for files far larger than a memtable. The hash
   and the probes are part of the format — a table written before a change
   to either would answer "surely not" for keys it holds — so a test pins
   them to fixed values.
3. **The index is held in memory while the table is open.** One entry per
   data block, decoded when the table opens: 401 KiB for those 223,000
   keys, against 86 MiB for `LogStorage`'s index of the same keys. Reading
   it on demand would need a cache of index blocks, which is what the
   block cache (#66) will be; until a table's index is too large to hold,
   it is not worth it.
4. **Varints inside blocks; sequence and kind in one fixed word.** The
   write-ahead log is fixed-width on purpose. A block entry has three
   small lengths, and fixed width would spend 12 bytes on them where
   LEB128 varints spend about 3 — often more than the key costs after
   prefix compression. Sequence number and kind share 8 bytes, LevelDB's
   packing: 56 bits of sequence, 8 of kind.
5. **A CRC-32C on every block and on the footer; no compression yet, room
   for it.** Each block ends with a compression byte (0, none) and a
   checksum over the block and that byte, so compression can come later
   without a new format version. Posting blocks, the largest values, are
   already compressed bitmaps, and prefix compression handles keys. A
   flipped bit at any position of a table, and a table cut at any length,
   are refused (tested exhaustively on a small one); a block that passes
   its checksum is still checked against the index as it is read. The
   measurements showed the checksum itself was most of a read: computed a
   byte at a time it took 11 µs per 4 KiB block. The log never noticed,
   behind a sync per write, and the write-ahead log decision 3 left room
   for exactly this. It is now computed eight bytes at a time
   (slicing-by-8), still in safe Rust: 3 µs per 4 KiB instead of 11.5,
   which brought a `get` from 10 µs to 3.4 µs. Hardware instructions would need `unsafe`.

### The LSM storage

`LsmStorage` (#66) is the second durable implementation behind the trait:
a write goes to the log and an ordered memtable; a full memtable is
frozen and flushed to a table file; a read merges the memtables and the
tables at its snapshot's sequence number. There is no compaction yet
(#67), so tables only accumulate. Six decisions:

1. **The memtable is a `BTreeMap` under a read-write lock.** A skip list
   lets readers run beside an inserting writer with no lock, which is
   why LevelDB and RocksDB use one, but it needs `unsafe` and memory
   ordering, for a gain no measurement has shown: the writer holds the
   lock only for the microseconds an insert takes, after the sync, as
   `LogStorage`'s index already does, and scans copy 256 versions at a
   time. A frozen memtable is never written again, so its lock is never
   contended. A crate (`crossbeam-skiplist`) would put the core of the
   storage layer outside it. If the benchmark ever shows readers waiting
   for the writer, the skip list replaces it behind the same type.
2. **4 MiB memtables, two frozen at most, flushed on a thread of their
   own.** The size is LevelDB's, not RocksDB's 64 MiB: the benchmark
   catalog is 7.9 MiB live, and a memtable larger than what is measured
   would never flush. A write that finds the memtable full freezes it,
   and waits only if two frozen memtables are already waiting for the
   flusher — a first, blunt backpressure that #69 refines. Once a flush
   commits, the log segments that hold nothing newer than the flushed
   point are removed, and recovery replays only what no table holds yet.
   (At first the log started a new segment at every freeze, so that each
   memtable owned whole segments; #71 measured that it made writes slower
   and dropped it, [below](#the-comparison-with-v0).) A
   flush keeps only the newest version of each key, deletions included:
   a snapshot taken before the freeze keeps reading the memtable itself,
   and one taken after reads at a sequence number past every version in
   it. Each snapshot holds the `Version` it started from — its
   memtables and tables, by pointer — which keeps them alive until it is
   dropped. (Snapshots needed no registry for this; #68 brought one back
   for pruning the active memtable, [below](#tombstones-on-hot-ranges).)
   Tests flush on the writing thread
   instead, so that a crash after a given number of changes is
   deterministic.
3. **The manifest is one small file, rewritten whole and committed by a
   rename.** It names the live tables, the next file number and the last
   batch the tables hold. A new version is written under a temporary
   name, synced, renamed over `MANIFEST`, and the directory synced — the
   same commit as the log rewrite's. LevelDB's log of changes costs one
   sync instead of two, but needs its own replay, torn-record handling
   and periodic rewrite; the manifest changes once per flush, every few
   MiB of writes, so the second sync is noise. A table is synced, and
   then its directory, before the manifest names it: the simulated file
   system keeps directory changes independently, and without that sync a
   crash kept the manifest's rename but lost the table's name. A crash
   before the commit leaves a stray table, removed on open.
4. **A block cache now: 32 MiB of checked data blocks, 16 shards, LRU.**
   #65 measured that a block's checksum is most of a read; the cache
   keeps blocks after their check, so a hot read skips the read, the
   checksum and the copy. Each table's index and filter are held in
   memory anyway, so only data blocks go through it. Each shard has its
   own lock and a sixteenth of the capacity.
5. **Data written by v0.2.0 is refused.** A directory with log files at
   its top and no manifest is `InvalidInput`, with a message to load the
   data again; `LogStorage` likewise refuses a directory with a
   manifest. Migrating would be code that runs once per user, ever,
   with its own crash cases, and reading both formats would keep two
   read paths for good. The project is pre-1.0 and its one store, the
   demo, is seeded by a script.
6. **`LogStorage` stays through M3.** The benchmark compares v0 with the
   LSM (`bench --storage log|lsm`), which needs both, and #71 publishes
   that comparison. Whether it stays after that is decided there.

The server and the probe open an `LsmStorage`. Generated histories run
it against the in-memory model on the simulated file system — writes,
reads, scans, snapshots held across flushes, reopenings, errors at each
step of a flush, and power cuts between operations or after any number
of changes inside a write or a flush — and the catalog's random request
test runs on it as well as in memory. Ten bugs were planted to test the
tests. Eight were caught at once, among them the missing directory sync
above, removing log segments before the commit, a tombstone that did not
hide older versions, and tables read oldest first. The ninth showed that
a check was dead code: a scan skipped tables whose versions were all
newer than its snapshot, but a snapshot only ever sees tables older than
itself, so it was removed. The tenth, publishing a batch's sequence
number before inserting it into the memtable, opens a window of
nanoseconds that the concurrent test, which checks that each snapshot
sees exactly its batches, did not hit in five runs; the order is kept by
review.

The benchmark ([benchmarks](benchmarks.md#lsmstorage-2026-12-05-66))
shows the trade: 7.1 MiB of heap instead of 86 MiB and a 30 ms reopen
instead of 0.6 s, against slower reads — 91 tables, each asked in turn,
until compaction merges them ([below](#compaction)).

### Compaction

#67 merges tables in the background, so reads look in a few places and
dead versions leave the disk (`lsm/compaction.rs`). Five decisions:

1. **Leveled, with level 0 merged as a group.** Level 0 holds flushed
   memtables; a product write touches keys across the whole space, so
   their ranges overlap, and all of them are merged together with the
   level 1 tables they overlap. Every deeper level is one sorted run,
   its tables covering separate ranges, so a read asks at most one table
   per level. Below level 1, one table at a time — taken in turn by key
   range — merges into the tables it overlaps in the level below, and a
   table that overlaps nothing there moves down without being rewritten.
   Tiered compaction rewrites less but leaves many overlapping tables
   for every read to ask, and needs twice the disk during a large merge;
   the catalog is read far more than it is written, and it already
   writes 48 bytes for each live one, so the extra rewrites of leveled
   compaction matter little. This hybrid is RocksDB's default.
2. **Level 0 at 4 tables, level 1 at 10 MiB, ×10 per level, seven
   levels, 2 MiB output tables.** LevelDB's numbers, scaled to our 4 MiB
   memtables. A level's score is its tables over 4 for level 0, its
   bytes over its target below; the highest score above 1 is compacted
   next, and the last level never is. The benchmark catalog, 7.9 MiB
   live, ends in level 1, so deeper levels are exercised by the
   generated histories, which shrink every size to a few hundred bytes.
3. **One compaction at a time, on its own thread.** Flushes keep theirs
   and never wait for a compaction, so a long merge cannot make writes
   stall behind frozen memtables. Only compaction removes tables, so a
   compaction's inputs cannot change under it, and its commit applies
   its change to whatever the manifest holds by then — flushes may have
   added level 0 tables meanwhile, which stay above the output, being
   newer. Several compactions at once, on separate ranges, are what
   RocksDB does for large stores; a single thread is enough until the
   benchmark shows level 0 falling behind, and backpressure (#69) comes
   first. Without background threads (crash tests), the write that
   freezes a memtable, an explicit flush and opening the storage run
   every compaction due, on the caller's thread.
4. **Newest version only; a deletion dropped when nothing below can
   hold its key.** As for a flush, a snapshot taken before a compaction
   reads its own tables, so the output keeps only the newest version of
   each key. A deletion is dropped only when no table in a level below
   the output covers its key — checked per key, by binary search in each
   deeper level's ranges — otherwise an older value below would come
   back. At the bottom of the data, that is every deletion.
5. **Inputs are removed after the commit; readers keep them open.** The
   output tables are synced, their directory synced, then the manifest
   commits the change, and only then are the inputs removed. A crash
   before the commit leaves stray outputs; after it, stray inputs: both
   are removed on open. A snapshot still holding an input keeps reading
   it, since an open file outlives its name, as `LogStorage`'s log
   rewrite already relies on; `SimFs` keeps a removed file's bytes for
   its open handles the same way. Compaction reads around the block
   cache, so a merge does not push out the blocks readers come back to:
   with it, the cache test saw nine misses where it expected one.

The manifest now records each table's level; a manifest from #66,
version 1, reads as every table in level 0. The benchmark reports exact
write amplification for the LSM, which counts what its log, flushes and
compactions write, instead of a floor measured from the files.

The generated histories add explicit compactions, power cuts after any
number of changes inside one, and errors while writing its outputs and
removing its inputs; after every write, no level may need a compaction
and each level below 0 must be one sorted run. Eleven bugs were planted.
Nine were caught at once, among them dropping every deletion, keeping
the oldest version, removing inputs before the commit and a missing
directory sync. Two were not, and both showed a hole in the tests:
level 0 read oldest first went unseen because a trigger of 2 never left
two tables in level 0 to read, so the histories now use 3; and a move
that left the table in its level was never reached, since no history
made a table overlap nothing below, so a test now makes one — and the
bug then loops forever, which the test run's timeout reports.

### Tombstones on hot ranges

A best-sellers listing is a scan of `(t, CategoryMembers, c, rank, p)`,
and a rank change deletes one key and writes another
([§15](#two-storage-level-hazards-specific-to-peak)). The products that
move most are near the top, so the deletions gather at the start of the
range page 1 reads. #68 measured it with `cargo run --release -p bench
--example ranks`: one category of 2,000 products, rounds of 1,000 swaps
among the top ranks, page 1 (24 products) read 300 times after each.
On the LSM as #67 left it, page 1's p99 climbed from 80 µs to 1.03 ms
as the memtable filled, fell at each flush and climbed again; on
`LogStorage`, whose index drops a deleted key at once, it stayed under
265 µs. Four decisions:

1. **The memtable prunes as it is written.** The cost was not in the
   tables but in the memtable, which kept every version: each dead key
   left its put and its deletion on the scan's path. Now a write prunes
   the keys it touches as `LogStorage`'s index does — of the versions at
   or before the oldest live snapshot, only the newest stays — and a
   deletion left alone is dropped as well when no older memtable or table
   can hold its key (a frozen memtable has it, or a table's range and
   Bloom filter allow it). A rank key born and deleted in one memtable
   leaves nothing. That needs to know the oldest live snapshot, so
   snapshots register their sequence number again, under the state lock;
   the write reads the horizon and inserts under the same lock, so no
   snapshot appears in between. Because the catalog reads from a snapshot
   while it writes, the horizon always trails the batch by one, and keys
   whose pruning had to wait are queued, in sequence order, and pruned
   by a later write once the horizon passes them. Since the memtable can
   then stay small while its log keeps growing, a memtable is also frozen
   once the log behind it reaches four times the memtable size, and a
   frozen memtable that pruning emptied flushes nothing but its point in
   the log.
2. **The rank stays in the key.** Out of the key, page 1 would read and
   sort the whole category, and the shape cache would not save it at
   peak, when every rank change invalidates the page. Coarser rank steps
   in the key would leave fewer deletions, but every page would have to
   sort inside buckets, and a big jump still makes one. With pruning,
   the ordered scan keeps its cost.
3. **No sooner compaction of deletion-heavy tables, for now.** After
   pruning, the deletions that survive are the ones that must: one per
   key an older table holds. Level 0 compacts into level 1 at four
   tables, and at the bottom of the data that drops them. A store large
   enough to keep deletions in deep levels may need RocksDB's rule —
   compact a table whose deletions are dense — and each table already
   counts its deletions, but no measurement asks for it yet.
4. **No range deletes.** A range delete marks a whole span deleted at
   once; it is what dropping a category or a tenant would want, but a
   rank change deletes one key, and those bulk deletions are rare.

The bound: **page 1's p99 stays under 300 µs** through 40,000 swaps,
both with 4 MiB memtables and with 256 KiB ones that flush and compact
during the run. The worst p99 of a round, over three runs with 4 MiB
memtables, was 205, 217 and 279 µs, and 209 µs with 256 KiB ones;
`LogStorage`'s own worst on the same benchmark is 262 µs, and the LSM
before pruning reached 1.03 ms
([benchmarks](benchmarks.md#best-sellers-under-rank-changes-2026-12-06-68)).
A first draft of this bound said 250 µs, from every fourth round of one
run; the worst round of all of them, rerun, did not hold it, so the bound
was set from the worst rounds of several runs instead. The catalog benchmark lost nothing: write amplification fell from 1.36
to 1.17, since dead versions no longer reach the tables.

Six bugs were planted in the pruning. Five were caught at once; the
sixth, forgetting frozen memtables when deciding a deletion hides
nothing, was not, because without background threads a frozen memtable
is flushed at once and is never there when a deletion arrives. A test
now freezes one by hand and deletes its key.

### Backpressure

When flushes and compaction fall behind, every level 0 table is one more
place every read looks, so the storage slows writers down before reads
degrade ([§15](#two-storage-level-hazards-specific-to-peak)). #69
measured it with `cargo run --release -p bench --example burst`: 400,000
hot keys, compacted, read the whole time — three point reads for each
scan of 20 — while four writers rewrite them in 520 KiB batches, as a
catalog re-sync would, and a storefront writer sends a one-key write
every 20 ms. With no brake, level 0 reached 146 tables and the reads'
p99 went from 80 µs to 1.36 ms, while the burst wrote 70 MiB/s. Three
decisions:

1. **Three signals, each with a slowdown and a stop.** Level 0 tables,
   bytes compaction owes — what each level holds past its target, and
   all of level 0 once it reaches its trigger — and frozen memtables.
   Typed writes slow down at 8 level 0 tables and stop at 12 (RocksDB's
   20 and 36, scaled to a trigger of 4, since a read here pays for each
   table), and at 256 MiB and 1 GiB owed. The counts are refreshed at
   every manifest change and read from atomics, so admitting a write
   costs a few loads. Frozen memtables already stop a write that has to
   freeze one (#66); bulk writes stop at one waiting, see 2. Level 0 can
   pass the stop by the memtables already frozen when it was reached, at
   most two.
2. **A priority on the write; bulk slows down first, and never in front
   of typed writes.** `Storage::write_with` takes a `Priority`; `write`
   is normal, and the bulk import (#70) will pass `Bulk`. Bulk writes
   slow down at 5 level 0 tables and stop at 8, at 64 and 256 MiB owed,
   and while any memtable waits for a flush. The waiting happens before
   the writer lock, so a stalled import holds no lock a typed write
   needs. That was not enough, as the benchmark showed: with four bulk
   writers queued on the lock, a typed write still waited behind all of
   them, 35 to 44 ms at p99. Bulk writes now go through a gate, one at a
   time, and the one at the front steps aside while a typed write waits;
   a typed write mostly waits for the one bulk write under way, 18 to
   34 ms at p99, where one bulk writer alone leaves 13 to 15 — a 520 KiB
   batch's sync. Smaller bulk batches, the import's chunk size, lower it further;
   group commit would too. Stopping bulk writes while a memtable waits
   for a flush did not change it: the write that waits for the flusher
   holding the lock was not the cause. It stays, as the cheaper guard.
   Reads never wait for writers.
3. **Delay, then block, then give up.** Past a slowdown threshold a
   write sleeps, from nothing at the threshold up to 20 ms at the stop,
   so throughput falls gently instead of hitting a wall. Past a stop
   threshold it waits for background work, woken by every flush and
   compaction, for up to 10 seconds, and then fails with
   `Error::Busy`, having written nothing. The server already maps a
   storage error to `UNAVAILABLE`, which clients retry, and catalog
   requests carry an idempotency key, so the retry is safe. A retryable
   error at once would make every caller handle it, and callers that
   retry in a tight loop add load exactly when there is too much; a block
   with no end would hold a client and a thread for as long as the
   storage is behind. Without background threads (crash tests) nothing
   is held: the write itself runs the compactions due.

The bound: **during a burst, level 0 stays under its stop plus the
frozen memtables, and reads stay under 150 µs at p99**. Measured over
every second of 30: with the burst at normal priority, level 0 at most
14 and read p99 at most 104 µs, the burst writing 19 to 60 MiB/s; at bulk
priority, level 0 at most 8 and read p99 at most 65 µs, and the
storefront writer at most 34 ms at p99
([benchmarks](benchmarks.md#a-write-burst-2026-12-06-69)). The writers
pay: at normal priority the storefront writer waits with the burst, up
to 0.75 s at p99 — which is why the import must say it is bulk.

Five bugs were planted: ignoring the priority, admitting under the
writer lock, not refreshing the level 0 count, not waking stalled
writers after a compaction, and ignoring the stop. Each was caught. The
fourth would have passed, writers waking at the stall timeout instead,
had the test not required the write to go on within two seconds of
compaction resuming. The gate in front of the writer lock is covered by
the benchmark, not by a test: what it changes is timing.

### The comparison with v0

#71 ran the benchmark on both storages, published the numbers where the
LSM loses as well as where it wins, and closed M3
([benchmarks](benchmarks.md#m3-v0-against-the-lsm-2026-12-06-71)).
Three decisions:

1. **The log no longer starts a segment at a freeze.** From #66 on, the
   benchmark put the LSM's writes about 1 ms behind `LogStorage`'s, and
   the guess was the background threads' syncs. Measured, it was not:
   into an empty storage, both wrote in 2.98 ms at the median; after
   30 MiB of writes, `LogStorage` wrote in 1.6 ms and the LSM in 2.9 —
   and an LSM whose memtable never froze, in 1.6. At each freeze the log
   started a new file, and on the reference machine a sync of a freshly
   started file took about 3 ms against 1.6 once the file had grown. Why
   was not found: a probe of the file system alone showed the two modes
   with no simple rule. So segments now grow to their 64 MiB whatever the
   freezes, and one may straddle a flush: recovery reads the batches up to
   the flushed point in the first segment left, checks them, and applies
   only the ones after it. More log is kept, up to a segment, and replayed
   on open: 33 ms on the 10,000-product catalog, against 0.5 s for
   `LogStorage`. Run three times each after the change, the two storages'
   write medians were 2.93, 1.84 and 2.88 ms for the LSM and 2.85, 1.73
   and 1.78 for `LogStorage`, with p99 at 4 to 5 ms for both: the syncs
   themselves jump between two modes from run to run, and part of the
   "1 ms slower" had been a lucky run of one set against an unlucky run
   of the other. Published write numbers are therefore the median of
   three runs.
2. **The numbers go in `docs/benchmarks.md`, with the commands that make
   them, on two catalogs.** The 10,000-product catalog of every M3 issue,
   and a 100,000-product one — 2.2 million keys, 74.7 MiB live — large
   enough that the data must reach level 2, level 1 holding 10 MiB. The
   LSM holds 13 MiB
   against 604 (re-measured in #81, the heap counter having counted
   reallocations twice), reopens in 83 ms against 8.3 s, and keeps 94 MiB on disk
   after the writes against 6.09 GiB: what M3 was for. It reads slower —
   a point read 4.9 µs against 3.0, a missing key 459 ns against 167, a
   scan 159 µs against 33 — since `LogStorage` holds every key in memory
   and the LSM asks memtables, level 0 and one table per level; and it
   imports slower, 1,557 products/s against 2,138. Both are written down
   beside the wins. The M3 hazards have their own runs, cited from the
   same file: tombstones under rank changes (#68), a write burst (#69),
   an import beside the probe (#70).
3. **`LogStorage` stays, as the baseline and as a second durable
   implementation.** The benchmark compares against it, so the published
   comparison can be run again; its crash and model tests exercise the
   write-ahead log the LSM shares; and as the simplest durable storage
   behind the contract it is the one to check the LSM against when a
   result looks odd. The server and the probe no longer use it. It costs
   about 1,400 lines, which change only when the log does.

M3's done-when holds. The M0–M2 tests pass with the LSM underneath, their
assertions unchanged — some now take the storage as a parameter:
generated histories check it against the in-memory model through power
cuts on the simulated file system, the server and the probe run on it,
and the catalog's random request test and its reopen test run on both
storages (the rest of the catalog's tests run in memory, as before). And
the key index no longer lives in memory: 13 MiB held for 2.2 million
keys.

### Backup and restore

M7 ([#167](https://github.com/andrevnobre/commerce-db/issues/167)–[#174](https://github.com/andrevnobre/commerce-db/issues/174))
added copies of one engine, taken while it runs, and a restore that starts
a new one. Seven decisions, in the order they were taken:

1. **A backup is a set of hard links plus a copy of the log.** The tables
   never change, so a link to each one is a copy of it that no compaction
   can break; the active log segment is copied only up to the length it had
   at the checkpoint. Closed segments are linked. Measured (#173): a link
   costs about 0.4 ms on APFS, so the pause grows with the number of tables.
   The first design said "instant"; that was wrong.
2. **The moment is taken under the writer, flush and manifest locks.** Those
   are the locks flushes, compactions and writes already take, taken in one
   fixed order. A write that overlaps a backup waits for the whole of it
   (58 ms at 64 MiB, 114 ms at 256 MiB, on the reference machine,
   [benchmarks](benchmarks.md#backups-what-a-writer-waits-for-173)). A
   lock-free copy with a retry was the alternative, not built: its gain is
   only the link time, which is the part to measure first.
3. **The directory is finished last.** The `MANIFEST` is written after the
   tables and the log, with their directory synced. A directory without one
   is an unfinished backup: restore refuses it, and so does `open`, which
   before #168 would have started an empty storage on it.
4. **A restore is an offline command, and it copies.** `restore --from DIR
   --to NEW_DIR`. The copy is made byte by byte, so the restored storage can
   change its files without touching the backup. A `RESTORING` marker
   refuses every ordinary open until the caller has finished with the
   storage; only then it is removed.
5. **A backup is the whole engine.** All tenants share one directory, so a
   backup holds all of them. One tenant cannot be backed up or restored
   alone: that needs the range delete the LSM does not have, the same gap
   that blocks deleting a tenant.
6. **Backups are scheduled by the engine, one at a time.** A thread takes
   one every interval (default one hour). A tick that passes while a backup
   runs is counted as skipped, not queued. A tick with nothing written since
   the last backup takes none. The last `keep` finished backups are kept
   (default 7). Pruning deletes a backup's `MANIFEST` first and syncs the
   directory before deleting the rest: directory changes are not ordered on
   disk unless synced, and a crash could otherwise leave a finished-looking
   copy with a table missing. The fault sweep found that case.
7. **Testing is by sweeps and by real disk.** Each of backup, restore and
   pruning is cut off after 0, 1, 2 … changes on the simulated disk, and
   after each cut the source must be whole and every finished copy must hold
   exactly what it should. A real-disk test runs in the workspace's CI: a
   backup taken during writes and compactions, restored and compared product
   by product. The sweeps also found that the simulated disk did not list
   subdirectories, so pruning never saw the backups.

Two more changes came with the restore. The restored copy gets a new
version secret (§14), so the original's versions are refused rather than
waited for. And `open` refuses a directory that has files but no `MANIFEST`.

**What a backup is not.** On its own, a backup is on the same disk as the
engine, so losing that disk loses the backup too. Copies off the disk are
the next section. It is not point-in-time: a backup
holds one moment, and there is no log shipping to reach a later one. It is
not per tenant (decision 5). It is not replicated.

**Open.** Per-tenant backup, which waits for range delete.
Shortening the lock time, by linking fewer tables under the lock or by
retrying when a table disappears. A deterministic test of a compaction that
runs in the middle of a backup: today the real-disk test checks it with real
threads, and the sweeps only compact before a backup.

### Where "from scratch" stops

From scratch, because these are the subject of the project:

- the storage layer
- the indexes: attribute bitmaps, the search index
- the invalidation closure and the shape engine

Libraries, because building them teaches little about databases:

- async runtime, gRPC transport ([§7](#7-query-interface)), serialization,
  checksums, test tooling

Compressed bitmaps were left undecided here; #47 decided them: our own
containers, the storage layer's keys as Roaring's first level
([§14](#the-attribute-index)).

## 14. Structures above the storage layer

[§13](#13-storage-engine) describes a *storage layer*: an ordered key-value
store that makes bytes durable and keeps them sorted. It is not the engine —
the name "storage engine" is common for this layer, and misleading here, so
this document says storage layer. Nearly every structure this workload needs
is built **on top of** such a layer rather than instead of it — a graph
database also stores its graph in files. FoundationDB calls what sits above
its ordered key-value store *layers*; the idea is the same.

The useful question is therefore not which single structure to adopt. It is
which access patterns can be expressed as **key layout** — cheap, because
durability, replication and compaction then come free — and which need a **real
algorithm in memory**, which we have to build and maintain ourselves.

| Access pattern | Structure | Where the work happens |
|---|---|---|
| Product by id | key lookup | storage |
| Category listing by rank | ordered range scan | storage |
| One-hop edge traversal | range scan on an edge-prefixed key | storage |
| Breadcrumbs, category rollups | materialized path ([§6](#6-data-model)) | storage |
| Multi-attribute filtering, facet counts | inverted index over compressed bitmaps | memory; bitmaps persisted as values |
| Text search | the same inverted index, keyed by term | memory; bitmaps persisted as values |
| Registered shape results | dependency graph plus materialized views | memory |
| Inventory | counters behind a replicated log | consensus, not storage |
| Cart | open — plausibly memory-first with lazy persistence | undecided |

### Off-site backups

M8 ([#184](https://github.com/andrevnobre/commerce-db/issues/184)–[#189](https://github.com/andrevnobre/commerce-db/issues/189))
copies a finished backup to an S3 bucket, and restores from one. The
storage does not know about S3: the server passes a hook to the backup
schedule, and the hook uploads. Decisions, in the order they were taken:

1. **Object storage, through the S3 API, with the `object_store` crate.**
   The S3 API is the one most providers speak (AWS, Cloudflare R2, MinIO).
   Choosing another provider changes the endpoint and the credentials. The
   storage stays synchronous: the upload runs on the backup thread, through
   a small current-thread runtime inside the `offsite` crate.
2. **Incremental.** Tables and closed log segments never change and keep
   their names, so an object the bucket already has is not sent again. The
   shared objects live under `objects/`, shared by all backups. Each backup
   also sends its own files under `backups/<name>/`: the active part of the
   log, and its `MANIFEST`. The active part is never shared, because its
   bytes change with every backup.
3. **A backup in the bucket is finished when its manifest is there, and the
   manifest is sent last.** The same rule as locally (decision 3 in the
   backup and restore section). Each
   backup also sends a `REFERENCES` list of the shared objects it holds,
   before its manifest, so a finished copy always says what it needs.
4. **Deleting from the bucket is by the kept backups.** `collect(keep)` keeps
   the newest `keep` finished backups and deletes the rest, with the older
   unfinished copies. An object goes only when no kept backup lists it. All
   kept lists are read before the first delete; a kept backup without one
   stops the collection. Deletion runs manifest first, then the backup's
   other files, then the unreferenced objects, so a failure at any delete
   leaves every kept backup whole. A fault-injecting store fails each delete
   in turn to show it.
5. **A failed upload keeps the local backup and is retried.** The hook runs
   after every tick, including ticks that took no backup, so a failure is
   retried without new writes. Its error goes to `BackupStats::last_error`,
   the same place as a failed local backup. `last_error` holds the most
   recent failure: a successful upload clears it only if the backup and the
   prune of the same tick also succeeded.
6. **Only backups newer than the bucket's newest finished one are sent.**
   Sending an older one again would be undone by the collection, which keeps
   the newest ones, and the next tick would send it again. A backup whose
   send failed stays newer than the bucket's newest until a later one gets
   there, so it is retried.
7. **Restore downloads first, then restores as a directory does.**
   `restore --from s3://BUCKET/PREFIX/BACKUP --to NEW_DIR` downloads into
   `NEW_DIR.download`, which is removed afterwards. The download checks the
   manifest and the list before it writes anything, and the target must not
   exist. Objects are streamed to disk, so a large table is not held in
   memory on the way down.
8. **Credentials come from the standard AWS environment variables, never
   from a flag or a file.** The URL names only the bucket and the prefix. In
   CI the job gets short-lived credentials through GitHub's OIDC provider:
   the role trusts only `refs/heads/main` of this repository, and can touch
   only the `tests/` prefix of the test bucket. No long-lived key is stored
   in the repository.

The integration tests run against a real bucket
([#188](https://github.com/andrevnobre/commerce-db/issues/188)). They are
skipped without the bucket's URL, so forks and pull requests pass. The job
that runs them is on `main` only, because only `main` can assume the role.

**What an off-site backup is not.**

- It is not the same as a copy in another region. The bucket is in one
  region; a regional outage of the provider stops both the upload and the
  restore until it ends. Cross-region replication is the provider's feature,
  and the engine does not use it.
- It is not free. Each backup sends what is new, and the bucket keeps the
  objects the kept backups reference. Storage and requests are billed by the
  provider. No cost was measured yet.
- It is not a new kind of backup. It is one finished local backup, sent, so
  it holds the same single moment as the local one.
- It is not safe with two uploaders. The upload assumes one uploader per
  prefix at a time: two engines writing to the same prefix could delete each
  other's objects.
- Its upload reads each file whole into memory before sending it. The
  download streams. Large tables make the upload the first thing to fix.
- Its credentials are not checked by the engine. A wrong key shows as a
  failed upload, with the provider's error text.

**Open.** Streaming the upload. Measuring what a backup costs to send and to
keep. Per-tenant copies, which wait for range delete.

### Relationships do not need a graph engine

Every edge type in [§6](#6-data-model) is a **one-hop** lookup: this product's
variants, what was bought with this product, what this category contains. One
hop over an ordered key-value store is a range scan on an edge-prefixed key,
which is what a graph engine does for that case too, with more machinery around
it.

Deep traversal is what justifies a graph engine — shortest paths,
arbitrary-depth reachability, ranking computed over the graph — and commerce
read paths have essentially none of it. [§6](#6-data-model) already refuses the
one place it would otherwise creep in, by giving categories a materialized path
instead of generic traversal.

If a requirement for genuinely deep traversal appears later, that is a signal to
re-examine scope, not to bolt a traversal engine onto this one.

### Faceting is where the storage layer runs out

`color=red AND size=42 AND price BETWEEN 20 AND 50`, with counts per facet
value, is not a contiguous range under any single ordering. Keys can be sorted
by one attribute, never by three.

The structure that answers it is an inverted index: for each attribute value,
the set of product ids carrying it, held as a compressed bitmap (roaring bitmaps
being the standard). The query is an intersection of those sets; the facet
counts are the cardinalities of the intersections. That is bit manipulation over
compressed sets — an algorithm, not a scan.

The bitmaps are stored as values in the storage layer, keyed per tenant, per
attribute, per value; the intersection runs above it. That division is the
pattern for the whole lower half of the table above: **the storage layer stores
and replicates, the structure computes.**

[The attribute index](#the-attribute-index) below specifies it. This was
long the least specified part of the claim in
[§6](#6-data-model) that attributes are natively indexed.

### Search is faceting with terms

Text search is in scope ([§4](#4-scope-and-non-goals)) for the reason in
[§3](#3-the-problem): search is one of the surfaces that goes stale, and an
external search engine is a pipeline with its own lag, however fast we push to
it.

Structurally it is close to what faceting already needs. A term is one more
indexed value: for each term, the set of product ids containing it, held as a
compressed bitmap. A query combines term bitmaps and intersects the result with
the filter bitmaps; facet counts over a search result come from the same
arithmetic. Search and faceting are one index family, not two systems that
must agree.

Freshness follows from where the index is updated: in the write path, in the
same commit as the product change, rather than by a downstream consumer. A
search result is then as fresh as a product read, by construction rather than
by tuning a pipeline.

Search results are not materialized per query. The space of query strings is
unbounded, so there is no closure to maintain
([§7](#7-query-interface) rejects unbounded dependency sets for the same
reason). They are computed per request from an index that is always current;
bitmap intersection at catalog sizes is cheap enough for that to be the default,
and the benchmark harness has to confirm it.

In scope:

- tokenization and normalisation per tenant language
- term and prefix matching
- text combined with attribute filters and facet counts in one query
- ordering by a simple match score and registered sort keys (rank, price,
  recency)

Out, per [§4](#4-scope-and-non-goals): learned ranking, synonyms, typo
tolerance, personalisation, semantic or vector search. These are where search
engines spend years. A provider that needs them keeps a search engine for that
layer.

### The headline feature is the furthest thing from storage

Worth stating plainly, because [§13](#13-storage-engine) is the section that
draws attention: the invalidation closure
([§5.2](#52-correct-invalidation-by-construction-mechanism)) is not a storage
feature. It is a dependency graph over registered shapes plus the materialized
results of those shapes, and it is in-memory by nature. The storage engine is
where its inputs live, and contributes nothing else to it.

### Why this is not the multi-model trap

Postgres ships B-tree, hash, GiST, GIN, SP-GiST and BRIN over one storage
layer, and nobody calls it multi-model. What killed ArangoDB and OrientDB was
not carrying several structures; it was promising *arbitrary* queries across
all of them, which demands a planner that has to be excellent at everything and
ends up adequate at each.

The closed query surface ([§7](#7-query-interface)) removes that failure mode.
A finite set of known shapes means each shape gets a structure chosen by hand at
registration time, with nothing choosing at runtime.

### The catalog data model

The primitives of [§6](#6-data-model) are laid out as keys by the `catalog`
crate, which depends on `keys` and `storage` and is the only code that knows
the layout. It covers the records, their indexes and a low-level API to read
and write them. Typed writes with idempotency and the closure (#15, #12),
shapes (#10), the attribute index (#47) and `BOUGHT_WITH` are built on it
later. Nine
decisions shape it:

1. **Internal numeric ids, external ids at the edge.** Products, variants,
   categories and attributes get a `u64` id, allocated per tenant, and an
   index from the provider's id to it. An id appears in every edge and index
   key that names the record, in both directions, so a 36-byte UUID in its place
   would cost hundreds of megabytes across tens of millions of keys, and a
   provider changing its ids would rewrite them all. Internal ids never leave
   the engine: the API speaks external ids, at most 256 bytes, unique per
   tenant and record type, so no client comes to depend on internal ones.
   Reading by external id costs a second lookup, which materialized shapes
   (#11) take off the hot path.
2. **Record types are a pinned enum.** The second field of every key, after
   the space, is the record type; it names the schema of the rest, since
   fields carry no tags ([§13](#key-encoding)). The numbers are a
   `#[repr(u64)]` enum, so the compiler rejects a duplicate, and two tests
   pin them: one restates each number, the other each key's bytes. Changing
   a number by mistake then fails a test; changing one on purpose means
   editing the test, which shows in review. Retired numbers stay reserved.
   Index entries are record types too. One enum covers every space.
3. **Values are Protocol Buffers.** Serialization is a library
   ([§13](#where-from-scratch-stops)); the criterion was schema evolution.
   A positional format (`postcard`, `bincode`) breaks on the first added
   field; Protobuf skips unknown fields and defaults missing ones, for about
   a byte per field. Messages are declared in Rust with `prost`, with no
   `.proto` file or `protoc`, and are private on-disk structs, separate from
   the public types and from the wire messages of #13. There is no version
   byte: a change Protobuf cannot absorb becomes a new record type. Maps are
   ordered, so a value always encodes to the same bytes.
4. **A product is a family of keys under its id.** Every product has at
   least one variant, and price and stock live only on variants, so no read
   resolves "the product's price unless a variant overrides it". After the
   product id comes a pinned *part* field:

   ```
   (t, Product, p)                       header: title, status, attributes
   (t, Product, p, Variant, v)           SKU, variant attributes
   (t, Product, p, Variant, v, Price)    price
   (t, Product, p, Variant, v, Stock)    stock
   (t, Product, p, Category, c)          rank in category c
   (t, Product, p, Related, q)           position of q in p's block
   ```

   One document would make every `set_price` and `adjust_stock` rewrite the
   whole product and leave the closure to diff it
   ([§7](#writes-are-typed-domain-operations)); separate record types per
   part would scatter a product across the keyspace. The family keeps writes
   small and states what changed, and one prefix scan reads the product, in
   order. Variant ids are relative to the product, so a stock change names
   the product to invalidate without a lookup. `VARIANT_OF` is therefore the
   layout itself, not an edge record; its semantics in
   [§6](#6-data-model) are unchanged. A price is an amount in minor units
   and an ISO 4217 code, one per variant; stock is an `i64`, so that an
   oversold count can be represented, whether or not the write path allows
   it.
5. **Attributes have a per-tenant schema.** An attribute is declared before
   use with a type — enum, enum set, integer with a decimal scale, bool,
   text — and its name is its external id. Enum values get ids too, stored
   under the attribute, so a product stores `{attribute 3: value 7}`, a
   label renames in one place, and the future facet bitmaps have a compact
   key per value. Integers with a scale keep range filters exact. Schemas
   only grow for now: removing an attribute or changing its type waits for
   the facet index, the cheap way to find the products that use it. A
   variant's attributes override its product's.
6. **Categories: a record by id and two indexes.**

   ```
   (t, Category, c)                     record, with its path of ids
   (t, CategoryTree, root, …, c)        subtree = prefix scan
   (t, CategoryChildren, parent, rank, c)   menu order; roots under 0
   ```

   A breadcrumb is the record's path; a subtree is a prefix scan; children
   come in rank order. Keeping the record under its id means its key never
   changes. Ranks are not in the tree path, which would make reordering a
   menu rewrite a subtree. A tree is at most 16 deep. The parent is fixed
   by `put_category`; `move_category` rewrites the subtree in one batch and
   refuses a move under the category itself or a descendant.
7. **Edges are laid out per type, both directions from day one.**
   `IN_CATEGORY` is the product's `Category` part plus
   `(t, CategoryMembers, c, rank, p)`, which lists a category by rank, pages
   by cursor, and answers which products a category change touches.
   `RELATED_TO` is the product's `Related` part plus
   `(t, RelatedToRev, q, p)`, which answers which blocks show `q`. A
   block's order is in the value, since a block is small enough to sort on
   read, which spares a second ordered copy. A generic edge table would have
   needed that per-type copy anyway, and would keep edges away from the
   product's scan. Only direct membership is stored: a product in a
   subcategory gets no keys in its ancestors, which would make moving a
   category rewrite all their memberships; rollups belong to shapes and
   bitmaps. A block shows at most 100 products, never its own. The reverse
   indexes come before the closure that reads them (#12), so that the two
   directions agree from the first key written.
8. **One writer per tenant.** Some writes read before they write —
   allocating an id, finding the index entry a new rank replaces, moving a
   subtree — and the storage layer has no compare-and-set. Each write takes
   its tenant's lock, reads from a snapshot taken under it, and applies one
   batch; the system space has its own lock. Tenants do not wait for each
   other, and the storage layer already applies one batch at a time.
   Optimistic transactions in storage would serve several writer processes,
   which nothing needs yet; the storage file lock already rules out a second
   process.
   Since #136 the lock covers building the batch and putting it in line,
   not the sync; see *The tenant's lock is released before the sync*.
9. **Ids come from persisted counters and are never reused.** A counter per
   space and record type is written in the same batch as the record it
   allocated, and cached in memory under the lock. "Largest id plus one"
   would hand a deleted product's id to the next one, and a stale reference
   would then name the wrong product. Variant ids come from a counter in the
   product header, enum value ids from one in the attribute. Tenants are
   allocated the same way in the system space, with
   `(system, TenantByName, name)` as the name index.

The tests pin the format, then check consistency: a checker derives the
whole expected keyspace of a tenant from its primary records — product
families, categories, attributes, counters — and compares it, key by key and
value by value, with what is stored. It runs after every behavioural test
and after every step of random operation sequences, failed ones included,
which proves a refused write leaves nothing behind.

### The write path

[§7](#writes-are-typed-domain-operations) asks for writes as typed
operations, in atomic single-tenant batches, idempotent, and acknowledged
with a version. In the `catalog` crate, a request is
`{ idempotency_key, ops }` and `Catalog::apply` runs it. Eight decisions
shape it:

1. **Operations are data, applied inside the catalog.** `WriteOp` is an
   enum with one variant per change. It is what the gRPC layer (#13) will
   translate and what the closure (#12) will read to learn what changed.
   The idempotency record has to be in the same batch as the change, so it
   lives where the layout does; a separate crate would have needed a
   "write these bytes" escape hatch into the catalog. The single-operation
   methods stay as shortcuts for tests and for the engine, atomic but
   neither idempotent nor covered by the closure.
2. **A write reads its own writes.** Operations apply in request order, and
   each sees what the earlier ones wrote, so a request can create a product
   and place it in a category. The write keeps its pending puts and deletes
   in an ordered map, which every read consults first and every scan merges
   with the snapshot: RocksDB's `WriteBatchWithIndex`. The batch is built
   from the map's final state. A property test compares reads and scans
   with a model after every pending write. Forbidding dependencies within a
   request was simpler, and would have split "create and categorise" into
   two requests that are not atomic together.
3. **Only successes are remembered, by fingerprint.** The key is chosen by
   the client, required, and scoped to the tenant; scoping by calling
   service waits for service authentication, and will be a new record type.
   The record holds a SHA-256 of a canonical encoding of the operations and
   the per-operation results. A retry with the same key and fingerprint
   gets the stored results, marked `replayed`, and applies nothing; another
   fingerprint is a conflict and applies nothing. A failed request changed
   nothing, so running it again cannot apply anything twice; storing its
   error would only make a retry after the cause is fixed need a new key.
4. **Keys live 24 hours, and expire on read.** A record is valid for the
   window measured on read, so collection may lag without weakening the
   guarantee. Each request removes up to 16 expired keys of its tenant in
   its own batch, found through `(t, IdempotencyByTime, created_at, key)`;
   there is no background thread. Keeping keys forever grows the in-memory
   index without bound, about 15 GB a day at a thousand busy tenants, and
   keeping the last N per tenant makes the window shrink as the tenant gets
   busier. The clock is injectable so tests can expire keys.
5. **The version is an opaque token.** It carried the storage sequence
   number until #85 made it per tenant (see *Versions per tenant*), and is
   handed to clients as Protocol Buffers bytes, so what it holds can change
   without breaking them. Versions are only promised to compare within a
   tenant. A retry's version is the current one, not the original's: the
   original's is not known while the batch that records it is being
   built, and any later version shows the change too.
6. **Every change to a tenant's data is an operation.** Products, price,
   stock, availability, categories, the attribute schema, and `Link` and
   `Unlink` over an edge enum. Leaving category or schema changes outside
   would let writes skip the closure: a category rename changes every
   breadcrumb that shows it. Creating a tenant stays a direct, administrative
   call in the system space.
7. **Availability is a per-variant flag.** `SetAvailability` stores
   `(t, Product, p, Variant, v, Availability)` only for an unavailable
   variant; no key means available. Like the price, it has its own key,
   because it is a strict field and the closure should see it change alone.
   Pre-order and backorder are stock policies, not availability, and stay
   out of it.
8. **Stock decreases fail rather than oversell, unless told otherwise.**
   `AdjustStock` carries `allow_negative`. Without it, a decrease that would
   go below zero fails the whole request with `InsufficientStock`, so a
   checkout takes all its items or none. Increases always apply. The caller
   decides, because a correction from an ERP may legitimately go negative.
   A stored per-variant backorder policy can later become the flag's
   default. Every failure inside a request carries the index of the
   operation that failed.

The request stops at the durable batch. The closure runs right after it,
in the tenant's write order, like every write's; see
[The invalidation closure](#the-invalidation-closure).

#### The tenant's lock is released before the sync (#136)

The comparison (#121, #123, #126) found one tenant stuck at about 350
writes a second, against Postgres's 3,900–4,500. A timer around the
three parts of a write (laptop, 2026-12-10) showed why: 0.2–0.5 ms of
work under the tenant's lock, and 1.6–3.1 ms of sync, also under it.
Group commit (#88) let writes to *different* tenants share a sync, but
two writes to one tenant never waited at the same time. Five decisions:

1. **The lock goes once the batch is in line, not once it is durable.**
   A write reads, decides and builds its batch under the lock, hands it
   to the storage's queue (`Storage::submit`), and releases the lock.
   It waits for the sync (`Pending::wait`) outside. Writes that follow
   each other closely land in one group and share a sync. A leader
   running everyone's closures in one batch was the other way; it needs
   closures that move between threads, a change to every write's
   signature. Moving the reads out of the lock (optimistic, then
   validate) attacks only the 10–15 % that is work, and stays the next
   step if work becomes the ceiling.
2. **The batches in flight live in the catalog, per tenant.** A batch in
   line is not in the storage's snapshots yet. The tenant keeps its
   batches between "in line" and "durable", and a write reads through an
   overlay: its snapshot with those batches on top, newest last. The
   list is copied *before* the snapshot is taken, so a batch that leaves
   it in between is already in the snapshot. Readers never see the list:
   they see only durable writes, as before. A storage-level "pending"
   layer would have served every caller; only one needs it.
3. **A write returns in its turn, and the observer hears it then.** Each
   write takes a turn under the lock. It returns, and the observer
   (the kept answers' invalidation) hears it, only after every earlier
   write of the tenant has. So the observer still hears every version
   in order, one at a time. It no longer runs under the tenant's lock,
   which it never needed: the next write is not durable yet.
4. **A batch is chained to the one it may have read.** Sync order
   follows log order, so a write durable means every earlier one is. But
   a write can fail on its own: a full disk fails one batch of a group
   and lets the others go. So `submit` takes a link to the latest batch
   in flight, and the log writes a batch only if the one it links to was
   written; otherwise it fails the same way, unwritten. A write that
   changed nothing writes no batch, and fails if the one it read did. A
   failed batch leaves the list at once. Ids it took are skipped, never
   reused. Bulk writes (import chunks) are logged at once, not through
   the queue, so they first wait for the tenant's list to empty.
5. **Measured on the laptop first.** Price changes through gRPC, one
   tenant, three runs each: 336–363 a second at 64 clients before,
   7,040–7,285 after, p99 218–231 ms to 19–20 ms. The #121 peak (500 a
   second) acknowledges at p50 3.7–4.5 ms and p99 10–13 ms, where it
   fell 2–12 s behind; no stale read either way. See
   [benchmarks](benchmarks.md#one-tenants-write-ceiling-2026-12-10-136).
   The published Linux tables predate this, and are rerun with the next
   published batch.

### The built-in shapes

The first three shapes of [§7](#closed-at-request-time-open-at-deploy-time)
— `get_product`, `list_category_page`, `related_block` — are written by hand
in the `shapes` crate, before any DSL, so that materialization
([below](#materialized-answers)) and the closure (#12) are built against
something concrete and the DSL later has a
known target. Seven decisions shape them:

1. **A crate above the catalog's public API.** `shapes` depends on
   `catalog`, never on its layout. What the catalog had to add is a
   `Reader`: one snapshot of one tenant, with every read method on it.
2. **Every answer is read from one snapshot.** A listing reads the members,
   then each product; with a snapshot per read, a write landing in between
   shows up half-applied. Reading through one `Reader` rules that out, and
   gives each answer the version it reflects.
3. **Shapes are Rust types.** A `Shape` has a name, a parameter type and an
   output type, and evaluates against a `Reader`. Dispatch by name, for the
   wire (#13), can be added over them.
4. **Answers are storefront projections.** A variant's attributes come
   merged over the product's. A variant is *purchasable* when it is
   available, in stock and priced. A card's `price_from` is the lowest price
   among purchasable variants, or among all priced ones when none is, so a
   sold-out product still shows a price. A product page carries a
   breadcrumb per category. These rules live in one place instead of in
   every storefront, and they tell the dependency functions of #11 which
   fields an answer uses.
5. **Only active products are shown.** A draft or archived product has no
   page, no place in a listing and no place in a related block; to a
   storefront it is the same as a missing one, and both answer `None`.
   Admin views read through the catalog.
6. **Listings page by number, among visible products, over direct
   members.** Page numbers keep parameters bounded, so each page can be one
   materialized result in #11; a cursor would make the parameter space
   unbounded. Visibility is applied before the offset, so pages are full
   and stable. The cost is walking past earlier members on every call,
   which materialization takes off the read path. Products of subcategories
   are not listed, as membership is direct; a rollup would belong to the
   facet index.
7. **The minimum version is in the contract now.** Every answer takes an
   optional version from an earlier acknowledgement and fails with
   `NotYetVisible` if its snapshot does not see it. A fresh snapshot on a
   single node always does; materialized answers and replicas may lag, and
   the contract does not change when they arrive.

### Materialized answers

Each shape keeps its answers materialized and declares which writes affect
them (#11). The `shapes` crate's `Engine` computes an answer on its first
read, keeps it in memory, and drops it when a write changes something it
was made from. Eight decisions:

1. **An answer's dependencies are tags the shape declares while computing
   it.** A static function of the parameters cannot say which products are
   on page 3 of a listing; tracking the keys read is automatic but too
   coarse per field (a listing reads each product's whole family, so a new
   description would drop it) and follows the path rather than the result.
   Tags declared during evaluation are the hand-written dependency functions
   of [§7](#closed-at-request-time-open-at-deploy-time), evaluated alongside
   the shape, at a grain chosen by the code that knows what the answer
   shows. They are also what the invalidation stream of §7 would hand a
   provider's CDN, like surrogate keys, except computed by the engine. The
   risk is a forgotten tag, which leaves an answer stale silently, so an
   **oracle test** reads every answer after every random request and
   compares it with a fresh computation. Mutation checks confirmed it
   catches a dropped tag on either side (7 of 8; the eighth is equivalent:
   a variant with no price, stock or availability key does not change a
   card).
2. **A write's tags come from the keys its batch changes,** not from its
   operations. The `Tx` overlay already holds every key put or deleted, and
   the catalog knows the layout, so one translation covers every operation,
   present and future, including what an operation removes on the side (the
   memberships and related entries of a deleted product). A key says which
   record changed, not which field, so where one record holds fields that
   different answers show — a product header holds the title a card shows
   and the description only a page shows; a category record holds its name
   and its rank — the value before the write is compared with the value
   after. A key rewritten with the same value changes nothing, so an upsert
   that changes nothing drops nothing. `Catalog::apply_tracked` returns the
   tags with the acknowledgement; the translation runs under the tenant
   lock, against the snapshot the write read.
3. **Tags are named by external ids, at the grain answers show.**
   `Product(p)` is whatever a page shows of the product; `ProductCard(p)` is
   what a card shows and whether the product is shown at all; every card
   change is also a page change. `Related(p)` is the related list,
   `Category(c)` is what a breadcrumb shows (not the rank among siblings),
   `CategoryMembers(c)` is membership and ranks, and `Attribute(a)` covers
   enum value names, since attribute values are stored as ids. A listing
   depends on the cards of every member it walked past, not only of those
   it shows: hiding one shifts the pages after it. The category tree and
   children have no tag, because no shape reads them yet. External ids are
   what the shapes know, and what a CDN would be told; a not-found answer
   depends on the tag of the id it looked for, and the creation of that id
   changes it.
4. **Answers live in memory, never in storage.** They are derived; after a
   restart they are recomputed on demand. Persisting them would multiply
   every write by the answers it touches.
5. **Each tenant has its own budget, with least-recently-read eviction
   inside it.** A tenant with millions of products cannot push out a small
   tenant's working set ([§9](#noisy-neighbor-is-a-cache-problem-here)).
   The budget counts answers, not bytes, for now: a page and a card differ
   in size, but a count is enough to keep the bound and the fairness. A
   global cap over all tenants is not there yet.
6. **Lazy, with coalescing.** An answer is computed on its first read, not
   for every possible parameter. Reads of the same answer that arrive while
   it is being computed wait for it instead of computing it again, so a
   write that drops the busiest page does not set off a recomputation per
   reader ([§15](#15-behaviour-under-load)). A waiter that finds nothing
   after the wait, because the computation failed or its answer was not
   kept, computes its own.
7. **An answer computed before a change it missed is never stored.** A read
   at version 100 can finish after a write at 101 changed one of its tags
   and was invalidated while there was nothing to drop; storing it then
   would keep it stale until the next write to that tag. Each tag remembers
   the version of its last change, and an answer older than that for any of
   its tags is returned to its reader but not kept. The memory is bounded:
   past 16,384 tags the older half is forgotten and becomes a floor, below
   which no answer is kept.
8. **A kept answer reports the version it was computed at** — superseded
   by the closure's high-water mark, below.

### The invalidation closure

A write's closure is every answer it makes stale, in every shape (#12).
With tags it is a union: the tags the write changed, looked up in the
index from tag to answers. What #12 decides is when and where that runs,
so that no read after the acknowledgement sees an old value
([§5.2](#52-correct-invalidation-by-construction-mechanism),
[§8](#8-consistency-architecture)). Five decisions:

1. **The closure hangs off the catalog, not off one entry point.** The
   catalog takes an `Observer` and calls it for every write to a tenant,
   from the single place every batch goes through, whichever method made
   it: a request or a single-operation shortcut. The engine is that
   observer. No write path can skip the closure, by construction rather
   than by a rule each caller must remember — the argument of
   [§9](#isolation-is-structural) and of deriving tags from keys. Every
   tenant write now pays the tag translation, a few snapshot reads per
   changed key, and a write whose keys are not catalog records fails
   before its batch.
2. **It runs after the batch is durable and before the write returns, in
   the tenant's write order.** Until #136 the tenant's write lock gave the
   order; now each write's turn does (see *The tenant's lock is released
   before the sync*). So closures run in write order, one at a
   time per tenant, and a read that starts after the acknowledgement never
   gets an answer the write changed. Invalidating is in-memory work —
   index lookups and removals — small next to the durable write it
   follows, and the engine measures it (decision 5). The observer is
   called for every write, including those that change nothing an answer
   shows, and after the id counters are updated, so a panicking observer
   cannot make ids be reused.
3. **A kept answer is correct up to the tenant's last closure.** Because
   closures run in order, the version of the last one is a high-water
   mark: a kept answer that no closure dropped is correct at it, whatever
   version it was computed at. Answers are reported at that version, so
   read-your-writes — a read that must see the write its caller just
   made — is served from a kept answer whenever the write did not change
   it, instead of recomputing on every read after a write.
4. **Drop, do not recompute — for now.** Recomputing the closure's answers
   before the acknowledgement makes a write's latency proportional to its
   closure (a price shown on 200 listings recomputes 200 pages);
   recomputing hot ones after it in the background changes only the
   latency of the first read after a write, never correctness, and that
   read is already coalesced. Whether that first read is a problem is a
   question for the benchmarks (#14), not something to build ahead of
   them.
5. **A closure that fails halfway drops every answer of its tenant.** If
   the process dies after the write, the answers die with it: they live in
   the same process, and after a restart everything is recomputed from the
   storage, which has the write. The case that is left is a closure that
   panics without killing the process: some answer it should have dropped
   may remain, and the client's retry would find the stored outcome and
   be replayed with no closure at all. So on a panic the tenant's answers
   are all dropped, and no answer computed before that write is kept
   afterwards, before the panic goes on. The engine reports, per write,
   how many closures ran, the largest one, the time spent in them, and
   how many times a tenant was cleared — what #14 needs to measure the
   closure.

### The wire protocol

The engine is served over gRPC (#13) by the `server` crate, with the
contract in `crates/server/proto/commerce/v1/commerce.proto`. Eight
decisions:

1. **One typed method per built-in shape.** `GetProduct`,
   `ListCategoryPage` and `RelatedBlock`, each with its own request and
   response, rather than one generic `Answer(shape, params)`. The callers
   integrate from typed code ([§7](#wire-protocol)), and a method per
   shape is what makes the generated code, and the SDKs over it, typed; tracing and metrics per method work
   unchanged. Shapes registered through the DSL cannot each have a method;
   they will need a generic call beside these, decided with the DSL.
2. **Services follow the callers of [§7](#how-applications-connect).**
   `Storefront` reads, `Writes` applies requests, `Invalidations` streams
   changes, `Admin` creates tenants and sets their settings ([Tenant
   settings](#tenant-settings)) and credentials. A role maps to services
   ([Credentials and roles](#credentials-and-roles)): a storefront
   backend gets `Storefront` and nothing else.
3. **Every request names its tenant, by name, in a field.** A field is in
   the contract and in the generated code; a header is easy to forget and
   invisible in the types. The server resolves the name once and caches
   the id: tenants are never renamed or deleted.
4. **The wire has its own types.** Answers are the shapes' projections,
   writes are the `WriteOp`s of [§14](#the-write-path), and both are
   converted explicitly to and from the engine's types, which stay free to
   change. Versions travel as opaque bytes. Enums start with an
   `UNSPECIFIED` zero, which is refused, so a client that forgets a field
   gets an error rather than a default status. The package carries the
   version, `commerce.v1`; an incompatible change is `commerce.v2`, served
   beside it for a while.
5. **Status codes say what to do next.** `UNAVAILABLE` (storage failure, a
   version not yet visible) is worth retrying — a write with the same
   idempotency key, so it applies at most once. `INVALID_ARGUMENT`,
   `NOT_FOUND`, `ALREADY_EXISTS` (including a reused idempotency key) and
   `FAILED_PRECONDITION` (insufficient stock) fail the same way again.
   Which operation of a request failed, and the stock an oversell found,
   travel in the status details as an `ErrorDetail` message, in the form
   every gRPC library reads: a `google.rpc.Status` holding it in an `Any`.
   The first version put the message there raw, which tonic passes through
   untouched but a Go client rejects, turning the status into `INTERNAL`
   and losing the do-not-retry signal; a Go client written against the
   server found it, and a test now checks the wire form.
6. **The invalidation stream is in the contract, not served.**
   `Subscribe(tenant, after)` streams, per write, its version and the tags
   it changed — the tags of [§14](#materialized-answers), which is what a
   CDN's surrogate keys need — or a `reset` when the stream cannot say
   what changed and the subscriber must drop everything. Until it is
   served it answers `UNIMPLEMENTED`. Resuming `after` a version needs
   recent closures kept, which is the part to design when it is served.
7. **Compiled at build time with protox, generated code not committed.**
   protox is a protobuf compiler in Rust, so building needs no `protoc` on
   the machine or in CI; the `.proto` is the source of truth, and the
   generated code cannot drift from it.
8. **The synchronous engine runs on tokio's blocking pool.** A write waits
   for its sync, milliseconds on a durable log
   ([§17](#the-write-to-visible-probe)); on tokio's own threads that would
   stall every connection they serve. Each call moves to the blocking
   pool, at a few microseconds' cost.

What this version left out: credentials, added in M4
([Credentials and roles](#credentials-and-roles)); deadlines, since work on
the blocking pool cannot be cancelled halfway; bulk import, a client
stream of its own ([§7](#bulk-import-is-a-separate-path)); and the
inspection API.

### Client libraries

Writing clients against the server in Rust and in Go (#34) showed that the
generated code alone is a poor way in: a hundred lines to connect, load a
product, read it back and sell a unit. Some of that weight is gRPC's —
channels, `oneof` wrappers, pointers for optional fields — and some was
ours. Five decisions:

1. **The protocol stays small; ergonomics live in client libraries.** The
   wire contract carries the guarantees — atomic requests, idempotency
   keys, versions — and changes rarely, under the rules of a stored
   format. Convenience belongs to an SDK per language, where it can change
   freely. This revises [§7](#wire-protocol)'s premise that providers
   integrate from generated code: they integrate through an SDK, and the
   generated code is the escape hatch underneath it.
2. **Links are flat operations.** `LinkCategory`, `UnlinkCategory`,
   `LinkRelated` and `UnlinkRelated` replace `Link` and `Unlink`, each a
   `oneof` of edges: three levels of nesting for "put this product in that
   category". A breaking change to `commerce.v1`, made while nothing
   depends on it; the old field numbers and names are reserved.
3. **No single-operation RPCs.** Every write goes through `Apply`, so every
   write is a request with a key, a version and one code path on the
   server. `SetPrice(sku, price)` exists, in the SDK, as one line over
   `Apply`.
4. **The SDK makes the guarantees free, not optional.** In the Go SDK
   (`sdk/go`, the first, for the providers' most likely language):
   - one connection serves many stores, and a `Store` names its tenant
     once;
   - a write without a key gets a random one, and the SDK's own retries on
     `UNAVAILABLE` resend it, so a write applies at most once however the
     network fails — the caller passes its own key, such as an order id,
     to cover its own retries;
   - a `Store` remembers the newest version it has seen and sends it with
     every read, so read-your-writes needs no code. It is on by default:
     on one node a fresh snapshot always sees an acknowledged write, so it
     costs nothing, and where it will cost — replicas — it is the
     guarantee [§10](#read-your-writes-is-the-failure-mode-users-actually-notice)
     says users notice. Keeping the newest version means comparing two,
     which the protocol does not offer; the SDK reads the sequence number
     inside the token, which it may because it ships with the server, and
     other clients must not;
   - errors arrive typed: the code, whether a retry can help, the failed
     operation's index, and an oversell's stock.
5. **SDKs live in this repository and run in its CI.** `sdk/<language>`,
   with the generated code committed — Go expects it, so `go get` works —
   and CI checks it against the contract, then runs the SDK's tests
   against a real server. Go first, then TypeScript (#36); other languages
   use the generated code.

The TypeScript SDK (`sdk/ts`) has the Go SDK's behaviour, with three
choices of its own:

- **Generated by protobuf-es and Connect-ES**, as JavaScript with
  declarations rather than TypeScript, so the sources and tests run under
  Node's type stripping with no build step; `npm run build` compiles the
  package.
- **Plain objects with numbers.** protobuf-es maps 64-bit integers to
  `bigint`, which templates, JSON and React props handle badly. The SDK
  converts prices, stock levels, ranks and positions to `number`, exact up
  to 2^53, and refuses rather than rounds anything beyond. Marking those
  fields `jstype = JS_NUMBER` in the contract would have been the place
  for it, but protobuf-es honours only `JS_STRING`. Scaled integer
  attributes stay `bigint`: with 18 decimal places they can exceed 2^53.
- **No linter beyond the compiler.** `tsc` in strict mode with
  `noUncheckedIndexedAccess` is the check; a linter is a dependency to
  add when there is a style to enforce.

Facet counts and search (#53) reach the wire as two more `Storefront`
methods, `FacetCounts` and `SearchProducts`, and the SDKs as
`FacetCounts`/`Search` (Go) and `facetCounts`/`search` (TypeScript), with
read-your-writes like every read — they are never stale on one server,
and the contract is the same for when reads come from replicas. Four
decisions:

- **Filters, facets, counts and sorts are `oneof`s of small messages,**
  mirroring the engine's types one for one: each kind carries exactly
  what it needs (only price sorts name a currency), a client cannot send
  a combination that means nothing, and a new kind is a new field number.
  One message with a `kind` and every field would have left the server to
  check what the `oneof` already guarantees.
- **Open bounds are `optional`,** so "no minimum" is told from "minimum
  0", which is a price. An absent sort is relevance; an absent category
  searches the whole catalog.
- **The SDKs build them for the caller.** Go keeps the generated messages
  as its types, as for answers, with constructors —
  `Values("size", "M")`, `PriceUpTo("BRL", 5000)`, `PriceBands("BRL",
  5000, 10000)`, `SortByLowestPrice("BRL")` — so an open bound is never
  written as a nil pointer by hand. TypeScript has plain tagged objects
  (`{ kind: "price", currency: "BRL", max: 5000 }`, `{ lowestPrice: "BRL" }`)
  with numbers, converted at its edge.
- **The engine's `computed` statistic is on the wire,** in `EngineStats`,
  for the inspection tools: reads of shapes never kept.

### The inspection API

Operators get a closed set of read-only questions instead of ad-hoc
queries ([§7](#inspection-replaces-the-ad-hoc-query)), as an
`Inspection` service (#38). Five decisions:

1. **Six questions.** List tenants; list a tenant's products, categories
   or attributes by id, a page at a time; show one record's stored keys;
   explain an answer; list recent closures; report statistics. None takes
   a key range or a predicate: the caller names a record or a kind, never
   bytes, so the service cannot grow into a query language.
2. **A record is shown as its keys.** Its own family and the index entries
   that point to it — a product's variants, prices and stock, its external
   id and SKU indexes, its category memberships, the related blocks that
   show it — each key printed as a tuple from the layout,
   `(t7, Product, 1, Variant, 2, Price)`, and each value decoded from the
   stored message. It is the data model of this section made visible, and
   the first thing to look at when an answer looks wrong. A category's
   members are listed up to 200. Beside the keys comes the record as the
   catalog holds it — a product with drafts included, stock and
   availability per variant, memberships with ranks — because an admin
   view must show what the shapes hide, and admin views read through the
   catalog ([§14](#the-built-in-shapes), decision 5).
3. **Explaining an answer may compute it.** If the answer is kept, its
   version and tags come from the kept copy, without counting as a read;
   if not, it is computed from a fresh snapshot and not kept, so asking
   never changes what the engine holds.
4. **The engine keeps each tenant's last 64 closures**: version, tags
   changed, answers dropped, time taken. Enough to watch a write drop what
   it should; the invalidation stream will need its own retention, decided
   when it is served.
5. **Every call is logged** to standard error with the tenant and what was
   read, until credentials exist to name the caller and give inspection
   its own role (both done since: see *The inspection audit*, below). The SDKs put it on a separate `Inspector`, so code that
   only reads shapes never sees it.

### The demo store

An example application (`apps/demo-store`, #37) shows the engine's promise
on screen, in the stack a storefront developer recognises: Next.js on
Node, through the TypeScript SDK. Four decisions:

1. **Three areas in one app.** Store (what a shopper sees, through the
   shapes), Manage (forms over typed writes) and Inspect (the inspection
   API) side by side, so a price changed in one tab is visible in the next
   page of another, and the write's closure is visible in the third.
2. **Read-your-writes across requests by cookie.** A `Store` in the SDK
   lives for one request; the version of each visitor's latest write goes
   in a cookie and is sent as `atLeast` with every read — the session
   consistency of [§10](#read-your-writes-is-the-failure-mode-users-actually-notice)
   done the way a real storefront would.
3. **Navigation comes from inspection, for now.** The shapes answer about
   a product or a category, never which ones exist, so the category menu
   takes the ids from the inspection API and each parent from the
   listing's breadcrumb, which the engine keeps. A storefront would use a
   menu shape, which does not exist yet; the app says so.
4. **Manage reads through inspection, not the shapes.** Editing needs what
   the shapes hide — drafts, stock per variant, ranks — which
   `GetRecord` returns. Each form is one request; the page reports its
   results and version, or the error's code and message.

M2 added a search box on every store page and facet filters on the
category page (#54). Filters are query-string parameters, so a filtered
page is a link; ticking one makes the category's products a search of it
and its subcategories in the merchant's order, with the facet counts
over the result, and an untouched category keeps its listing with the
counts beside it. Price bands are cut at R$ 50, 100 and 200, values of
the index's own series, so they cost no edge scan. Answers computed per
read say so where kept ones link to what they are made of.

M6 added a side-by-side page (#127): the same catalog in the engine and
in the typical stack, one price change sent to both, each surface
watched on each side ([§17](#the-side-by-side-demo)).

### The attribute index

The first structure of M2 (#47): for each enum and bool attribute value,
the variants that carry it, as posting lists kept in the write path, so
that a filter is an intersection of sets rather than a scan. Facet counts
(#49) and search (#52) are built on it. Four decisions:

1. **Persisted, in blocks, in the same batch as the write.** A list is
   cut by the high bits of its document numbers into blocks of 65,536,
   and each block is one key, `(t, Postings, family, …, block)`, whose
   value is the block's set. The write that changes a product writes the
   blocks it changes in the same atomic batch, so the index is as durable
   and as fresh as the product, the database opens without rebuilding
   anything, and the storage layer will compact it in M3 like any other
   key. Rebuilding an in-memory index at open would have been simpler and
   made writes cheaper, but would make opening slower as catalogs grow,
   keep the whole index in memory — the limit M3 exists to remove — and
   need an oracle of its own. Persisted, the index is derived from primary
   records like every other index entry, so the consistency checker
   (*The catalog data model*) checks it after every step of the random
   tests, from code written apart from the write path's. The cost is
   write amplification: a changed block is rewritten whole, at most 8 KiB.
2. **Our own containers, in the `postings` crate.** Roaring has two
   levels: blocks by high bits, and within a block a sorted array of the
   low 16 bits up to 4,096 ids or a 65,536-bit bitmap past that. With one
   key per block, the storage layer's ordered keys are the first level,
   so what remains is the containers and their intersection, union,
   difference and count — a few hundred lines, tested against a
   `BTreeSet`, on the hottest read path, and the kind of structure this
   project exists to build ([§13](#where-from-scratch-stops)). The
   `roaring` crate would have wrapped every block in a one-container
   bitmap with its own header. Run-length containers, Roaring's third
   form, are left out until a measurement asks for them. Containers are
   always in canonical form, so equal sets encode to equal bytes and the
   checker can compare blocks byte for byte.
3. **The document is the variant, folded into products.** A product with
   a red M and a blue L must not match "red and L", nor "red and under
   R$ 50" when only the blue one is that cheap. Indexing products by the
   union of their variants' values gets that wrong whenever a filter
   crosses variants, which a storefront shows as a product without the
   option the shopper picked. So each variant gets a document number,
   allocated per tenant when it is created and never reused, and carries
   its product's attributes with its own over them, as the shapes show
   them. `(t, Documents, chunk)` maps each document to its product, 1,024
   to a key, which folds a set of documents into products. The cost lands
   on counting: a facet count is an intersection folded and counted, not a
   cardinality, which #49 measures. Changing a product attribute rewrites
   the lists of all its variants.
4. **Visibility is two lists, not a filter on what is indexed.** Every
   variant is indexed whatever its product's status, and two system lists
   say which are shown: `Active`, whose product is active, and
   `Purchasable`, whose variant is available, in stock and priced — the
   rules of the built-in shapes. A storefront query always intersects with
   `Active`; `Purchasable` is a parameter, for stores that hide what is
   sold out. Indexing only active products would make publishing or
   archiving a product rewrite every list it is in; as a list, it is one
   bit per variant. Stock changes on every sale but crosses zero rarely,
   and only a crossing writes to the index.

The index is derived from the product families a write touches: their
entries before the write are compared with their entries after, and only
the difference is written. No operation has index code, and a write that
leaves the entries alone writes nothing to the index. Prices and integer
attributes are in it in a form of their own, for range filters (below);
text attributes are not: terms (#51) need a structure of their own.

A variant written before the index has no document number, and a write to
its product is refused as corruption: data from v0.1.0 has to be loaded
again. Nothing runs that data in production, so a migration was not worth
writing.

Measured with the probe ([§17](#the-write-to-visible-probe)), in memory at
500 writes a second, the median acknowledgement went from 24–26 µs to
28–30 µs: the cost of reading a product's family before and after each
write.

### Range filters

"Price between R$ 20.00 and R$ 50.00", and the same over integer
attributes such as a weight (#48). One posting list per value, as for
enums, would make a range the union of hundreds of lists. Four decisions:

1. **Bands and ordered keys, both.** Each document's value is a key of
   its own, `(t, Ranges, field, value, document)`, so the documents
   between two values are one range scan; and the values are cut into
   bands, each a posting list, `(t, Postings, field, band, block)`. A
   query reads the bands wholly inside its bounds as sets and scans the
   ordered keys only in the band at each end, so it is exact and never
   scans more than two bands, however wide it is. A write moves a
   document's value key whenever the value changes, and its band only
   when the value crosses a band's edge, as stock only touches
   `Purchasable` when it crosses zero. Bands alone are exact only at
   their edges. Ordered keys alone make "under R$ 1,000" a scan of almost
   the whole catalog, and leave nothing to count price facets (#49) from
   but a scan. A bit-sliced index — one list per bit of the value — is
   exact at a fixed cost, but a price change rewrites a block per bit that
   flips, on the write this project makes most, and every query reads all
   the slices.
2. **Bands at every number of two significant digits, fixed** (since
   #139; the 1-2-5 series before). Boundaries at 1, 2, …, 9, 10, 11, …,
   99, 100, 110, …, 990, 1000, 1100, … of the stored integer, mirrored
   for negatives, with zero a band of its own: 9 bands below 10, then 90
   a decade. Scales are powers of ten, so the series is the same in a
   price's cents or a weight's grams. A fixed series means nothing to
   configure and nothing to rebuild when a store changes its mind. The
   bands a storefront shows are a query parameter of the facets (#49),
   not the index's: any boundary is whole bands plus a scan at the ends.
   Shops cut at round numbers (R$ 50, 150, 250, 400), and each of those
   is an edge here, so their filters and facet bands are sets alone.
   With 1-2-5, R$ 200–400 sat inside one band, 200–499.99, and every
   facet count scanned that band for the whole shop: 62 % of the
   benchmark catalog's prices, to count one category's 84 variants
   (#139). Where an edge is not on the series, the scan is of a band
   1/90th of a decade wide, so the worst case shrank too. The cost: a
   price change crosses an edge more often (each crossing rewrites two
   band blocks), and a wide query spans more bands. So each value is
   also in a **wide band** of the 1-2-5 series, `(t, Postings, field,
   1, band, block)` beside the fine `(…, field, 0, band, block)`: every
   1-2-5 edge is a fine edge, so a query reads the wide bands wholly
   inside its bounds and the fine bands only between them and its ends.
   "Under R$ 50" reads about 11 lists, not 229. A price change writes
   the wide list only when it crosses a 1-2-5 edge.
3. **A price is a variant's, in its currency.** The currency is in the
   key and a query names one, so R$ 50 is never compared with US$ 50;
   unpriced variants are in no range. A price is matched on the variant,
   like every other filter of the index, so "size G under R$ 50" does not
   match a T-shirt whose P is R$ 40 and whose G is R$ 60, which a
   product's lowest price would.
4. **Bounds are inclusive, optional, and in the stored unit.** `min ≤ v ≤
   max`, either bound left open: "up to R$ 50" includes R$ 50.00, and with
   integers, "below R$ 50" is `max = 4999`. Bounds are in the unit the
   value is written in — minor units for prices, the scaled integer for
   attributes, whose scale never changes — so they are exact and need no
   rounding rule; decimals are for the SDKs, which know the schema.
   `min` above `max` gives an empty result, not an error: a slider passes
   through it.

The query is checked against a brute force over the products as written,
with bounds on, beside and between the values and the band edges.
Planting nine bugs — edges read whole, an exclusive upper bound, a
boundary off by one, stale value keys — every one was caught, and one
only by the brute force.

Measured with the probe, alternating builds, the median acknowledgement
went from 28 µs to 29–30 µs.

### Where search and facet counts spend their time (#139)

The comparison (#123) left the engine at 1,400 facet counts and 1,600
searches a second on the Linux machine, where Elasticsearch did
3,400–9,000. A profile on a laptop had put most of the waiting on the
block cache's shard locks, and #139 was opened for that. Measured
first (laptop, 2026-12-10, the engine alone):

- 256 shards instead of 16 changed nothing, and hits under a read lock
  with no LRU update — the best a cache fix could do — gained 0–6 %.
- The server used 11 of 12 cores. #123 had seen 4–5 because the stack's
  Docker VM shared the laptop. With every core busy, a thread waiting
  for a lock would wait for a core anyway: the lock was where the queue
  showed, not what limited it.
- Throughput was cores ÷ CPU per request: on Linux, 8 cores ÷ 5.7 ms
  per facet count = 1,400 a second, the measured ceiling.

So #139 became "less CPU per request". Six decisions:

1. **The block cache stays as it is.** The measurement above is the
   reason; a CLOCK cache with read-locked hits is more code for at most
   6 %.
2. **Finer bands, not a smarter scan.** About 85 % of a facet count was
   the price bands' edge scans (*Range filters*, decision 2). Reading
   the values of only the category's documents from their products,
   when that reads fewer keys than the band, was tried first: +36 %,
   and slower than the scan for wide categories, as reaching a product
   is a seek in every table. Bands at two significant digits made the
   benchmark's edges whole bands: +160 %, and the per-product read then
   added nothing, so it was dropped. Per-document values kept apart
   (Lucene's doc values) would be the general answer, for edges off the
   series too; at a band 1/90th of a decade wide, they are not needed
   yet.
3. **The layout change is refused, not migrated.** A tenant record
   carries `index_format` (0 before #139; 1 for the fine bands alone, on
   `main` between PR #147 and the wide bands; 2 since); the server refuses
   to open a directory with an older tenant and says to load the data
   again. Old band lists would answer for the wrong bounds without an
   error, so silence was not an option. A rebuild on open would be code
   that runs once per user, as decided for v0.2.0's format (*Storage*);
   the project is pre-1.0 and its one store is seeded by a script.
4. **A card reads a summary, not a product.** Search, listings and
   related blocks built each card from a whole product: every key of its
   family, the names of every attribute value, a record per category and
   a header per related product — to show a title, a lowest price and
   whether it can be bought. `Reader::summary` reads the family once and
   decodes only the header and the variants. Free cards would have made
   search 3 times faster; the summary gave about 10 %, and cold
   listings and related blocks 20–35 %, because what is left is the scan itself.
5. **What is left is the storage's cursor.** Positioning a cursor in a
   table decodes the whole block into a vector of entries, in every
   table of the scan, to read one or two keys; a search pays it for the
   postings of each word and for each of its 24 cards. Decoding lazily
   from the nearest restart point, as LevelDB's block iterator does, is
   the next step, measured but not built here.
6. **Wide bands beside the fine ones, after the Linux rerun.** The
   rerun of the engine's units showed the freshness probe's reads
   costing a third more CPU. The probe's catalog has prices from 1 to
   10,000, and its facet bands cover the whole shop: about 280 fine
   band lists, united two at a time, copying the growing result each
   time. Uniting each block's containers in one pass halved that; wide
   bands of the 1-2-5 series (*Range filters*, decision 2) removed the
   rest: on the laptop, the probe catalog's facet counts went from
   897 µs back to 249 µs (270 µs before #139), and the benchmark
   catalog's from 1.15 ms to 0.84 ms. Under 64 clients, the probe
   catalog's facet counts stay at half of v0.6.0's on the laptop: each
   seek decodes a whole block of the small fine band keys, and every
   core updates the shared block's reference count for each entry. That
   is decision 5's cost again, and #148's to remove.

### Facet counts

`facet_counts` (#49), the first shape read from the attribute index: for
a category and the filters a shopper has ticked, how many products carry
each value of each facet. Five decisions:

1. **Disjunctive counts of products, matched per variant.** Filters on
   one attribute are a union of its values, filters on different
   attributes an intersection. A facet is counted against every filter
   but its own — a price facet against every filter but the price — so
   with M ticked, P still shows how many products ticking P would add
   rather than 0. A product counts for a value if one of its variants
   has the value and passes the other filters, so the documents are
   folded into products after the intersection, never before. Only
   active products count, and, when asked, only purchasable variants.
   Values with no products are left out, except a value the facet's own
   filter ticks: an attribute shared across categories would otherwise
   list sizes a category has none of, and a ticked value must stay where
   the shopper can untick it. Band facets list every band.
2. **Facets are named in the request.** A storefront asks for the facets
   it shows; nothing in the schema marks an attribute as a facet. Every
   enum, enum set and bool would have listed attributes no store filters
   on, and a declared flag is one more field and one more schema change
   for what the page already knows. The request bounds the answer, at
   most 32 facets.
3. **A category is a list in the index.** `(t, Postings, Category, c,
   block)` holds the documents of the products directly in `c`; a
   category with its subcategories is the union of its subtree's lists,
   found by the materialized path at query time. A product's categories
   are in its family, so the before/after diff of the index keeps the
   lists with no new write code; a rank change writes nothing, and
   moving a category in the tree changes no list. Walking the members of
   every category in the subtree and reading each product's variants
   would cost a read per product per request.
4. **Band boundaries come with the request.** `price: [5000, 10000,
   20000]` gives "up to R$ 49.99", "R$ 50–99.99", … Each band is whole
   index bands plus the scans at its ends (*Range filters*), so any
   boundaries work, and boundaries on the index's series (every number
   of two significant digits, since #139) cost no scan at all. The
   index's own bands would have fixed the store's choice of
   bands to the series.
5. **Computed per request, never kept.** An answer depends on every
   product in the category's subtree; kept, it would need either a tag
   per product — the unbounded dependency set §7 rules out — or a coarse
   tag that almost every write to those products fires, dropping the
   top categories' counts about as often as they are read. The index is
   the state the write path keeps fresh; counts derived from it per
   request are fresh by construction, with nothing to invalidate. Shapes
   say whether the engine keeps them (`Shape::KEPT`), and the engine
   counts reads of the ones it does not. This answers the open question
   of whether facet counts are precomputed: the bitmaps are, the counts
   are not.

Measured with `cargo run --release -p shapes --example facets_and_search`, in
memory, on 20,000 products of five variants (100,000 documents) in ten
leaf categories under one root, six facets per query: the median was
3.9 ms for the root with no filters, 1.4 ms with three filters, and
0.85 ms for one leaf; at 2,000 products, 0.47 ms, 0.37 ms and 0.2 ms.
Cutting the weight bands at values off the series added 5.7 ms at
100,000 documents, the scan of the edge bands over the whole tenant — a
store with many integer facets cut off the series would want a finer
series (*Range filters*, decision 2).

The first measurement was 35 ms, and the profile was not the
intersections. A third was the fold: `(t, Documents, chunk)` was a
protobuf map of a thousand entries, and a category's documents touch
every chunk, so every request decoded a hundred thousand map entries; it
is a packed list indexed by offset now, which decodes in microseconds.
Most of the rest was building sets one id at a time from scans and
folds that return ids out of order; a set is built from a sorted list
now. Neither format had been released.

### Text analysis

The `text` crate (#50) turns product text and query text into the same
terms: NFC normalization, a split at every character that is not a letter,
a digit or a combining mark, lower-casing, accent folding, plural
stemming, and a 64-byte limit per term. It is pure — no storage — and the
term index (#51) and search (#52) are built on it. Four decisions:

1. **Unicode decomposition from a crate, not a table.** Folding
   decomposes each character and drops the combining marks, with
   `unicode-normalization`, and maps the handful of letters that have
   nothing to decompose into (ß, æ, œ, ø…). A hand-written table of
   accented letters would pass anything it missed through unfolded and
   unnoticed; Unicode's own decomposition covers every script and text
   that arrives already decomposed, which macOS produces. "From scratch"
   stops at the storage layer ([§13](#where-from-scratch-stops)), and the
   value here is in the index, not in a table of accents. Folding makes
   some words equal — "avó" and "avô" — which a catalog almost never
   minds.
2. **Stopwords stay in the index; a query drops them when it has other
   words.** With bitmaps a list as common as "de" costs little, and names
   made of stopwords ("The Who", "Para Ti") stay searchable. A query for
   "camiseta de algodão" would otherwise need "de" in the product's text
   to match; dropped from the query, it matches "Camiseta Algodão". A
   query of nothing but stopwords keeps them.
3. **Plural stemming only.** A handful of Portuguese and English plural
   rules — "botões" to "botao", "azuis" to "azul", "batteries" to
   "battery", "camisetas" to "camiseta" — and none of a full stemmer's
   suffix stripping, which in Portuguese makes "calças" and "calçado", or
   "bolsa" and "bolso", the same word: a wrong product on the first page.
   A rule's mistake ("lápis" left alone, "stores" to "stor") is harmless
   when the query goes through the same rule; only collisions between
   words a store sells hurt, and plural rules rarely make them. The rules
   read the folded word, except the "ões" family, which needs the tilde
   to tell "botões" from "shoes", so every rule's result is a fixed point:
   a stored term analyzed again is itself. The word a shopper is still
   typing is folded but not stemmed, so "camis" stays a prefix of
   "camiseta".
4. **One analyzer for both languages, with a version.** Only the plural
   rules differ between Portuguese and English, and running both on every
   word is harmless for the same reason as above; Brazilian catalogs are
   full of English words anyway. So there is no per-tenant language, and
   nothing to rebuild when a setting changes. The rules still will
   change — a new rule, a third language — and terms are stored, so the
   crate carries a `VERSION`, and the term index will keep terms under it
   and switch versions only once a new one is complete (#51).

Tested by example in both languages and by properties: analyzing a term
again changes nothing, NFC and NFD text give the same terms, every term is
lower-case, folded and alphanumeric, a finished query has the terms of the
same text as a product minus stopwords, and a prefix being typed is a
prefix of the finished word. Ten planted bugs were all caught.

### The term index

The terms of *Text analysis* in the attribute index (#51): for each term,
the documents whose text carries it, kept by the same before/after diff
as every other list, so search is as fresh as a product read. Four
decisions:

1. **Searchable text, kept by field.** A document's terms are its
   product's title and description, the text attributes of the variant
   over its product's, and the variant's external id — a SKU staff
   search for. Each term's list is kept per field, `(t, Postings, Term,
   version, term, field, block)`, so that search (#52) can weigh a title
   above a description ("camiseta" in a title is a T-shirt; in a
   description it may be "goes with a T-shirt") or search SKUs alone.
   One list per term would have been fewer keys and made weighting
   impossible without a rebuild.
2. **Enum value names through a dictionary, not copied.** Shoppers type
   colours ("camiseta vermelha"), so value names must be searchable. But
   the index follows product families, and renaming a value touches
   none: copying names into documents would need a rename to rewrite
   every product with the value. Instead `(t, ValueTerms, version, term,
   a, v)` maps each term of a value's name to the value, and a search
   reads that value's own posting list, which the attribute index
   already keeps. A rename rewrites a few dictionary keys and no product.
3. **The keys are the term dictionary, and they carry the analyzer's
   version.** Terms sort as strings and are encoded byte for byte, so the
   terms a prefix starts are one prefix scan over the keys, with no
   separate dictionary. `text::VERSION` sits before the term: a new
   analyzer can be built beside the old one and switched to in one write
   once complete — not written yet, with one version, but possible
   without changing the key format. Like every list, a term's documents
   are variants, folded into products by the caller.
4. **A prefix of at least two characters expands into at most 64 terms,
   the first in term order,** and says when it was cut. One letter
   matches most of the dictionary; the first terms in order need no
   reading past them, where the most common ones would need reading all.

Most writes change no text: the index skips analysis for a product
whose header and variants a write did not touch, so a price or stock
change analyzes nothing — the probe's median acknowledgement stayed at
29–31 µs, against 35 µs before the skip. A product write pays for its
text: writing a product of five variants went from about 40 µs to 66 µs
with an empty description, 126 µs with 40 words and 169 µs with 200, in
memory. Term and prefix lookups are checked against a brute force over the
products as read; ten planted bugs, all but one caught at first, and a
test of the exact cap catches the last.

### Search

`search_products` (#52) answers text, filters and facet counts in one
query, ordered and a page at a time, computed per request from the index
like facet counts. `Reader::search` does the index work and returns
external ids; the shape turns the page into the listing's cards, so a
search card and a listing card cannot differ. Four decisions:

1. **Every word must match, in any field.** A product matches when one
   of its variants carries every word — each in its title, description,
   text attributes, SKU or an enum value's name — and the word being
   typed matches the terms it starts. Results narrow as a shopper types,
   which is what a storefront expects; any-word matching would answer
   "camiseta azul" with blue mugs. A fallback to any-word matching when
   nothing matches is left out: it hides that the search found nothing
   and can be added if a store asks. Without text, a search lists its
   scope, so one call serves "this category, these filters, by price". A
   one-letter word being typed is ignored.
2. **A weighted score, summed over words.** Each word adds the weight of
   the best field it matched in — title 4, an enum value's name, text
   attribute or SKU 2, description 1 — and a product scores as its best
   variant. A word's rarity (the inverse document frequency of BM25) is
   available for free from list sizes but barely moves results when
   every result carries every word; full BM25 needs per-document term
   counts and text lengths, more writes for every product, and §4 leaves
   it out with synonyms and typo tolerance. This answers the open
   question: for a storefront — short titles, one to three words — the
   weighted score is enough on day one; a provider that needs learned
   ranking, synonyms or typo tolerance keeps a search engine for that
   layer.
3. **Four orders, every one ending newest first.** Relevance (the default
   with text), newest (the default without), price either way in one
   currency, and the category's own order of its direct members followed
   by its subcategories' products. Every order breaks its ties by the
   product id, newest first, which never ties, so consecutive pages
   neither repeat nor skip. Price uses the variants that matched: lowest
   first by their lowest price, highest first by their highest; both
   walk the range index's bands in their direction and stop once the page
   is full, where ordering every result by its "from" price in both
   directions would read every result's prices. Products without a price
   in that currency come last.
4. **Pages by number, up to 100, with the total and the facet counts
   over the result,** the text always applied to them, and whether the
   word being typed was cut to 64 terms. A query of more than 32 words is
   refused.

Measured with `cargo run --release -p shapes --example facets_and_search`
on the 100,000 variants of *Facet counts*, now with real titles and
descriptions, a page of 24 and six facets: 0.8 ms for "camiseta preta",
2.0 ms for "camiseta" (3,059 products), 3.3 ms for "cami" being typed
(6,036), and 8.2 ms with no text, every product by price. Results are
checked against a brute force that matches words against analyzed text
without the index. Of ten planted bugs, nine were caught at first; the
tenth — scoring a product by its best word instead of the sum — by a case
added for it, after which the generator leans towards relevance.

### Tenant settings

Every per-tenant limit M4 adds needs a home that obeys
[§12](#static-stability-is-the-binding-constraint): the node holds it and
never asks anyone for it on the request path. #82 gives tenants that
home, with the two settings that act today — the answer budget and the
status. Five decisions:

1. **One record per tenant: the one it already had.** `(system, Tenant,
   id)` held the tenant's name since M0; its value grows to the name, the
   status, the settings and `changed_at`. The old value was a message
   with the name as field 1, which the new one keeps, so a directory
   written before #82 reads as active tenants with every setting unset —
   no migration, no format version. One key per kind of setting was the
   alternative: several reads per tenant for a separation nothing needs
   yet. A setting enters the record when something applies it: write
   rate and stored bytes come with the quotas (#86), a budget in bytes
   with #87.
2. **Unset means the node's default, and defaults live in code.** A
   tenant given nothing keeps 10,000 answers, the engine's existing
   default; raising the default raises it for every tenant that did not
   choose its own. Writing the default into each record would make a new
   default a rewrite of every record and lose the difference between
   "chose 10,000" and "never chose". `max_answers` above 1,000,000 is
   refused as a typo.
3. **Kept in memory, write-through, from local storage only.** The
   server's map from tenant name to id now holds the status, the budget
   and `changed_at`. The first call for a tenant reads its record from
   the node's storage; an Admin change writes the record, then updates
   the map and applies the budget before it answers. Nothing else
   changes a record, so the map never expires. A call that read a record
   just before an Admin change could put the old one back: the map takes
   a record only if its `changed_at` is later than the one it holds. A
   new budget applies at once — the tenant's least recently read answers
   are pushed out until it fits.
4. **Admin replaces, and status is separate.** `GetTenant`;
   `SetTenantSettings` replaces every setting, an unset one going back to
   the default; `SetTenantStatus` sets active or suspended. Replacing is
   what a control plane reconciling desired state sends, and repeating it
   is harmless: settings equal to the current ones write nothing and
   take no version, so the SDKs retry these calls like reads. Status has
   its own call because suspending is an action, not a limit: a settings
   update that does not mention the status must not wake a suspended
   tenant.
5. **Suspension refuses Storefront and Writes, keeps everything else.**
   Calls fail with `FAILED_PRECONDITION` and a `TenantSuspended` detail:
   not `UNAVAILABLE`, which clients retry, nor `PERMISSION_DENIED`, which
   credentials will mean (#83). An import is checked chunk by chunk, so
   one running when its tenant is suspended stops at the next chunk.
   Inspection and Admin still work — an operator must be able to look at
   a suspended tenant, and to resume it. Its kept answers are dropped,
   handing their memory back. Its data stays.

**The config version** ([§12](#configuration-propagation-must-be-versioned))
is a counter in the system space, `(system, IdCounter, ConfigVersion)`,
taken by every change to a tenant record — creating it, changing its
settings or its status — in the same batch as the change, so the two
never disagree after a crash. The record keeps the version of its last
change. Every Admin answer and `GetStats` report the node's version.
With one node it only counts; with several, it is how a rollout is seen.

Deleting a tenant stays out of M4: it needs a range delete the LSM does
not have (see the open questions).

### Versions per tenant

Until #85 a version was the storage's sequence number, one counter for
the node: between two of its own writes, a tenant could read how many
writes every other tenant made — a side channel on its neighbours'
business. Three decisions:

1. **Each tenant counts its own writes.** `(t, IdCounter, WriteVersion)`
   is taken by every write of the tenant that changes something, in the
   write's own batch; a write that changes nothing — a replay, the same
   price again — answers with the current count. A read's version is the
   count its snapshot holds, so no table maps tenant versions to sequence
   numbers: the counter travels with the data it counts. The engine's
   comparisons — a kept answer against a write, `at_least` against a
   snapshot — were all within one tenant already, and only the numbers
   changed. The cost is one small key per write. Hiding the global number
   instead, by encrypting it into the token, was the smaller change, but
   the SDKs keep the newest of a store's versions by comparing them, which
   ciphertext does not allow, and it needs a key to keep and rotate. A
   directory written before #85 needs no migration: a tenant without the
   counter is at version 0.
2. **Versions stay opaque in the contract; the SDKs still compare them.**
   The token keeps the count as field 1, a varint, which the SDKs read
   within one store, as before. Whether other clients may compare stays
   an open question.
3. **The token names its history.** Field 2 is a SipHash-2-4 of the
   tenant's id keyed with 128 random bits made once per database and kept
   at `(system, Database)`. `at_least` from another tenant, another
   database — an in-memory server restarted, a directory seeded again —
   or from before #85 now fails with `INVALID_ARGUMENT` instead of
   `UNAVAILABLE` forever. Not the tenant's id: ids count up, and would
   tell a tenant how many were created before it; a keyed hash reveals
   nothing without the secret. Not the database id alone: it would not
   tell two tenants apart. A restored backup keeps the secret, being a
   copy of the files; whatever restores one must make a new secret, so
   versions from after the backup are refused rather than waited for.

### Credentials and roles

Every call names the provider service making it
([§7](#applications-authenticate-as-services)), and does only what that
service may, for only the tenants it may (#83). A credential has a name,
roles — `read` (Storefront, Invalidations, and since M5 ListShapes and
GetSchema), `write` (Apply), `import` (Import), `inspect`, `admin`, and
`validate` and `register`, named before M5 used them (ValidateShape;
RegisterShape and DropShape) so credentials need not be made again — and
a scope: a set of
tenants, or every tenant. Four decisions:

1. **Bearer tokens, stored as hashes.** A token is 32 random bytes from
   the operating system, written `cdb_` and base64url, sent as
   `authorization: Bearer <token>`. The system space keeps its SHA-256 at
   `(system, Credential, id)` with the name, roles and scope, and at
   `(system, CredentialByHash, hash)` to find it; the token is shown once,
   by the call that made it. A fast hash is right for a 256-bit random
   token: slow hashes protect secrets people choose, which can be
   guessed. Mutual TLS — no secret on the wire, but a certificate
   authority, expiry and renewal for every provider to run — stays open:
   it would map a certificate to the same records. Rotation needs nothing
   of its own: make a second credential like the first, move the service,
   revoke the first. The last credential with `admin` over every tenant
   cannot be revoked.
2. **The first credential is made at start, only when there is none:**
   `COMMERCEDB_TOKEN` if set, at least 32 bytes — what the SDKs, the demo
   store and CI send too — otherwise a new token printed once. A provider
   uses it to make narrower credentials, then revokes it. Credentials are
   managed through `Admin` with `admin` over every tenant, as are new
   tenants: a credential can grant any tenant.
3. **`UNAUTHENTICATED` for no credential or an unknown one;
   `PERMISSION_DENIED` for a known one without the role or the tenant** —
   also when the tenant does not exist and the credential does not cover
   every tenant, so the answer does not say which tenants exist. Messages
   name what the call asked for, never what the credential covers.
   `ListTenants` lists the tenants the credential covers; `GetStats`
   gives a narrower credential its tenant's share alone, since the
   engine's own counters add up every tenant's work.
4. **TLS belongs to a proxy in front of the server,** which providers
   already run and which handles certificates better than this project
   would. The server listens only on a loopback address unless
   `--allow-plaintext` says plaintext on the network is meant.

**One check, impossible to skip.** An interceptor sees the header but not
the tenant, which is in the message, so it cannot decide alone. Every
call runs through one function that authenticates the token before any of
the call's work, and the work gets a tenant's id only by asking with the
caller and the role it needs; a method that skipped the check would have
no tenant to work on. Credentials are held in memory, loaded on the first
call under the map's write lock, and Admin's changes update the map after
writing, so a revoked token stops working at once — an import re-checks
at every chunk. A token costs one SHA-256 and a map lookup per call.

**The test that settles it** reads the contract, checks that a table
holds a rule for every call, and makes every call with credentials of
each role, scoped to one tenant and to all, for a tenant inside the
scope, outside it, and one that does not exist: 756 calls, each allowed
exactly when its rule says, and every call without a credential, or with
an unknown one, refused with `UNAUTHENTICATED`. Five planted bugs — a
wrong role on one call, the scope or the "every tenant" check skipped,
`NOT_FOUND` for a tenant outside the scope, a call that forgot the check
— each fail it.

### The inspection audit and write-to-visible per tenant

Inspection is read-only, behind its own role, and audited
([§7](#inspection-replaces-the-ad-hoc-query)); the role came with
credentials ([§14](#credentials-and-roles)). Issue #84 adds the audit that
names the caller and has the node report each tenant's write-to-visible
latency itself. Four decisions:

1. **The audit is a line on standard error,** one per Inspection call,
   for the platform to collect and keep where the node cannot change it.
   A file would make the server own rotation and disk space, beside the
   data it audits; storage would make every inspection a write competing
   with the tenant's own. The sink is a trait, so a test — or later a
   provider — can take the entries instead.
2. **An entry is written once the call is decided,** not before: the
   credential's name (the service) and id (names repeat when a token is
   rotated), the tenant, what was asked, and the outcome as a gRPC code.
   Refused calls are audited too, and calls with no credential or an
   unknown one as `caller=none`: a burst of those is what an audit is for.
   The token is never written; every value a caller chose is quoted and
   escaped, so a tenant name with a line break cannot forge an entry.
3. **Inside the node, write-to-visible is the time to the ack.** The
   closure runs before the acknowledgement
   ([§14](#the-invalidation-closure)), so nothing reads the write stale
   after it: from the moment the server received an `Apply` to its ack —
   the wait for a blocking thread and the tenant's write lock, the durable
   write, the closure — is the latency the node can see. The network
   before the server, and the first read recomputing a dropped answer,
   are outside it; the probe ([§17](#the-write-to-visible-probe)) stays
   the black-box check that the inside number is not wrong. A retry's
   replayed answer is not counted; imports are not either, since a chunk
   of thousands is not a write a shopper waits for.
4. **Kept per tenant in a coarse histogram, since the node started.** The
   probe's histogram is 58 KiB, three times what a small tenant costs
   ([§17](#the-neighbours-benchmark)); with 8 buckets per power of two
   instead of 128, percentiles are within 12.5% in 3.9 KiB, made on the
   tenant's first write. `GetStats` reports the count, p50 to p99.9 and
   the maximum, and the non-empty buckets: they only grow, so a tool
   subtracts two readings for what happened between them, as with
   Prometheus counters, and the node keeps no clock or window.

**The test that settles it** is the generated one of
[§14](#credentials-and-roles), extended: of its 756 calls and the 44
without a credential, every Inspection call leaves exactly one entry with
its credential's name, tenant and outcome, and no other call leaves one.
Auditing before the check, or recording every call as answered, each fail
it.

### Quotas

A provider sells plans — so many writes a second, so many bytes — and
needs a node to hold each tenant to its own ([§9](#quotas)). Issue #86
adds both quotas as tenant settings, unset meaning no limit. Four
decisions:

1. **The write rate counts operations, in a token bucket per tenant.**
   The bucket fills at the tenant's rate and holds one second of it. A
   request of n operations takes n tokens: requests vary from one
   operation to thousands, and bytes would price a description far above
   a price change, which no plan could explain. A typed write over the
   rate fails at once with `RESOURCE_EXHAUSTED` and how long to wait, so
   its caller decides; an import chunk takes its tokens and waits for
   them, since an import is patient ([§15](#bulk-import-is-a-separate-path)). A request
   larger than the bucket goes once the bucket is full and leaves it in
   debt, so no request is refused forever. Buckets live in memory: a
   restart refills them, which costs at most a second of a tenant's rate.
2. **Stored bytes are estimated by the storage, not counted by writes.**
   A counter would need every write to read the old value's size, and
   would count live data, not what the disk keeps. The storage answers
   from what it already holds in memory: the memtables' versions in the
   tenant's key range, and in each table the data blocks the index places
   in it — older versions not yet compacted away included, since they
   take room, and off by at most a block at each end of the range per
   table, whatever the tenant's size. Checked against the live keys and
   values on a compacted LSM: within two blocks per table plus 10%, the
   10% being block encoding. The estimate is kept for a second, so a
   tenant may go over by a second of writes.
3. **A full tenant may still change values and remove data.** At or over
   its quota, a request with any operation that may add data — product
   and category upserts, attribute definitions and enum values, links,
   imports — fails whole with `RESOURCE_EXHAUSTED`. Prices, stock,
   availability, moves, renames, deletes and unlinks go through: a full
   shop must still sell at the right price and make room.
4. **Refusals say which quota, and inspection shows the use.** The status
   carries a `QuotaExceeded` detail with the quota and a retry-after (0
   for bytes, where waiting alone will not help); the SDKs surface it.
   `GetStats` gives the tenant's stored bytes, its quotas, the tokens in
   its bucket and how many calls each quota refused.


### Fair memory

Kept answers are the node's largest memory that grows with traffic, and
[§9](#noisy-neighbor-is-a-cache-problem-here) asks that one tenant's
traffic not push out another's. Until #87 each tenant had a budget in
answers; a page of 100 cards and a product page counted the same. Four
decisions:

1. **Answers are weighed when kept.** Each output type says what it owns
   on the heap — every string's and vector's capacity, each map entry
   with an allocator's share — plus its tags and a fixed cost for its
   key and index entries. Not exact, but proportional, and computed once
   per answer kept. A tenant's budget is now in bytes as well as in
   answers (`max_answer_bytes`, 64 MiB by default); an answer is kept
   while both allow, and one larger than the whole budget is not kept.
2. **One cap over every tenant, shared among those keeping answers.** The
   node caps every tenant's answers together (`--answer-memory`, 1 GiB
   by default). Past it, the fair share is the cap divided among the
   tenants holding answers now — not among every tenant, most of which
   hold nothing — and the tenant furthest over it gives back its least
   recently read answers until it is down to its share or the total
   fits. A tenant under its share loses nothing while another is over.
   The total is kept in a counter each tenant updates under its own lock,
   and one thread at a time brings it back under the cap, so no tenant's
   lock is held while another's is taken.
3. **The block cache is left as it is.** The neighbours benchmark
   ([§17](#the-neighbours-benchmark)) found 99.9% hits beside the big
   tenant: blocks are not what the small tenants lose. Splitting it would
   cost hit rate for no measured gain; it is revisited if a benchmark
   shows harm.
4. **A closure past 4,096 tags clears its tenant's answers.** Looking up
   each tag's dependents is cheap per tag but unbounded per write; past
   the cap, dropping everything is cheaper and right — the floor of
   remembered changes moves to the write, so nothing computed before it
   is kept. Only the writing tenant's answers go: a test over twelve
   tenants and 300 writes checks after each that no other tenant lost an
   answer.

With the cap at 8 MiB, the neighbours benchmark's big tenant filled it
within seconds and gave back 6,676 answers, and the four probed small
tenants kept all 295 of theirs, as they did alone
([benchmarks](benchmarks.md#neighbours-under-an-answer-cap-2026-12-07-87)).

### Fair writes

The neighbours benchmark found small tenants' write latency at its p99
three to six times what it was alone, with no write slowed by
backpressure (#69) at all ([§17](#the-neighbours-benchmark)). #88 was
planned as backpressure by tenant; measuring first changed the order.
Four decisions:

1. **Typed writes share a sync: group commit.** Each typed write joins a
   queue; the one at its front leads, logs every batch queued with one
   sync, publishes them at once, and wakes the others with their sequence
   numbers, and the new front leads the next group. A typed write then
   waits for at most the sync under way and its own, not one sync per
   write ahead of it. Bulk batches go alone, so a group never waits for a
   chunk's bytes, and typed writes still go before bulk ones (#70). Found
   by isolation: without the big tenant's readers the ratio was 1.0–1.6,
   without its import still 6. Writes queued on the writer lock behind a
   handful of syncs, and readers on every core made the wait longer. A
   first version that let followers wait on the writer lock itself did
   not help: the lock is not fair, and a follower could wait through
   several later groups before seeing its own was done. Waiting on the
   queue, in order, did.
2. **The catalog keeps each tenant's recent bytes.** A sum per tenant
   that halves every second, updated after each batch: it follows a
   change of pace in seconds and forgets a burst once it is over. The
   storage knows nothing of tenants; the catalog, which builds every
   batch, does.
3. **A slowdown delays a writer by its share; a stop holds everyone.**
   The catalog hands the storage the tenant's share of the recent bytes
   with each admission (`Storage::admit_share`). Past a slowdown
   threshold the delay is the one of #69 times that share: the tenant
   writing 95% of the bytes is slowed almost fully, one writing 0.1%
   hardly at all. The stop thresholds stay global, since past them the
   storage has no room for anyone, and bulk writes still stop first. A
   write admitted that way is not delayed again
   (`Storage::write_admitted`).
4. **The big tenant's own writes are its own.** Its price changes wait
   behind its own import chunks at its tenant lock; a chunk is one
   atomic request, so splitting it is the importer's choice, and
   quotas ([§14](#quotas-1)) are the provider's.

**What it measured, and what is left.** Without the big tenant's import,
the small tenants' write p99 went from 6.0 times alone to 1.9. With the
import, three runs of the full benchmark gave 1.9, 3.3 and 4.1 — a median
of 3.3, against 3.1 to 4.4 before — so M4's target of 2× is not met
([benchmarks](benchmarks.md#neighbours-after-group-commit-2026-12-07-88)).
What remains is the sync itself: timed inside the log, one sync took
3–34 ms beside the import, against 5–10 alone. On macOS a sync is
`F_FULLFSYNC`, which empties the drive's whole cache, so a log sync waits
for whatever a flush or a compaction left there. Syncing tables as they
are written, every MiB (RocksDB's `bytes_per_sync`), gave 3.0 to 3.2 in
three runs: no clear gain, and not kept. Whether the same holds on Linux,
where a sync is a flush of the file and not of the drive, was measured
next on AWS ([benchmarks](benchmarks.md#neighbours-on-linux-2026-12-07-88)):
3.4 on a local NVMe SSD and 2.5 on EBS gp3, steady across runs, with
small tenants' p99 beside the big one at 29–38 ms. Over 2× there too, and
not from a tail: the median moves as much as the p99, so every write pays
something beside the big tenant — the next thing to find.

**Correction (#88, in M5).** The next thing found was the benchmark. Its
counting allocator (`stats_alloc`, from #81) added to the same atomic
counters on every allocation of every thread, and under the big tenant's
import and readers every thread queued on them. A run with the big
tenant's readers removed altogether was still 2.3 — so no limit on reads
would have helped — and a run with the system allocator was 0.9. The
probe now counts the heap only while loading (`measure::heap`). Measured
again, the median of three runs is 1.7 beside an import of 200,000
products, and **M4's target of 2× is met**; what remains in the tail is
writes waiting at level 0's stop threshold while the import fills it
([benchmarks](benchmarks.md#the-measuring-mistake-2026-12-07-88)). Group
commit and fair backpressure stay: they were measured before the
allocator mattered as much, and nothing says they cost anything. The
paragraphs above stand as what was believed at the time; the
`F_FULLFSYNC` cost is real, but it is not what kept the ratio at 3.


### The shape language

Registered shapes are written as text ([§7](#the-registration-dsl)) and
parsed into a syntax tree by the `define` crate (#101). The parser knows
form only; meaning is the checker's (#102). Six decisions:

1. **A hand-written recursive descent parser**, one function per rule
   of the grammar, over a separate lexer. No parser library or
   generator: the language is small (the parser is under 1,000 lines with its comments), and
   its error messages are a feature ([§7](#managing-the-sql-familiarity-risk))
   that a library's own style would get in the way of. It is also what
   most compilers do, for the same reason.
2. **The parser recognizes the SQL it refuses.** Joins (`JOIN`, `FROM a,
   b`), `OR`, `NOT`, `GROUP BY`, `HAVING`, function calls such as
   `COUNT(…)`, subqueries and `EXISTS`, `DISTINCT`, `UNION`/`INTERSECT`/
   `EXCEPT`, `OFFSET`, comparisons other than `=`, `LIKE`, `IS NULL`,
   arithmetic and `AS` are parsed into `Unsupported` nodes holding the
   text as written, and the parser carries on. The checker turns each
   into a refusal that names it and the alternative; stopping at it
   would read as a typo. Skipping one counts parentheses rather than
   recursing.
3. **Lexical rules from SQL, where a SQL reader would look.** Keywords
   in any case; names case-sensitive; strings in single quotes with `''`
   for a quote; `--` comments; numbers kept as written, never as floats,
   so `12.50` stays exact until the checker knows its unit. A keyword is
   still a name after `$` or a dot and in the header, so `$limit` and
   `product.size` are legal.
4. **Parameters are declared by name only** — `(category, limit)`, as
   in the design's examples — and their types follow from where they are
   used, which the checker works out. Using an undeclared parameter, or
   declaring one twice, is a parse error: that is form.
5. **One error, pointing at the text.** The first error stops the
   parser; it carries a byte span, shown as line and column (in
   characters, not bytes) with the span underlined. Shapes are a few
   lines long; reporting several errors is worth more in the checker,
   where they are independent. A shape is at most 16 KiB, and
   conditions nest at most 16 parentheses deep, so no text can make the
   parser run long or overflow its stack.
6. **A canonical printed form.** A tree prints back as text with
   keywords upper-case and one clause per line, and parsing that gives
   the same tree: spans take no part in equality. Introspection can show
   a shape in that form whatever its author's layout.

**Tests.** The design's examples and every condition parse to the
expected trees; each kind of mistake gives its message at its place;
each unsupported construct is named; 512 generated trees print and
parse back equal; random text and random token soup never panic.
Planting bugs — the printer dropping `TREE`, `OR` not recorded — fails
them.

### Registered shapes

A parsed shape is checked against the tenant's attribute schema and the
rules of what can be kept fresh, in the `shapes` crate (#102), into a
`Definition`: its parameters with their types, the columns of its
answer, the attributes it reads, and a plan. The language and every
refusal are listed in [shapes.md](shapes.md). Seven decisions:

1. **Plans are built only from reads the catalog already does.** No
   registration builds an index. Every construct of the language maps to
   one product read, a category's member walk, the related list, or
   `Reader::search` over the attribute and term indexes. The one natural
   construct that maps to nothing — ordering by an attribute — is
   refused until a sort index exists; building one per shape would bring
   backfills and the "online or reindex window" question with it.
2. **Two kinds of plan.** A *walk* — one product by id, a category's
   direct members in rank order, a product's related block — records
   tags as it reads, as the hand-written shapes do, and its answers are
   kept. An *index* plan — a category tree, words, or the whole catalog,
   ordered by rank, newest, relevance or price — is a search, computed
   on every call like `search_products`: its parameters (filters, words)
   have no useful bound to keep answers by, and the indexes it reads are
   kept fresh by the write path.
3. **Conditions mean what filters already mean.** A product passes when
   one of its variants passes every condition, as in `facet_counts`, so
   a shape's conditions and a shopper's `MATCHES $filters` combine
   without a second meaning. One condition per attribute. A price is
   always in a currency, `product.price['EUR']`, in minor units; an
   integer attribute's literal is a decimal scaled exactly, its
   parameter the scaled integer.
4. **Parameter types are inferred from use** — text, integer, bool,
   list of text, filters — and a parameter has one type and must be
   used. Typed clients and introspection read the types from the
   definition.
5. **Every problem, not the first.** The checker reports all it finds,
   in text order, each with a message naming the construct, why it can't
   be, and what to write instead; a parse error is a single problem. A
   test checks each refusal of unsupported SQL has a why and an
   alternative and appears in `shapes.md`.
6. **Columns are named after their fields.** `*` and `TRAVERSE` answer
   a card (`id`, `title`, `price`, `purchasable`); a field not on the
   card — the description, an attribute — makes the walk depend on the
   whole product rather than its card.
7. **What a shape reads of the schema is recorded**, so that the schema
   can refuse to drop or retype an attribute a registered shape uses
   (#104).

### Running registered shapes

A call binds a definition's parameters to values and runs its plan on one
snapshot (#103). Six decisions:

1. **Two shapes for the engine, not a second engine.** The `Engine`
   is generic over `Shape`, so registered shapes are two Rust types of
   their own: a walk, kept, and an index plan, computed per call. Their
   parameters are the call — the definition, its version and the values
   — and everything M1 built works unchanged for them: kept answers,
   in-flight coalescing, the closure, budgets in bytes, explanation.
2. **A call is found by name, version, text and values.** Name and
   version should name one definition, but kept answers do not rely on
   it: two definitions with different text never share an answer. The
   generated oracle found this the first time it ran, with every shape
   named alike.
3. **Each step records what it read.** One product: its card, or the
   whole product if a column is off the card. A category walk: the
   category, its members, and every product walked past — the whole
   product when the shape filters, since filters read attributes. A
   related block: the product's card, its related list, and each card
   shown. And the definitions of the attributes a walk filters on or
   shows, since renaming an enum value changes both.
4. **A walk's filters mean what the index's mean.** A product passes
   when one variant — its attributes over the product's — passes every
   filter, and can be bought if asked; a walk checks its filters against
   the schema as a search does, so both refuse the same ones. A test
   runs a walk and a search over the same category and checks they
   agree.
5. **`has_next` answers `PAGE` only.** `LIMIT n` is the first `n`, and
   looks no further: one product past them would be one more thing the
   answer depends on. That is what makes `related_block` and its
   rewrite depend on exactly the same tags.
6. **Rows of cells.** Each row holds the definition's columns in order:
   text, a list of text, a decimal (an integer attribute with its
   scale), a bool, money, or absent when the product has no value.

**Tests.** `list_category_page` and `related_block`, written in the
language, answer the same cards as the Rust shapes after every request of
the oracle; the rewrite of `related_block` depends on the same tags, and
that of `list_category_page` on the same but the breadcrumb's, which it
doesn't show. 256 generated shapes — walks, trees, text, the whole
catalog, one product, related blocks, with filters, orders and pages —
answer like the answer from scratch after every request. Removing any
one of ten tag recordings from the plan fails the oracle; the last of
them did only once the oracle renamed values of an attribute shapes
show.

### Registering shapes

Shapes are registered, validated and dropped per tenant through a
`Shapes` service (#104). Seven decisions:

1. **Stored per tenant, as text.** `(t, Shape, name)` holds the shape
   in canonical form, its version and what of the schema it names. The
   plan is not stored: the engine compiles the text the first time a
   tenant's shapes are needed after a start, and keeps the result until
   this node registers or drops one; a counter of changes keeps a
   compile that raced a change from being kept. A better compiler, or a
   new plan format, needs no migration. Nothing is fetched from another
   service: a node answers from what it stores (static stability, §12).
2. **A version per tenant, never reused.** Each registration takes the
   next number of a counter in the tenant's space, in the same batch as
   the record. It is not the node's config version, which lives in the
   system space and would need a second write; with many nodes, a node
   will report the shape versions it runs per tenant.
3. **Registering again or dropping drops the old answers at once.**
   Every registered answer depends on `Tag::Shape(name)`, which a write
   to the shape's record changes: the closure drops them, rather than
   leaving them unreachable until evicted. A call also compares the
   definition's text, so two definitions never share an answer whatever
   their versions.
4. **The schema can't change under a shape.** Attributes are never
   dropped or retyped today. What can break a shape is renaming an enum
   value it writes, such as `'red'`: that is refused, in the rename's own
   write, with `FAILED_PRECONDITION` naming the shape. Registering
   checks, in its own write, that every attribute and value it names
   still exists, so a rename can't slip between the check and the write.
5. **A shape that stops compiling is kept and reported.** After an
   upgrade that refuses what an older version accepted, the shape stays
   registered and is listed as broken, with its problems; its calls
   fail and the tenant's other shapes work.
6. **Two roles, one service.** `ValidateShape` needs `validate` and
   writes nothing — a test compares every key and value before and after.
   `RegisterShape` and `DropShape` need `register`. All three work on a
   suspended tenant, like Admin: they manage it rather than serve it.
7. **A refusal is a structured error.** `INVALID_ARGUMENT`, with a
   `ShapeRefused` detail listing each problem — message, start and end as
   line and column, why, and what instead — and a message with the text
   underlined, for clients that show only messages.

### Calling registered shapes

Registered shapes are called through one generic method, `Storefront.Call`
(#105). Five decisions:

1. **On the Storefront, with the read role.** A registered shape is a
   read like the built-in ones: same role, refused the same way for a
   suspended tenant, read-your-writes through `at_least` the same way.
2. **Parameters by name, typed on the wire.** A map from parameter
   name to a `Value` — text, integer, bool, list of text, or filters as
   `FacetCounts` takes them. Not JSON: a price in minor units or a scaled
   decimal stays an exact integer, and a mistake is caught by the server
   with the parameter named — missing, unknown, or of the wrong type.
   Names rather than positions, so a call reads like what it means and
   adding a parameter breaks no caller by shifting the others.
3. **Rows of typed cells, with their columns.** Each answer carries the
   shape's columns, so a generic client — a console, a generated SDK —
   can read rows without the definition. A cell is text, a list of text,
   an exact decimal, a bool or money; none set means the product has no
   value there. `found` is false when what the shape starts from doesn't
   exist, as the built-in answers are absent then.
4. **Built-in shapes keep their typed methods, and only those.** A
   product page with variants and breadcrumbs, or facet counts, is not a
   list of rows; a second, poorer way to call them would give one name
   two answers. Introspection lists both kinds and says which method
   calls each.
5. **The SDKs read rows as values of their language.** Go: `[][]any`
   holding `string`, `[]string`, `Decimal`, `bool`, `Price` or `nil`, and
   `Rows.Get(i, column)`. TypeScript: arrays of `string`, `string[]`,
   `{ units: bigint, scale }`, `boolean`, `Price` or `undefined`. Both
   carry a refusal's problems on their error type.

### What a shape would cost

Validating or registering a shape says what it would cost the tenant,
from its catalog at that moment (#106). Five decisions:

1. **Three numbers a provider can act on.** How many different answers
   the shape can keep; about how many bytes one full answer takes; and
   its *fan-out*, how many kept answers one write to one product can
   drop. With what each answer depends on and the structures it reads,
   in words. An index plan keeps nothing: its cost is the products one
   call reads.
2. **Bounds, not averages, where a bound exists.** Answers multiply the
   values each parameter can take — every category, every page of the
   largest category, every size from 1 to 100 — and fan-out multiplies
   the categories a product is in by the pages that walk past it. A
   value with no useful bound, such as the filters a shopper ticks, says
   so instead of a number: the tenant's answer budget is what limits it.
3. **Counted from index records only.** A census — products, categories,
   the largest category, the most categories a product is in, the
   longest related block, the most blocks showing one product — comes
   from one prefix scan each of four index record types, never from the
   products. Bytes come from a sample of 32 products, weighed as rows of
   the shape's columns: an estimate, not a bound.
4. **Warn, never refuse.** Past a fan-out of 1,000, or with no bound
   on answers, the estimate warns; registering is the provider's call,
   and the budget protects the node either way.
5. **Checked against what keeping every answer measures.** On the
   benchmark catalog (10,000 products, 300 categories), the bounds held
   for every shape tried and were reached or nearly — 600 of 600
   answers, fan-out 2 of 2, 8 of 10 — and bytes were within 25% of the
   largest answer ([benchmarks](benchmarks.md#cost-estimated-and-measured-2026-12-07-106)).

### Introspection of shapes and schema

A caller that knows nothing of a tenant can learn what it may ask (#107).
Five decisions:

1. **Two calls on the Shapes service, with the read role.**
   `ListShapes` and `GetSchema` describe what a storefront may call and
   filter on, so a storefront's credential can read them. They answer
   for a suspended tenant too: they describe it, they don't serve it.
2. **Built-in shapes are listed beside registered ones**, first, with
   their parameters and types, a description, and the method that calls
   each — `Storefront.GetProduct` and so on, with the typed message it
   answers — while a registered shape names `Storefront.Call` and lists
   its columns. One list is the whole surface. Parameter types gained
   `facets` and `sort`, which only built-in shapes take.
3. **A shape that no longer compiles is listed with its problems**, so
   a provider finds it before a shopper's call fails on it.
4. **The schema is every attribute, with every enum value.** Enum
   values are what a storefront shows as filters; a page of them would
   complicate every client for a case not yet seen — an attribute with
   thousands of values. That stays an open question.
5. **The demo store reads both.** Its filter panel is each store's enum
   and bool attributes from `GetSchema` — the wine store's had been
   asking for the clothes store's size and colour, attributes it doesn't
   have — and its home page calls a registered shape. Its manage page
   lists attributes from the schema rather than through inspection.

## 15. Behaviour under load

Peak events — Black Friday being the canonical one — are the first thing anyone
from e-commerce asks about. The question hides three workloads that merely
happen to coincide, and they have different answers. Only one of them is ours.

### Catalog read fan-out: not our problem

Thousands of sessions reading the same product page is the most benign shape in
databases: reads, of the same data, without contention. It scales close to
linearly with replicas, and [§8](#8-consistency-architecture) already grants the
catalog plane the staleness tolerance that makes replica-local reads legal.

The storage side is favourable too. Peak traffic *concentrates* the working set
rather than widening it — everyone is looking at the same promoted items — so
the hot blocks stay resident in the block cache and most reads never reach disk.

We are not special here. Postgres with read replicas and a cache in front
handles this, and per [§5.4](#54-performance-consequence-never-a-promise) we do
not claim otherwise.

### Invalidation under load: the actual argument

What breaks stores at peak is rarely steady-state read volume. It is what
happens when a price changes mid-peak.

A TTL is a bet that being wrong for N seconds is acceptable. At peak that bet
degrades from both directions at once: prices and stock change far more often,
and expiry under maximum load produces a thundering herd — a large set of
requests that were being served from cache miss at the same instant and arrive
at the origin together. The database that comfortably served the traffic falls
over, not because of the traffic, but because of the invalidation strategy.

Because the engine owns both the data and the relationship graph, it computes
the invalidation closure of a write and propagates it
([§5.2](#52-correct-invalidation-by-construction-mechanism)). Cached state is not
expired; it is invalidated exactly when it stops being correct. Two properties
follow, and both matter more under load than at rest:

- Nothing expires in bulk, so there is no herd. Invalidations arrive at the rate
  data changes, not at the rate clocks fire.
- The closure is tenant-bounded ([§9](#9-multi-tenancy)), so no single catalog
  can produce an invalidation storm reaching another customer of the provider.

The claim is therefore not higher peak throughput. It is that the system does
not change behaviour when traffic rises, because the mechanism that produces the
discontinuity is absent.

### Inventory contention: the hard part, and not designed yet

Ten thousand sessions buying the same item is a qualitatively different problem:
write contention on a single key under a hard correctness constraint, since
overselling costs real money.

It does not scale with replicas. Deciding whether the last unit may be sold
requires knowing the current count, which is inherently serial. Hence
[§8](#8-consistency-architecture) puts inventory behind Raft with writes on the
leader, without exceptions.

That is honest and incomplete. The known technique is to partition the stock
rather than weaken the consistency: hand each node an escrow of units it may
sell without coordinating, and coordinate only when an escrow is exhausted,
turning thousands of consensus rounds into a handful. This is decades-old work,
it is not currently in this design, and it is recorded as an open question
rather than left to look solved.

### Two storage-level hazards specific to peak

- **Write stalls.** When writes outpace compaction, an LSM throttles them to
  avoid drowning. The obvious trigger here is bulk catalog re-sync
  ([§13](#13-storage-engine)) — which during a peak event runs while the
  storefront is under load rather than at 4am.
- **Tombstone accumulation on hot keys.** Product `rank` within a category
  changes constantly at peak; that is what a "best sellers" page is. If rank is
  part of the key, every change leaves a tombstone on a hot read path, precisely
  when slow reads are least affordable. See [§6](#6-data-model).

### The multi-tenant version of the problem

The per-tenant eviction budget in [§9](#9-multi-tenancy) stops being theoretical
at peak. One large tenant in a spike would consume a shared cache and evict every
small tenant's working set; those tenants did nothing, and their latency
collapses because a neighbour had a good day. Under a global LRU this is
unavoidable. Under per-tenant budgets it does not happen
([§14](#fair-memory)). Writes share the log the same way, and are kept
fair by group commit and by slowing each tenant down by its share
([§14](#fair-writes)).

## 16. Adoption strategy

Enter as a **derived store**, fed by CDC from the relational database the
customer already runs. Adoption risk approaches zero: if it fails, turn it off
and the business continues.

This is how Elasticsearch got everywhere, and only later earned more critical
roles.

The intended trajectory, consistent with the phases in
[§4](#4-scope-and-non-goals):

1. **Derived.** CDC flows Postgres → here. We are a read accelerator; the
   customer can drop us at any time.
2. **Authoritative for commerce data — phase 1.** Catalog, prices, stock,
   facets, search and cart are written here first. CDC either inverts or the
   relational side simply stops carrying catalog, and the provider's search
   engine and cache tier leave the freshness path.
3. **Checkout and orders — phase 2.** The checkout transaction moves in. The
   relational database keeps what [§4](#4-scope-and-non-goals) leaves outside:
   billing, accounting, and whatever the platform runs that is not commerce
   data.

Step 1 does not deliver the full claim of
[§5.1](#51-write-to-visible-latency-primary), and should not be presented as
if it did: a CDC hop still sits between the merchant's write and this engine.
What it delivers is one pipeline where there were several — page caches,
search index and facets all fed from one place and invalidated together. The
milliseconds hold from step 2.

### Why the entry point stays narrow

The aim is broad; the entry is not. No provider will move checkout onto an
unknown engine. One may put it beside its Postgres as a read accelerator and
watch the write-to-visible numbers on its own catalog. Each step is earned by
the previous one.

Being a derived store first also constrains the design usefully: it forces the
engine to tolerate being fed from outside, which keeps the ingest path honest
and stops the data model from assuming it is the origin of everything.

It also contains the largest undesigned problem here, worth naming so it is not
mistaken for solved: there is no such thing as "the e-commerce Postgres
schema". Every merchant's is different, so CDC ingest needs a per-tenant
mapping layer that is plausibly as much work as the engine. With real adoption
now part of the intent, this is on the critical path to the first user rather
than integration work to skip. It stays parked while the engine is unproven —
there is nothing to feed yet — but not indefinitely.

## 17. Benchmark honesty

A benchmark harness is needed early, and it must publish the cases where this
engine loses. With an open-source technical audience, that credibility *is* the
product.

The first benchmark is write-to-visible latency
([§5.1](#51-write-to-visible-latency-primary)). A scripted stream of price and
stock changes runs against a catalog while probes read every surface — product,
category listing, facets, search, cart — and record when each last served the
old value. The comparison is the typical stack from [§3](#3-the-problem),
assembled with defaults and reasonable tuning: Postgres, Redis with TTLs, a
search engine fed by CDC. Report the distribution, not the mean; the tail is
what shoppers notice.

The same harness publishes the expected losses: raw read throughput against
Postgres plus Redis ([§5.4](#54-performance-consequence-never-a-promise)), and
search quality against a dedicated search engine.

### The write-to-visible probe

The engine's side of that benchmark is the `probe` crate (#14): a library
the tests run and a binary that prints a report. Seven decisions:

1. **Three measures, not one.** The closure runs before the
   acknowledgement ([§14](#the-invalidation-closure)), so "from
   acknowledgement to visible" is zero by construction, and publishing only
   that would hide where the cost went. The probe reports: the count of
   **stale reads** — reads that started after a write was acknowledged and
   showed an older value, which must be 0; the **acknowledgement latency**,
   the durable write and its closure; and, per surface, the time to the
   **first read showing the write**, which includes recomputing the dropped
   answer.
2. **Black box.** Probes read through the engine's public API, as a
   storefront would, rather than timestamp the closure from inside: a bug
   that leaves an answer stale is invisible to the code that thinks it
   dropped it. Each write sets a price no other write sets, so every read
   tells which write it reflects.
3. **A crate with a library and a binary.** Tests run the probe on many
   threads and fail on any stale read: it is the concurrent counterpart of
   the oracle of [§14](#materialized-answers), and it caught the
   compute/invalidate race with the stale check removed, which the
   single-threaded oracle cannot see. The binary takes the catalog size,
   rate, readers, skew, seed, budget and an optional directory for a
   durable log.
4. **Open loop, measured from when each write was due.** Writes follow a
   fixed schedule, and every latency starts at the write's due time, so a
   stall shows as every write it delayed, as clients would feel it, and
   not as one slow sample (coordinated omission). The writer sleeps to
   just before each due time and spins the rest: a plain sleep woke late
   by about 200 µs, which counted against the engine and made the median
   acknowledgement ten times worse than it was.
5. **Percentiles from a log-linear histogram written here.** Each power of
   two is split into 128 buckets, so any percentile is within 0.8% at any
   scale, in a fixed few thousand counters: HdrHistogram's idea in sixty
   lines, without a dependency. Reports give p50 to p99.99 and the
   maximum, never only the mean ([§17](#17-benchmark-honesty)).
6. **The workload is price changes on a skewed catalog.** One variant per
   product, one listing page per category, every product shown in one
   related block. Writes and background reads pick products with Zipf's
   law (skew 1 by default: a few products take most of the traffic) from a
   seeded generator, so a run can be repeated. Facets and search joined in
   M2; the cart joins when it exists.
7. **Text for people, JSON for comparing runs.** Both carry the
   configuration with the numbers; the binary exits with an error on any
   stale read.

The first runs already say something. In memory the median
acknowledgement is tens of microseconds, of which the closure is under
twenty. On a durable log the sync dominates — a few milliseconds per
write — and one writer per tenant sustains a few hundred writes a second;
above that, open-loop latencies climb without bound, which a closed-loop
measurement would have hidden. Group commit, so that concurrent writes
share a sync, is what that number asks for.

M2 added facet counts and search as surfaces (#54). A count or a search
result does not show a price, so each is read in a way that does,
leaning on prices only going up:

- **Search** looks for the product by its own term, filtered to prices at
  least that of its newest acknowledged write: a fresh price index cannot
  leave it out, and its card shows which write it reflects. One read
  checks the index and the card.
- **Facet counts** are narrowed to the product alone, by an integer
  attribute holding its number, and cut into price bands at the writes in
  question — its newest acknowledged write, always, and the newest of
  those no probe has seen. The band that counts it says which write the
  index holds; no band at all means the index lost its price, as stale as
  an older one.

Planting a price index that stops rewriting its ordered keys, or its
bands, turns into stale reads on both surfaces, where a lost band was
first an error. With the five surfaces, a run of 5,000 writes at 500 a
second and four readers makes over two million reads and finds none
stale; the median acknowledgement is 41 µs against 30 µs with three
surfaces, the cost of readers that now compute facets and search on the
same cores — without them it is 35 µs.

### The storage benchmark

M3 replaces the storage layer one step at a time, and each step is to be
measured against the last ([§13](#written-from-scratch-in-steps)). The
`bench` crate (#63) measures `LogStorage` first, so the LSM has a
baseline. Five decisions:

1. **A binary of our own, not Criterion.** Criterion compares means of a
   function that costs the same on every call, with statistics to tell a
   change from noise. What M3 has to show is something else: latency
   percentiles of synced writes, whose tail is the disk's; the memory an
   open storage holds, which the M3 done-when is about; bytes on disk;
   start-up time. A binary like the probe measures all of them; runs are
   repeated and compared by hand. Criterion can still come for a small hot
   function, if a profile ever points at one. The latency histogram and
   the seeded generator moved out of the probe into a `measure` crate both
   use.
2. **Load, storefront writes, reopen, reads, compaction — warm only.**
   The load is the import, a batch per request of 64 operations; then
   storefront writes, one durable batch each, closed loop, since this is
   the storage's own latency and the probe already measures a schedule's;
   then reopening, point reads of keys that exist and of keys that do not,
   short scans both ways, and the storage's compaction followed by another
   reopen. Reads are warm: the files were just written and the page cache
   holds them. Cold reads would need the cache emptied, which takes
   privileges a benchmark should not ask for; the report says "warm".
   Every read is checked against the data, and so is the whole store after
   the last reopen: a storage that returns wrong answers gets no numbers.
3. **The catalog's real batches, recorded and replayed.** A generated
   catalog — attributes of every kind, one to four variants per product,
   titles and descriptions in both languages, two-level categories,
   related products — is written once through the `catalog` crate, which
   records every batch it hands the storage. Each implementation then
   receives exactly those batches, so the keys are the real ones (product
   records, listing rows, posting blocks, term lists, idempotency records)
   and only the storage is timed. Storefront writes pick products with
   Zipf skew 1; one in ten moves a product to another rank in its
   category, the write that deletes one listing key and puts another
   ([§15](#two-storage-level-hazards-specific-to-peak)).
4. **Memory by counting allocations.** The binary installs a counting
   global allocator (`stats_alloc`); the heap the storage holds is the
   difference across opening it. The process's resident size would mix in
   everything else the process holds and the allocator's spare pages. The
   library takes the counter as a function, so tests run without one.
5. **Text and JSON; the baseline in [benchmarks.md](benchmarks.md).**
   The report names the platform with every number, and the published
   runs name the machine and the command, so a later run can repeat them.
   Write amplification is counted from the files in the directory before
   and after, which misses a file written and deleted in between, so it is
   reported as a floor until the simulated file system (#64) counts every
   byte.

The first run already says where M3 matters ([benchmarks.md](benchmarks.md)):
the open `LogStorage` holds about 275 MiB of heap per million keys (390
as first printed, before #81 fixed the heap counter), and
reopening replays every byte ever written — 1.9 s for a 10,000-product
store before the log rewrite, 90 ms after. It also says something above
the storage: the import asks for 48 times more bytes than stay live,
because every batch rewrites the posting blocks it touches. That is the
case for bulk import as its own path (#70).

### The neighbours benchmark

M4 makes tenants fair to each other ([§9](#9-multi-tenancy)), and #81
measures how unfair they are before anything changes. Five decisions:

1. **A mode of the probe, not a `bench` example.** What a small tenant
   feels is write-to-visible, and the probe already measures it on every
   surface, open loop, with stale reads counted. `probe neighbours` loads
   many tenants into one engine and runs the probe on a few of them at
   once, each on its own tenant; the probe's run was split in two
   (prepare a tenant, measure it) so several can share an engine. The
   probe now also times every read it makes.
2. **1,000 small tenants of 50 products, 4 of them probed at 20 price
   changes a second; one big tenant of 20,000 products, importing 20,000
   more, taking 50 price changes a second and read by 4 threads.** (Since
   #88 it imports 200,000: with the benchmark no longer slowing itself,
   20,000 ended a few seconds into the run.) Every
   small tenant is loaded, so the storage and the engine hold a thousand
   of them; only a few are probed, because each probe is six threads and
   a probe that waits for a core measures the scheduler. The first full
   run had 8 probed tenants each with a reader beside 8 big readers — 70
   busy threads on 12 cores — and the small tenants looked faster beside
   the big one than alone, which says the benchmark was measuring itself.
3. **Both runs in one command, each on a fresh storage, compacted after
   loading.** Alone, then beside; the small tenants do exactly the same in
   both — same catalogs, same writes on the same schedule, same seeds.
   Loading leaves compaction running, and the run alone, which comes
   first, measured it; so each run flushes and compacts before it starts.
   The report puts the distributions side by side with the ratio of the
   p99s, and what the shared storage did in each: block cache hit rate,
   level 0 and memtables at their largest (sampled every 10 ms), writes
   held back or refused, bytes logged.
4. **Memory per tenant in the same run**, as heap after loading the small
   tenants and compacting, less what the storage reports holding
   (memtables, table indexes and filters, block cache), divided by the
   tenants. Measuring it found that the heap counter of the storage
   benchmark (#63) counted every reallocation's growth twice: `stats_alloc`
   already folds it into bytes allocated and freed. Fixed in both
   binaries; the memory numbers published in M3 were re-measured
   ([benchmarks](benchmarks.md)). Counting every allocation of every
   thread turned out to slow the run it measured — the threads queued on
   the counters — and inflated every neighbours ratio of M4; since #88
   the heap is counted only while the small tenants load, when nothing
   else runs ([benchmarks](benchmarks.md#the-measuring-mistake-2026-12-07-88)).
   A benchmark that times threads should not count their allocations at
   the same time.
5. **The target stays "within 2×", judged on the median of three runs.**
   Measured beside the big tenant, the small tenants' p99s are 2.4 to 4.6
   times their p99s alone, with no busy refusals, a block cache at 99.9 %
   hits, and level 0 at two tables at most
   ([benchmarks](benchmarks.md#neighbours-2026-12-06-81)). Neither the
   cache nor backpressure is what hurts. What the big tenant adds is
   twelve times the bytes logged: its import chunks are large synced
   batches, and a small tenant's one-price write waits behind one at the
   single sync. Reads slow too, at the p99 only, from cores shared with the
   big tenant's readers and import. Run to run, the ratio moves by half
   (the same command gave 2.6× and 4.4× for acknowledgements), so one run
   decides nothing.

So M4's fairness work starts at the write path (#88) and the sync it
shares — group commit is the open question it reopens — rather than at the
block cache (#87), which the benchmark will tell if it ever starts to
matter. The big tenant also showed a problem of its own: beside its
import, its own price changes fell behind their schedule by over a
minute, and the import ran at 250 products a second against 1,958 alone
(#70). That is one tenant against itself, not a neighbour, and is left to
#88.

### The typical stack

M6 compares this engine with the stack of [§3](#3-the-problem), built
in `stack/` (#119) and run with one command. Its point is to be the
stack a careful team runs, not one built to lose. Five decisions:

1. **Elasticsearch as the search engine.** The most common of the
   names in §3. Facet counts come from aggregations over nested
   variants, as this engine counts them. A document becomes searchable
   at the next refresh (1 s by default). OpenSearch behaves almost the
   same and is less common. Meilisearch and Typesense are lighter and
   may well search better, but they are less typical of the stack fed by
   CDC; one of them can be a second target later.
2. **Debezium and Kafka as the pipeline.** This is what "fed by CDC"
   means for most teams: Debezium follows Postgres's logical
   replication and writes every changed row into Kafka, which keeps the
   changes when the consumer stops. A pipeline without Kafka, or an
   outbox table polled by a worker, would be lighter, but less typical,
   and an outbox's latency would be a polling interval we chose. The
   pipeline's weight (two more JVMs) is part of what M6 reports.
3. **The sync worker in Rust, in this repository** (`crates/stack`).
   It reads the change events, reads the touched products' current rows
   from Postgres, and sends their documents in one bulk request; then
   it commits its offsets (at least once). It adds no batching wait of
   its own. Ready-made sink connectors cannot fold a product's rows
   into one document, and the Elasticsearch one is not open source. The
   worker mostly waits on the network, so its language matters little;
   the comparison will show how much of the latency is the worker's.
4. **One catalog file loads both systems.** The benchmark catalog is
   exported once as JSON lines (attributes, categories, then each
   product with its variants, stock, categories and related products).
   A loader copies it into Postgres. Elasticsearch is filled by the
   pipeline's first snapshot, which tests the pipeline before anything
   is timed. Generating the catalog twice from one seed would risk two
   generators that differ in silence.
5. **`stack/` at the root, the worker in `crates/`, everything in
   containers.** `stack/run.sh` starts the containers and waits until
   each is healthy, registers the connector, loads, and waits until
   every product is indexed. The worker runs in a container too, so it
   gets the same limits as the rest. Images are pinned by digest. CI
   builds and tests the worker but does not start the stack.

Every setting that is not a product's default is listed in
`stack/SETTINGS.md` with its source: the product's documentation or a
written reason. A setting with no source counts as a bug.

On an M3 Pro (Docker given 8 GB), from nothing to 10,000 products
indexed takes 37 s. A price changed in Postgres is searchable in
Elasticsearch 0.4–1.5 s after its commit (15 changes, 2026-12-08), which
fits a 1 s refresh plus the pipeline. Elasticsearch takes 2.2 GB, Kafka
Connect 1.0 GB, Kafka 0.5 GB, Postgres 0.2 GB at rest.

### Probing over the network

The probe of #14 ran inside the engine's process and read each pending
write's surfaces again as soon as the last read ended. Across a network
neither half of that holds. A read through gRPC costs about 200 µs
instead of about 1 µs. And the stack can keep thousands of writes
pending at once (50 writes a second behind a 60 s TTL), so reading them
back to back would make the probe coarsest exactly when the system is
slowest. #118 moved the probe onto an interface. Five decisions:

1. **One `Target` trait in `probe`, the network in `compare`.** The
   probe keeps every rule: the open-loop schedule, which write a read
   shows, stale reads, the cap. A target only sets a price and reads the
   five surfaces: the price shown, a search filtered by price, the band
   of a facet count. Three targets implement it: the engine in process
   (`InProcess`, which the tests still run), the engine over gRPC
   (`compare::engine::Grpc`, this issue), and the stack (#120). Calls
   block. A network target runs its own async runtime, so the probe's
   threads stay as they were. A copy of the probe per system would have
   let the two drift, and M6 must measure both systems with the same
   code.
2. **A geometric schedule of looks.** A pending write is looked at
   again after the longer of 5 ms and a tenth of its age, and once more
   as soon as it is acknowledged. A result at age *t* is therefore
   precise to the larger of 5 ms and *t*/10, and a write that takes a
   minute is looked at a few dozen times, not twelve thousand.
   This is the histogram's idea again: precision relative to the size of
   what is measured. Several lookers share each surface and always take
   the most overdue product. The report prints the schedule, and how
   late the looks actually started, so that a probe that falls behind
   shows it. In process the schedule stays eager (look again at once,
   one looker), which keeps the earlier numbers comparable.
3. **A cap per write.** A write a surface has not shown 120 s after
   it was due counts as never seen there and is no longer looked at.
   The run ends when every write is seen or capped. The count is printed
   next to each distribution, so a TTL longer than the cap shows up
   as a result and not as a hole.
4. **The probe's own catalog, as a catalog file.** It has one variant
   per product, a number in attribute `n`, and an id that search finds.
   These are what make a read tell which write it shows. The `bench`
   catalog's several variants would hide a price change behind "price
   from". `compare export` writes it in the format of #119. The same
   file loads both systems.
5. **The engine loaded through its front door.** `compare load-engine`
   creates the tenant, applies the schema, and sends the catalog in one
   `Import`. Before anything is timed, `compare probe` checks that
   200 products show their loaded price on all five surfaces. A tenant
   that was already written to fails this check, so each run needs a
   fresh one.

Planting a page cache with a 50 ms TTL in front of the in-process
engine makes the probe report stale reads, and page latencies tens of
milliseconds above the listing's. A test keeps that so.

First run over gRPC on an M3 Pro (2026-12-08). 10,000 products on a
durable LSM, 50 price changes a second for 30 s, 4 readers, 4 lookers
per surface. Acknowledgement p50 3.1–3.6 ms, p99 6–8 ms. Every surface
visible at p50 3.7–4.7 ms, p99 7–10 ms. No stale read and no write
unseen. Reads take 230 µs at p50.

### The stack as a target

#120 wrote the storefront backend a team runs on the stack
(`crates/stack/src/app.rs`) and made it a probe `Target`
(`compare::typical::Stack`). Five decisions:

1. **TTL 300 s,** Django's default cache timeout. Rails, Laravel and
   Spring have no default. It is the one documented number, so we did
   not have to pick our own. #121 also runs shorter TTLs.
2. **Two write policies.** *Median*: the write deletes the product's
   page, and listings and related blocks wait for their TTL. *Tuned*: it
   also deletes every cached page of the product's categories, and every
   related block that shows it, found by a reverse lookup. Each cached
   key is remembered in a Redis set named after its owner, so the tuned
   write can find it without scanning keys. Neither policy refreshes
   Elasticsearch on a write: the pipeline does that.
3. **Cache-aside for pages, listings and related blocks. Elasticsearch
   on every request for search and facets.** Elasticsearch is already
   their cache. The race of cache-aside is kept: a reader can store an
   answer it read just before a write. Most backends keep it too.
4. **Queries that follow the engine's rules.** Every word must match
   in some field, and a last word still being typed is a prefix.
   Facets are counted per variant, against every filter but their
   own, and counted back to products. The card price is the lowest
   among variants in stock. This lets both systems give the same answers
   before anything is timed. Ranking stays Elasticsearch's own.
5. **Agreeing before comparing.** `compare agree` loads the benchmark
   catalog into both systems from one file, then compares 1,509 answers
   across all five surfaces: pages, listings, related blocks, facet
   counts with and without filters, and search result sets. On
   2026-12-08 every answer agreed. A price changed in Postgres alone
   made it fail on six answers, so the check can fail. The probe's own
   check (200 products, five surfaces) runs on the stack as well.

Measuring a cache taught the probe two things. First, a look before the
acknowledgement filled the cache with the old answer just before the
write, so the probe no longer looks before the acknowledgement. Second,
caches all filled at the start of a run expire in step. Writes that
span less than one TTL all meet answers of about the same age. The
listing then looked stale for 270 s at the median instead of about
150 s. So the writes now span a whole TTL (15,000 writes at 50 a
second), after 30 s of readers warming the caches.

First runs (M3 Pro, the stack in Docker with 8 GB, 2026-12-08;
10,000 products, 50 price changes a second for 300 s, 4 readers,
4 lookers per surface; p50 / p99):

| | engine (gRPC) | stack, tuned | stack, median |
|---|---|---|---|
| acknowledgement | 3.8 / 4.9 ms | 6.6 / 23 ms | 3.6 / 8.3 ms |
| page | 4.2 / 5.4 ms | 9.6 / 30 ms | 6.7 / 14 ms |
| listing | 4.8 / 6.4 ms | 11 / 33 ms | 156 / 318 s |
| related | 4.2 / 5.5 ms | 11 / 32 ms | 154 / 318 s |
| facets | 4.5 / 6.1 ms | 1.2 / 272 s | 1.2 / 277 s |
| search | 4.2 / 5.6 ms | 1.2 / 272 s | 1.2 / 281 s |
| stale reads after an ack | 0 | 852,931 | 2,172,571 |

These are not the published comparison (#121, #126). Search and
facets have a tail far beyond a 1 s refresh: the pipeline fell behind
under the probe's load. Whether that is Docker on a Mac or the
pipeline itself is #121's first question.
(Neither: it was the probe. See the next section.)

### Write-to-visible against the stack

#121 runs the comparison and publishes it
([benchmarks](benchmarks.md#write-to-visible-2026-12-08-121)). Before
any number, it had to explain the search tail of the first runs.

**Where the stack's time goes.** Each change event carries the Postgres
commit time (Debezium's `source.ts_ms`), and Kafka stamps when it
received it. The sync worker now logs, every 10 s, how far behind the
commit each batch is in Kafka, at the worker and when Elasticsearch
accepts it, and its own work per batch. Over every run the pipeline
stayed within 1 s of the commit, almost all of it before Kafka; the
worker adds milliseconds. So the tail of minutes was not the pipeline.

**It was the probe.** To learn which write a search shows, the probe
filtered to prices at least that of the product's *newest acknowledged*
write. On a system fresh at the acknowledgement that is exact. On an
index always a second behind a hot product, written every few hundred
milliseconds, the filter always asks for a write the index does not
hold yet, and the older writes it does hold were seen only when writes
to the product stopped. The probe now asks from the *oldest write not
yet seen* (or the newest acknowledged, if older), and facet bands
always include that write's price as a boundary. A read that shows less
than the newest acknowledged write still counts as stale, so nothing is
hidden. A test with an index always 20 ms behind fails on the old
probe. Search on the tuned stack went from p99 296 s to 1.9 s.

All three fairness bugs found so far (the look before the
acknowledgement, caches expiring in step, this one) hurt the stack and
could not show on the engine: each lives where staleness changes what a
read means.

**A bug in the backend, found at the peak.** A write read a product's
set of cached keys, then deleted the keys and the set. A reader
refilling a key between the two steps added it to the set being
deleted, and the key was left in no set: out of reach of later writes,
stale for its TTL. A write now deletes only the keys; a set's TTL is
renewed with every key added, so it outlives them. A test forces the
interleaving against a running stack.

Five decisions (André delegated them, 2026-12-08):

1. **The workload**: the #120 load (10,000 products, 50 price changes a
   second for one TTL, skew 1, 4 readers, 4 lookers per surface), and a
   sale-like peak: 500 a second for 60 s. One writer cannot offer 500 a
   second over the network, so the probe gained **concurrent writers**:
   each product always goes through the same one, so a product's writes
   stay in order. The peak runs on the engine and the tuned stack; the
   median stack's listings are already stale for minutes at 50 a second.
2. **Three runs of each, shown as min–max**, not pooled: a pooled
   histogram hides a run that went wrong, and a range shows how much the
   machine moves.
3. **TTLs**: 300 s for the main runs; 60 s and 30 s for the median
   policy, one run each, to show staleness follows the TTL.
4. **Every report kept**: the JSON of each run and the worker's lag log
   in `docs/results/m6/`, the tables in `docs/benchmarks.md`.
5. **The worker's lag log is published** beside the stack's numbers, so
   a reader can see where its second goes.

What the runs say (M3 Pro, the stack in Docker, p50 / p99):

| | engine | stack, tuned | stack, median |
|---|---|---|---|
| page | 3.8–4.9 / 8.7–8.9 ms | 9.9–10 / 16–17 ms | 7.1–7.3 / 13–14 ms |
| listing, related | 3.8–5.7 / 8.7–9.8 ms | 11–12 / 18–20 ms | 154–156 / 316–318 s |
| search, facets | 3.9–5.4 / 8.8–9.5 ms | 1.02–1.03 / 1.87–1.90 s | 1.03–1.04 / 1.87–1.91 s |
| stale reads | 0 | 43 % of reads | 53 % of reads |

At the peak (500 a second, 8 writers, three runs) both systems fall
behind, counted from when each write was due. The tuned stack is steady:
acknowledgement p50 about 23 ms, p99 7.5–8.1 s. The engine loses the
tail and varies widely: p50 12 ms to 2.65 s, p99 2.3 to 21 s. Writes to
one tenant are serialized by its lock (*one writer per tenant*, [§14](#the-catalog-data-model)); a
profile late in a run put almost all waiting there, and the work under
it in merging scans over the LSM, growing as the run goes on. The engine
still shows every write on every surface at its acknowledgement; the
stack's search stays about 1 s behind its own. Raising one tenant's write
ceiling is open work, not something this benchmark tunes away. (#136, later
the same week: the lock is no longer held through the sync, and on the
laptop the same peak acknowledges at p99 10–13 ms; see
[The tenant's lock is released before the sync](#the-tenants-lock-is-released-before-the-sync-136).)

### When things break

#122 kills a part of each system while the probe runs, and counts what a
shopper meets: an error (**down**) or an old price (**stale**)
([benchmarks](benchmarks.md#when-things-break-2026-12-09-122)).

The probe was built to stop at the first failed call: while freshness
was the only question, a failure meant a broken run. Now a run may carry
a **fault**: a shell command that kills a part, run at a set time, and
one that starts it again after an outage. In such a run a failed call is
counted, not fatal. A looker looks again after a pause; a reader moves
on; a writer sends the same write again (the same idempotency key) until
it is acknowledged, its latency still counted from when it was due. The
report adds failed calls per surface and when, the writes due in the
*failure window* (from the kill until the start or the last failed call)
and when each showed, stale reads in the window, the time until every
one of them showed everywhere, and a timeline second by second.

Five decisions (D1–D3 agreed with André, D4 and D5 delegated,
2026-12-08):

1. **Four failures.** The issue's three (the sync worker stopped for
   30 s, Redis restarted, the engine's process restarted), and Postgres
   restarted: the stack's system of record, the twin of the engine's
   process. Without it, the stack would only ever lose a helper while the
   engine lost its core.
2. **A kill, not a clean stop** (`SIGKILL`). A crash is where a system can
   lose what was in flight, so it is where durability shows. Both should
   lose no acknowledged write: the engine syncs its log before the
   acknowledgement, and Postgres does by default.
3. **What the backend does while Redis is down follows the policy.** The
   median backend fails the request, as Django's cache does by default;
   the tuned one reads Postgres as on a miss and skips a delete that
   fails, as Rails' does. Its connections reconnect as the libraries' do:
   a pool reopens a closed Postgres connection, and redis-rs's connection
   manager reconnects.
4. **A call fails on an error, or with no answer within 1 s.** Without a
   deadline, a call stuck on a dead connection would hold a looker
   exactly when it matters; 1 s is a hundred times any normal call.
5. **A short run built around the failure**: 50 writes a second for
   120 s after the warmup, the kill 30 s after the first write, three
   runs of each.

What the runs say (three runs each):

| failure | down | stale | every write shown |
|---|---|---|---|
| engine process killed | a few calls, within 60 ms | never | after 0.14–0.17 s |
| stack's Postgres killed | 0.6 s, mostly facets | search and facets 14–16 s behind | after 16 s |
| stack's Redis killed, tuned | 0–4 reads | as usual (1–2 s) | after 1.7–2.3 s |
| stack's Redis killed, median | up to about 1 s | listings and related as usual (up to the TTL) | after 3 s to the TTL |
| stack's sync worker killed for 30 s | never | search and facets for 50 s | after 50 s |

No acknowledged write was lost in any run. Two of the stack's numbers
come from defaults of its parts, not from our code: Debezium waits 10 s
before restarting its task after Postgres comes back, and a killed Kafka
consumer keeps its partitions until its 45 s session times out. Both
are in `stack/SETTINGS.md`.

### Read speed and write cost

#123 measures what §5.4 says we will not win: how fast each system
answers, and what a write costs
([benchmarks](benchmarks.md#read-speed-and-write-cost-2026-12-09-123)).
`compare speed` runs closed-loop clients at 1, 4, 16, 64 and 256 at
once, asking the agreement check's questions on the benchmark catalog.

Five decisions (D1 shown to André, the rest delegated, 2026-12-09):

1. **The stack's backend runs in the clients' process.** The stack does
   not pay the hop from a storefront to its backend; the engine pays
   gRPC. It favours the stack, and a loss measured that way is not one
   we arranged.
2. **1 to 256 clients, 10 s each**, three runs: past where throughput
   stops growing on both.
3. **Warm and cold** for pages, listings and related blocks; search and
   facet counts are never kept on either side (§14, *Computed per
   request, never kept*), so warm is cold for them.
4. **A write costs its acknowledgement.** What the stack's pipeline does
   after it is #125's.
5. **The clients are checked**: against a target that answers at once
   they reach millions of requests a second, and their own CPU is
   reported per level. The engine's tenant may keep 100,000 answers, as
   Redis has 1 GB: caches sized for the working set on both sides.

What it found:

- One request at a time, on the Mac, the engine is the faster on every
  kept read (0.13–0.17 ms against 0.26–0.35 ms) and far faster on a
  cold one (a page 0.22 ms against 1.6 ms). On Linux the first lead was
  gone: it had been Docker Desktop's VM between the stack's backend and
  Redis ([Published runs on Linux](#published-runs-on-linux)).
- Under load the stack serves 4–6 times more warm reads (Redis in the
  same process, no hop), and Elasticsearch 2–3 times more searches and
  counts. The engine's searches and counts stop at about 2,500 a second
  with most cores idle: a profile puts the waiting on the storage's
  block cache, whose hits each take a shard's lock to update the LRU
  order, while the hot blocks share a few of its 16 shards. (#139
  measured otherwise: alone, the engine used 11 of 12 cores, and the
  limit was the CPU per request, not the locks; see *Where search and
  facet counts spend their time*.)
- The engine's writes stay near 330–400 a second at any number of
  clients, while Postgres groups commits: a tenant's lock is held
  through the sync (#136).

### Search quality

#124 measures the other loss §17 names: how good search answers are,
against a search engine built for it
([benchmarks](benchmarks.md#search-quality-2026-12-09-124)). `compare
quality` scores each system's first results for judged queries of
Amazon's Shopping Queries Dataset (ESCI).

Five decisions (all delegated, 2026-12-09):

1. **Elasticsearch is asked two ways, the engine one.** With every word
   (as the shop's backend asks it, the engine's only matching) and with
   any word (`multi_match` as it comes, BM25). One number for each would
   mix matching with ranking; two show which of them the loss is.
2. **2,000 queries of the English test split, drawn with a fixed seed**;
   the catalog is every product judged for them (37,406). Enough that a
   difference of 0.02 in mean NDCG is more than noise, small enough to
   load in seconds. English only: the engine's plural rules are
   Portuguese and English, and the dataset's other languages are Spanish
   and Japanese.
3. **One product per ESCI product, one variant**: title; description and
   bullet points as the description; brand and colour as text
   attributes, which the engine searches like Elasticsearch's fields.
4. **Elasticsearch with its default analyzer and with `english`.** The
   default is what the stack runs; `english` is what a team serving
   English would set. Each is its own index, built from the catalog file
   directly: the pipeline has no part in ranking.
5. **NDCG@10 with the dataset authors' gains** (E 1, S 0.1, C 0.01,
   I 0), **recall@100 of Exact products** (100 is the engine's largest
   page), overall, by words in the query and by the dataset's hard
   queries; and the queries that found nothing. Unjudged results count
   as irrelevant on both sides.

What it found:

- Elasticsearch at its best scores 0.620 against the engine's 0.477,
  recall 0.84 against 0.46.
- Half of the gap is matching: one query in five finds nothing when
  every word must match (typos, sizes, a word no product has), and
  Elasticsearch asked that way finds nothing nearly as often. The other
  half is ranking, and only about 0.02 of it is BM25 and stemming on the
  same matches; the rest is products missing a word that BM25 still
  ranks.
- So the first thing to add, if a store asks, is not BM25: it is the
  fallback that [Search](#search) decision 1 left out, answering a query
  that finds nothing with the products that match most of its words.

### What there is to run

#125 puts §5.3's cost in numbers: the parts each system runs, what they
take at rest and under the #121 load, and the code written so they
agree ([benchmarks](benchmarks.md#what-there-is-to-run-2026-12-09-125)).

Five decisions (all delegated, 2026-12-09):

1. **Code in three groups, counted the same way on both sides**: what
   keeps copies in agreement (the sync worker, the search document, the
   cache's reads and invalidation), reading and writing, and
   configuration. Lines not blank and not only comments; tests and the
   benchmark's tools left out (`crates/compare/glue/count.py`). Reading
   code is not called glue, but its size shows.
2. **The engine in a container too** (`Dockerfile`, `compose.yaml`), so
   one set of counters measures every part: `docker stats` for memory,
   each container's `cpu.stat` for CPU, `du` for disk.
3. **The #121 load**, 50 price changes a second with readers, on the
   tuned stack: a shop's steady state, not a peak.
4. **Data directories for disk**, images listed apart.
5. **Mean and peak memory**, sampled once a second; CPU exact from the
   counters, and per 1,000 reads, since each system served as many
   reads as it could.

What it found:

- Under load the engine takes 75–78 MiB and 0.7 of a core; the stack
  3.9–4.0 GiB and 2.7–3.4 cores, three JVMs holding most of the memory.
  Per 1,000 reads the engine's parts use 301–312 ms of CPU, the stack's
  665–908 ms, and at rest the stack still uses half a core, most of it
  Kafka.
- 549 lines of the stack exist only so its copies agree; the engine
  needs none.
- Kafka's log was not in its volume; the stack's compose file now says
  where it goes.

### Published runs on Linux

#126 runs #121, #122, #123 and #125 again on one Linux machine, so that
a stranger can repeat them, and the Linux numbers replace the Mac's in
the published tables
([benchmarks](benchmarks.md#the-machine-2026-12-10-126)).

Five decisions (all delegated, 2026-12-09):

1. **An AWS `c7g.4xlarge` on EBS gp3.** It has 16 Graviton3 cores,
   32 GB and a 100 GB network disk, the kind of disk a production
   database runs on. These are the same cores as the `c7gd` of #88,
   without the local NVMe nobody would use here. US$0.58 an hour.
2. **One machine, cores split in half.** Every container of the system
   being measured runs on cores 0–7, and the clients, with the stack's
   backend inside them, on cores 8–15. The split is even because the
   stack's backend does real work on the clients' side.
3. **#121, #122, #123 and #125 again**, three runs each, everything as
   on the Mac. #124 is not run again: its scores do not depend on the
   machine.
4. **The Linux numbers replace the Mac's** in the published tables.
   The Mac's raw reports stay, marked as a laptop's.
5. **bash and the AWS CLI**: one script (`crates/compare/linux/aws.sh`)
   creates the machine, installs, runs, copies the results back and
   deletes what it created, also on a failure. The machine also
   switches itself off after 12 hours.

What it found:

- **A bug only Linux shows.** The gRPC server left Nagle's algorithm
  on. An answer leaves in two writes, and the second waited for the
  client to acknowledge the first, which Linux delays by up to 40 ms.
  So every call on a quiet connection took 40 ms. macOS's loopback hid
  it. The server now sets `TCP_NODELAY`, and the engine's runs were
  made again.
- **The stack got faster than on the Mac**, because Docker Desktop's VM
  is gone from its path. Its acknowledgement and its pages, listings
  and related blocks are now as fast as the engine's, and one warm read
  is 0.06 ms against the engine's 0.20 ms. At the sale-like peak it
  keeps up, while the engine falls 14 s behind at the p50, in every run.
- **What §5.1 is about did not move.** The engine shows every write on
  every surface at its acknowledgement. The stack's search and facets
  stay about 1 s behind its acknowledgement, 14–17 s after Postgres
  restarts, and 50 s after its worker crashes.
- **The engine's write path is now the clearest loss.** One write at a
  time takes 3.4 ms against Postgres's 1.4–2.2 ms, on the same disk.
  Under load the engine stays at about 350 a second, against
  3,900–4,500, and that is the peak's whole story (#136). (Fixed by
  #136: rerun, 3,700–3,900 a second, and the engine keeps up with the
  peak. One write alone still takes 3.4 ms.)
- **Search and facet counts under load** stop at 1,400–1,600 a second on
  8 cores, against Elasticsearch's 3,400–9,000 (#139). (#139: the CPU
  per request, not the block cache's locks; facet counts 3.2–4.2 times
  cheaper on the laptop, search about 10 %. Rerun on Linux: facet
  counts 8.7k a second, level with Elasticsearch; search 1.8k.)

### The side-by-side demo

#127 puts the comparison on one screen: the demo store's clothes catalog
in both systems, one price change sent to both, and every surface that
shows the price read again on each side until it shows the new one
(`/side-by-side` in the [demo store](../apps/demo-store), recording in
`images/side-by-side.gif`). It is a showcase, not a measurement: the
tables above are the results, and the page says so.

Five decisions (all delegated, 2026-12-10):

1. **The stack is reached through `stack serve`**, a small HTTP server
   (axum) over `stack::app`, the backend the tables measure. Writing a
   second backend in TypeScript would have shown different code, with
   different bugs. The server is demo code and is not counted as glue.
   It adds a network hop the stack did not pay in #123, as a real
   storefront's backend would.
2. **One policy per run, tuned by default, named on screen.** A switch
   on the page would make two backends share one Redis. A median write
   would then leave listings stale for a tuned reader, so neither
   column would show either policy. `side-by-side.sh median` runs the
   other one, and the column's heading says which policy runs and what
   it deletes. The recording shows tuned: the stack at its best.
3. **The demo store's clothes catalog, written as a catalog file.** The
   seed's product plan is shared. `seed` turns it into SDK writes, and
   `npm run catalog-file` into the file that `compare load-engine` and
   `stack/run.sh load` both read. `compare agree` then checks that the
   two answer alike on every surface before the page opens.
4. **A page in the demo store with two columns of five surfaces.** These
   are the product page, its card in the category listing, in another
   product's related block and in a search for its title, and the
   category's facet count at the new price. The page reads both sides
   about every 100 ms, without a version, as another shopper would.
   Both writes are sent at once from the server. A surface's time is a
   window after its own side's acknowledgement: from the start of the
   last read that missed the change to the end of the first that saw
   it. Facets count products at the new price rather than reading a
   price, because a product's other variants may keep the old one.
5. **One script, and a recording anyone can make again.**
   `apps/demo-store/side-by-side.sh` builds, starts the stack afresh,
   loads both, checks they agree, and runs `stack serve` and the store.
   `npm run record` drives headless Chrome over the DevTools protocol
   and turns its screencast into a GIF with ffmpeg, so there is nothing
   to install.

What it shows, on a MacBook with Docker Desktop: both
acknowledgements in 6–30 ms. Every engine surface and the stack's
page, listing and related block (tuned) show the change at the first
read after the acknowledgement, under 100 ms. The stack's search and
facets catch up 0.6–1.7 s later, which is the one-second lag of the
tables. Under median, the stack's listing keeps the old price after
its page has the new one.

### The comparison, published

#128 closes M6 by putting every result of #121–#126 on one page,
[comparison.md](comparison.md). The rule is the one this section
began with: a comparison is believed only if its losses are as easy to
find as its wins.

Four decisions (agreed with André, 2026-12-10):

1. **A summary page that links down.** `comparison.md` holds the claim,
   the method in a page and one table: freshness, failures, running
   cost, speed and search quality, each row with both systems and
   which is better. Every row links to its full table in
   [benchmarks](benchmarks.md#against-the-typical-stack), where the
   numbers live. Moving the tables would have broken every link to
   them already published.
2. **The README's headline is the freshness number with a loss in the
   same sentence.** Every surface under 7 ms at p99 and no stale read;
   the stack's search and facets 1.9 s and 35 % stale reads; the stack
   writes about 10 times faster and ranks search better. (v0.7.0: after
   #136 the writes are close, so the headline names cached reads,
   searches and a single write instead.)
3. **An invitation before the announcement.** An issue labelled
   `fairness`, opened with v0.6.0 and pinned, asks people who run
   Postgres, Redis, Debezium, Kafka or Elasticsearch where the stack's
   setup is worse than theirs. Every suggestion is measured again and
   published, even when the engine looks worse. The wider announcement
   waits about a week for it.
4. **v0.6.0 is tagged at once**, so the invitation points at the
   version that was measured. A suggestion that changes a number
   becomes a later release.

What M6 says, in one line each:

- **Freshness holds.** No read after an acknowledgement showed an old
  price, on any surface, in any run. The stack's search and facets are
  about 1 s behind, and 15–50 s behind after a crash.
- **Running it is cheaper.** One process, about 50 times less memory,
  no code to keep copies in agreement.
- **Raw speed is the stack's.** Cached reads, searches and counts, and
  writes to one tenant, which is the whole story of the sale-like peak
  ([#136](https://github.com/andrevnobre/commerce-db/issues/136),
  [#139](https://github.com/andrevnobre/commerce-db/issues/139)).
  (v0.7.0 closed both: writes to one tenant are within 9–17 % of the
  tuned stack, the peak is about even, and facet counts level with
  Elasticsearch.
  Cached reads, searches and a single write are still the stack's;
  [#148](https://github.com/andrevnobre/commerce-db/issues/148) is the
  next step on searches.)
- **Search quality is the stack's.** The first fix is a fallback for
  queries that find nothing ([Search quality](#search-quality)).

## Open questions

- What the CDC ingest layer actually looks like — see the note in
  [§16](#16-adoption-strategy). On the critical path to the first adopter and
  the least designed; parked until the engine exists to be fed.
- Confirming per-request tenant addressing
  ([§7](#tenants-are-named-per-request)) — constrained by
  [§12](#12-control-plane): it must not expose tenant-to-node mapping to
  clients
- Whether a full catalog re-sync is applied as a diff or as a staged snapshot
  swapped in atomically ([§7](#bulk-import-is-a-separate-path))
- Whether credentials should also be carried by mutual TLS, mapped to
  the same credential records, for providers that already run a
  certificate authority ([§14](#credentials-and-roles))
- What the control plane's reconciliation loop actually observes to drive edge
  placement (read origin telemetry? explicit provider declaration?)
- The exact built-in shape catalog, and how shape definitions are versioned and
  migrated when a provider changes one
- Whether shape registration is online or requires a reindex window
- How a tenant larger than a single node is split, and how per-tenant quotas and
  eviction budgets aggregate across those shards
  ([§10](#10-deployment-topology))
- The session-consistency mechanism that makes read-your-writes hold across the
  mesh, and whether it is opt-in per shape or always on
  ([§10](#10-deployment-topology))
- Where cart state actually lives — memory-first with lazy persistence is the
  likely answer given its write profile, but nothing has decided it
  ([§14](#14-structures-above-the-storage-layer))
- How inventory decrements avoid serialising on a single key under peak
  contention — escrow partitioning is the known approach, but the escrow size
  policy, the rebalancing loop, and the behaviour when stock runs genuinely low
  are all undesigned. See [§15](#15-behaviour-under-load).
- How the term index switches analyzer versions without a window of
  missing results (#51; see *Text analysis* in
  [§14](#14-structures-above-the-storage-layer))
- How a provider watches write-to-visible latency across nodes: each node
  reports its tenants' since #84 ([§14](#the-inspection-audit-and-write-to-visible-per-tenant)),
  but nothing yet scrapes it, alerts on it, or adds the network in front
  ([§5.1](#51-write-to-visible-latency-primary))
- Where phase 2 meets the payment provider: how an order's payment state is
  updated from provider callbacks without reintroducing the reconciliation jobs
  this project exists to remove ([§4](#4-scope-and-non-goals))
- Whether hot answers should be recomputed after a write rather than only
  dropped, once the benchmarks show what the first read after a write
  costs ([§14](#the-invalidation-closure))
- How the closure reaches answers held elsewhere — replicas, an edge
  cache, a provider's CDN through the invalidation stream — where they do
  not die with the process ([§14](#the-invalidation-closure))
- Whether a tenant's reads need a bound on the CPU they take: nothing
  measured asks for one once the benchmark stopped slowing itself (#88,
  [§14](#fair-writes)), but a node truly out of cores was never tested;
  and whether the answer weights should be checked against the allocator
  ([§14](#fair-memory))
- Whether a big tenant should get a storage of its own inside a node:
  it took small tenants' write p99 from 1.7 to 1.1 times alone, at the
  cost of a second log, memtables and compaction
  ([benchmarks](benchmarks.md#the-measuring-mistake-2026-12-07-88))
- How the invalidation stream resumes after a version: how many recent
  closures are kept, and when a subscriber gets a reset instead
  ([§14](#the-wire-protocol))
- How a tenant is deleted: every key in its space, possibly millions,
  needs a range delete the LSM does not have, and the name and id must
  never come back with old data under them
  ([§14](#tenant-settings))
- Whether calls honour deadlines, which needs the engine's work to be
  cancellable or bounded ([§14](#the-wire-protocol))
- Whether versions should be comparable in the contract, so that clients
  other than the SDKs can keep the newest of several
  ([§14](#client-libraries))
- Whether a category tree belongs among the built-in shapes, as the menu a
  storefront needs and the demo store builds from inspection
  ([§14](#the-demo-store))
- How shape versions are reported across nodes, and whether a shape
  registered per store type (wine shops, shoe shops) rather than per
  tenant is worth its own object ([§14](#registering-shapes))
- Whether the schema's enum values need paging, for an attribute with
  thousands of them, such as brands ([§14](#introspection-of-shapes-and-schema))
- Whether shapes may order by an attribute: it needs a sort index per
  attribute, built while writes arrive, which no registration builds yet
  ([§14](#registered-shapes))
