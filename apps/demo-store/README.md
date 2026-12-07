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
