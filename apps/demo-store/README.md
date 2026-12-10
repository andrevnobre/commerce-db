# Demo store

A Next.js app on commerce-db, in three areas:

- **Store** — what a shopper sees: categories, listings, product pages,
  related blocks, a search box and facet filters, each read through a
  built-in shape, with the version it is correct at and a link to what it
  is made of (or a note that it was computed for this read from the
  index, for facets and search). The facet filters are each store's own
  attributes, read from its schema (`GetSchema`); the home page's offers
  are a shape the store registered in the shape language, called by
  name.
- **Manage** — forms over typed writes: products and variants, prices,
  stock, availability, categories, links, attributes. Each form is one
  atomic, idempotent request; the page shows its Ack or its error.
- **Inspect** — the engine's inspection API: hit rate, each write's
  closure as it happens, every stored key of a record, and the tags an
  answer depends on.

`npm run seed` makes two stores, two tenants of one server: `loja-demo`
sells clothes, sized and coloured; `adega-demo` sells wine, by bottle and
grape. Each has its own attributes, catalog and versions, and neither
sees the other's products. Both register the same shape, `ofertas` — the
cheapest products a shopper can buy now — checked against each store's
own schema. `npm run seed -- <store> [roupas|adega]` makes one more.

Change a price in Manage, and Store shows it on the next page — while
Inspect shows the write dropping exactly the answers that showed the old
price.

## Running it

```sh
export COMMERCEDB_TOKEN=$(openssl rand -hex 32) # the first admin credential
cargo run --release -p server                  # commerce-db on 127.0.0.1:50051
cd apps/demo-store                             # (another terminal, same token)
npm install
npm run seed                                   # optional: two stores, clothes and wine
npm run dev                                    # http://localhost:3000
```

`COMMERCEDB_ADDR` points it at another server, and `COMMERCEDB_TOKEN` is
the credential it sends: on a server with none yet, the server takes it
as its first admin credential. `npm run dev` and
`npm run build` build the [TypeScript SDK](../../sdk/ts) first.

The browser talks to Next, and Next to commerce-db through the SDK: the
browser never talks to the engine (`docs/design.md` §7). Each visitor's
latest write version is kept in a cookie and sent with every read, so a
page loaded after a write always shows it.

## Side by side

`/side-by-side` puts the same price change on two backends: commerce-db,
and the typical stack the [comparison benchmark](../../docs/benchmarks.md)
measures (Postgres, Redis, Debezium, Kafka, a sync worker and
Elasticsearch). The stack is reached through `stack serve`, which runs the
same backend code the benchmark runs, over HTTP.

![One price change sent to commerce-db and to the typical stack: every engine surface shows it at the first read; the stack's search and facets about a second later](../../docs/images/side-by-side.gif)

The page shows five places that hold the price, on each side:

- the product page;
- its card in the category listing;
- its card in another product's related block;
- its card in a search for its title;
- the category's facet count at the new price.

Each side is read about every 100 ms, as another shopper would read it.
Each place turns green when it shows the new price, with how long after
that side's acknowledgement.

```sh
apps/demo-store/side-by-side.sh          # or: side-by-side.sh median
# then http://localhost:3000/side-by-side
```

The script needs Docker, Rust and Node. It builds the binaries and starts
the stack afresh: anything it held is deleted. It writes this store's
clothes catalog as a catalog file (`npm run catalog-file`) and loads it
into both systems. The engine runs on 127.0.0.1:50052, with its data in a
temporary directory. Before the store starts, the script checks that the
two systems give the same answers (`compare agree`).

The stack's policy is `tuned` by default: a price change deletes the
product page, its listings and every related block that shows it. With
`median`, the change deletes only the page, as most shops do. Listings
and related blocks then keep the old price until their 5-minute TTL runs
out. While the demo runs, `npm run record` records
`docs/images/side-by-side.gif` again.
