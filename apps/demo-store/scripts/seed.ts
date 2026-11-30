// npm run seed -- <store>: creates a store and loads the demo catalog.
// Talks to $COMMERCEDB_ADDR, 127.0.0.1:50051 by default.

import { connect } from "@commerce-db/sdk";

import { seed } from "../lib/seed.ts";

const tenant = process.argv[2] ?? "loja-demo";
const conn = connect(process.env["COMMERCEDB_ADDR"] ?? "127.0.0.1:50051");
try {
  await conn.createTenant(tenant);
  const products = await seed(conn.store(tenant));
  console.log(`created ${tenant} with ${products} products`);
} finally {
  conn.close();
}
