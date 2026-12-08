# commerce-db TypeScript SDK

For Node 24 or later.

```ts
import { brl, connect, op, CommerceDbError } from "@commerce-db/sdk";

// Every call carries a credential: a token the server's Admin service made.
const conn = connect("127.0.0.1:50051", { token: process.env.COMMERCEDB_TOKEN });
const store = conn.store("loja-demo");

// One write: idempotent, retried safely on UNAVAILABLE.
await store.setPrice("CB-M", brl(4990));

// A read through the same Store sees that write.
const page = await store.getProduct("camiseta-basica");

// Several operations, atomically, keyed by the order they belong to:
// sending it again applies nothing and returns the same results.
const ack = await store.apply("pedido-1001", op.adjustStock("CB-M", -1), op.adjustStock("CB-G", -2));

// Search: every word typed, filters, facet counts over the result.
const results = await store.search({
  text: "camiseta azu",
  filters: [{ kind: "values", attribute: "size", values: ["M"] }, { kind: "price", currency: "BRL", max: 10000 }],
  facets: [{ kind: "values", attribute: "colour" }, { kind: "price", currency: "BRL", boundaries: [5000, 10000] }],
  sort: { lowestPrice: "BRL" },
});

// A whole catalog, as one import: chunks at bulk priority, resumed by
// sending it again. Replace deletes the products it does not mention.
const result = await store.import("erp-2026-12-06", ops, { mode: "replace" });

// A shape of your own (docs/shapes.md), registered once, then called by
// name; its answers are kept fresh like the built-in shapes'.
await conn.registerShape(
  "loja-demo",
  `DEFINE SHAPE ofertas (categoria, n) AS
     SELECT product.id, product.title, product.price FROM product
     WHERE product IN CATEGORY TREE $categoria AND PURCHASABLE
     ORDER BY product.price['BRL']
     LIMIT $n`,
);
const offers = await store.call("ofertas", { categoria: "camisetas", n: 6 });
// offers.rows: [["camiseta-basica", "Camiseta básica", { amountMinor: 3990, currency: "BRL" }], ...]

// Errors say what to do next, and what failed.
try {
  await store.adjustStock("CB-M", -50);
} catch (error) {
  if (error instanceof CommerceDbError && error.insufficientStock) {
    console.log(error.insufficientStock.sku, "has", error.insufficientStock.stock);
  }
  // A refused shape: each problem with its line, why, and what instead.
  for (const p of (error as CommerceDbError).shapeProblems ?? []) console.log(`line ${p.line}: ${p.message}`);
}
```

Answers and inputs are plain objects with numbers. Prices and stock
levels are exact up to 2^53; the SDK refuses anything else rather than
round it. The generated messages are in `src/gen`, for anything the SDK
does not cover.

- `npm run generate` after changing the contract; CI checks that the
  committed code matches.
- `npm test` runs the tests against an in-memory fake; with
  `COMMERCEDB_ADDR` set to a running server, also end to end. Tests run
  the TypeScript sources directly, under Node's type stripping.
- `npm run build` compiles to `dist/`.

What the SDK adds over the generated code, and why, is in
[`docs/design.md`](../../docs/design.md) §14, *Client libraries*.
