// Against a real server at $COMMERCEDB_ADDR, as CI runs it; skipped
// without it. Also the example the SDK exists for: connect, load, read,
// sell, retry, oversell.

import assert from "node:assert/strict";
import { it } from "node:test";

import { brl, Code, CommerceDbError, connect, op } from "../src/index.ts";

const addr = process.env["COMMERCEDB_ADDR"];

it("works against the server", { skip: !addr && "set COMMERCEDB_ADDR to a running commerce-db" }, async () => {
  const conn = connect(addr!);
  try {
    const tenant = `sdk-ts-${Date.now()}-${process.pid}`;
    await conn.createTenant(tenant);
    const store = conn.store(tenant);

    // Load a catalog in one atomic request.
    await store.apply(
      "setup",
      op.putCategory({ id: "camisetas", name: "Camisetas", slug: "camisetas" }),
      op.upsertProduct({
        id: "camiseta-basica",
        status: "active",
        title: "Camiseta básica",
        variants: [{ sku: "CB-M", price: brl(4990) }],
      }),
      op.upsertProduct({
        id: "camiseta-listrada",
        status: "active",
        title: "Camiseta listrada",
        variants: [{ sku: "CL-M", price: brl(4990) }],
      }),
      op.adjustStock("CB-M", 10),
      op.linkCategory("camiseta-basica", "camisetas"),
      op.linkRelated("camiseta-basica", "camiseta-listrada"),
    );

    // A write, then a read through the same Store: it sees the write.
    await store.setPrice("CB-M", brl(3990));
    const page = await store.getProduct("camiseta-basica");
    assert.equal(page?.priceFrom?.amountMinor, 3990);
    assert.equal(page?.variants[0]?.stock, 10);

    // A sale keyed by its order: a retry of it applies nothing.
    const first = await store.apply("pedido-1001", op.adjustStock("CB-M", -1));
    const retry = await store.apply("pedido-1001", op.adjustStock("CB-M", -1));
    assert.deepEqual(first.results, [{ kind: "stock", stock: 9 }]);
    assert.deepEqual(retry.results, first.results);
    assert.ok(retry.replayed);

    // Listing and related block.
    const listing = await store.listCategoryPage("camisetas");
    assert.deepEqual(listing?.products.map((c) => [c.id, c.priceFrom?.amountMinor]), [["camiseta-basica", 3990]]);
    const related = await store.relatedBlock("camiseta-basica");
    assert.deepEqual(related?.map((c) => c.id), ["camiseta-listrada"]);
    assert.equal(await store.getProduct("nope"), undefined);

    // An oversell: typed, with what was there.
    await assert.rejects(store.adjustStock("CB-M", -50), (error) => {
      assert.ok(error instanceof CommerceDbError);
      assert.equal(error.code, Code.FailedPrecondition);
      assert.equal(error.opIndex, 0);
      assert.deepEqual(error.insufficientStock, { sku: "CB-M", stock: 9 });
      return true;
    });

    // Unlinks report whether there was an edge.
    const unlinks = await store.apply(
      undefined,
      op.unlinkRelated("camiseta-basica", "camiseta-listrada"),
      op.unlinkRelated("camiseta-basica", "camiseta-listrada"),
    );
    assert.deepEqual(unlinks.results, [
      { kind: "unlinked", unlinked: true },
      { kind: "unlinked", unlinked: false },
    ]);

    // Inspection sees the same data.
    const inspector = conn.inspector();
    assert.ok((await inspector.listTenants()).includes(tenant));
    const products = await inspector.listRecords(tenant, "product");
    assert.deepEqual(products.records.map((r) => r.id), ["camiseta-basica", "camiseta-listrada"]);
    const detail = await inspector.getRecord(tenant, "product", "camiseta-basica");
    assert.ok(detail?.entries.some((e) => e.key.endsWith("Stock)") && e.value.includes("quantity: 9")));
    assert.deepEqual(detail?.product?.variants[0], {
      sku: "CB-M",
      attributes: {},
      price: { amountMinor: 3990, currency: "BRL" },
      stock: 9,
      available: true,
    });
    assert.equal(await inspector.getRecord(tenant, "product", "nope"), undefined);
    const explained = await inspector.explain(tenant, { getProduct: "camiseta-basica" });
    assert.ok(explained.tags.some((t) => t.kind === "product" && t.id === "camiseta-basica"));
    const [latest] = await inspector.recentClosures(tenant, 1);
    assert.ok(latest && latest.changed.some((t) => t.kind === "related"));
    const stats = await inspector.stats(tenant);
    assert.ok(stats.closures > 0 && stats.tenant !== undefined);

    // A store that does not exist.
    await assert.rejects(conn.store("no-such-store").getProduct("x"), (error) => {
      assert.ok(error instanceof CommerceDbError);
      assert.equal(error.code, Code.NotFound);
      return true;
    });
  } finally {
    conn.close();
  }
});
