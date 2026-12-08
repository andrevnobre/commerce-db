// npm run seed -- [<store> [<catalog>]]: creates a store and loads a demo
// catalog into it — "roupas" (clothes, the default) or "adega" (wine).
// With no store named, creates both demo stores: loja-demo with clothes and
// adega-demo with wine, two tenants with their own attributes side by side.
// Talks to $COMMERCEDB_ADDR, 127.0.0.1:50051 by default, with the
// credential in $COMMERCEDB_TOKEN: one with admin over every tenant, since
// it creates the stores.

import { connect } from "@commerce-db/sdk";

import { catalogs, OFFERS, seed } from "../lib/seed.ts";

const [named, catalogName] = process.argv.slice(2);
const stores: [string, string][] = named
  ? [[named, catalogName ?? "roupas"]]
  : [
      ["loja-demo", "roupas"],
      ["adega-demo", "adega"],
    ];
const conn = connect(process.env["COMMERCEDB_ADDR"] ?? "127.0.0.1:50051", {
  token: process.env["COMMERCEDB_TOKEN"],
});
try {
  for (const [tenant, name] of stores) {
    const catalog = catalogs[name];
    if (!catalog) {
      throw new Error(`no catalog ${JSON.stringify(name)}: ${Object.keys(catalogs).join(", ")}`);
    }
    await conn.createTenant(tenant);
    const products = await seed(conn.store(tenant), catalog);
    await conn.registerShape(tenant, OFFERS);
    console.log(`created ${tenant} with ${products} products (${name}), and the shape ofertas`);
  }
} finally {
  conn.close();
}
