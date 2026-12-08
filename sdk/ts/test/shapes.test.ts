// Registered shapes against a real server at $COMMERCEDB_ADDR; skipped
// without it.

import assert from "node:assert/strict";
import { it } from "node:test";

import { brl, Code, CommerceDbError, connect, decimalText, op } from "../src/index.ts";

const addr = process.env["COMMERCEDB_ADDR"];
const token = process.env["COMMERCEDB_TOKEN"];

it("registers and calls shapes against the server", { skip: !addr && "set COMMERCEDB_ADDR to a running commerce-db" }, async () => {
  const conn = connect(addr!, { token });
  try {
    const tenant = `sdk-ts-shapes-${Date.now()}-${process.pid}`;
    await conn.createTenant(tenant);
    const store = conn.store(tenant);
    await store.apply(
      "setup",
      op.putCategory({ id: "camisetas", name: "Camisetas", slug: "camisetas" }),
      op.upsertProduct({
        id: "camiseta-basica",
        status: "active",
        title: "Camiseta básica",
        variants: [{ sku: "CB-M", price: brl(4990) }],
      }),
      op.linkCategory("camiseta-basica", "camisetas"),
    );

    // A refused shape says where and what instead.
    const refused = await conn.validateShape(tenant, "DEFINE SHAPE bad () AS SELECT * FROM product").catch((e) => e);
    assert.ok(refused instanceof CommerceDbError);
    assert.equal(refused.code, Code.InvalidArgument);
    assert.equal(refused.shapeProblems.length, 1);
    assert.equal(refused.shapeProblems[0]!.line, 1);
    assert.ok(refused.shapeProblems[0]!.instead.length > 0);

    const info = await conn.registerShape(
      tenant,
      `DEFINE SHAPE listing (category, n) AS
         SELECT product.id, product.price FROM product
         WHERE product IN CATEGORY $category LIMIT $n`,
    );
    assert.ok(info.version > 0 && info.kept);
    assert.equal(info.cost.answers, 100, "1 category × 100 limits");
    assert.ok(info.cost.bytesPerAnswer > 0);
    assert.deepEqual(info.params, [
      { name: "category", type: "text" },
      { name: "n", type: "integer" },
    ]);

    const shapes = await conn.listShapes(tenant);
    assert.deepEqual(
      shapes.map((s) => [s.name, s.builtIn]),
      [
        ["get_product", true],
        ["list_category_page", true],
        ["related_block", true],
        ["facet_counts", true],
        ["search_products", true],
        ["listing", false],
      ],
    );
    assert.equal(shapes[5]!.method, "Storefront.Call");
    assert.deepEqual(await conn.getSchema(tenant), []);

    const rows = await store.call("listing", { category: "camisetas", n: 10 });
    assert.equal(rows.found, true);
    assert.deepEqual(rows.rows, [["camiseta-basica", brl(4990)]]);

    // A write, then a call through the same Store: it sees the write.
    await store.setPrice("CB-M", brl(3990));
    const after = await store.call("listing", { category: "camisetas", n: 10 });
    assert.deepEqual(after.rows[0]![1], brl(3990));

    const mistyped = await store.call("listing", { category: 1, n: 1 }).catch((e) => e);
    assert.equal(mistyped.code, Code.InvalidArgument);
    await conn.dropShape(tenant, "listing");
    const dropped = await store.call("listing").catch((e) => e);
    assert.equal(dropped.code, Code.NotFound);
    assert.equal(decimalText({ units: 75n, scale: 2 }), "0.75");
    assert.equal(decimalText({ units: -5n, scale: 3 }), "-0.005");
  } finally {
    conn.close();
  }
});
