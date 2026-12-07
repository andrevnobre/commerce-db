// Against a real server at $COMMERCEDB_ADDR, as CI runs it; skipped
// without it. Also the example the SDK exists for: connect, load, read,
// sell, retry, oversell.

import assert from "node:assert/strict";
import { it } from "node:test";

import { brl, Code, CommerceDbError, connect, op } from "../src/index.ts";

const addr = process.env["COMMERCEDB_ADDR"];
const token = process.env["COMMERCEDB_TOKEN"];

it("works against the server", { skip: !addr && "set COMMERCEDB_ADDR to a running commerce-db" }, async () => {
  const conn = connect(addr!, { token });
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
    assert.ok(stats.tenant.keptBytes > 0 && stats.answerBytes >= stats.tenant.keptBytes);
    // Every apply above took time to be visible, counted for the store.
    const visible = stats.tenant?.writeToVisible;
    assert.ok(visible && visible.count > 0 && visible.p99Ms <= visible.maxMs);

    // Settings apply at once; a suspended store is refused, then served.
    const set = await conn.setTenantSettings(tenant, { maxAnswers: 1 });
    assert.deepEqual(
      [set.settings, set.inEffect],
      [{ maxAnswers: 1 }, { maxAnswers: 1, maxAnswerBytes: 64 * 1024 * 1024 }],
    );
    assert.ok(set.configVersion >= set.changedAt);
    assert.equal((await inspector.stats(tenant)).tenant?.budget, 1);
    assert.equal((await conn.suspendTenant(tenant)).suspended, true);
    await assert.rejects(store.getProduct("camiseta-basica"), (error) => {
      assert.ok(error instanceof CommerceDbError);
      assert.equal(error.code, Code.FailedPrecondition);
      assert.equal(error.tenantSuspended, true);
      return true;
    });
    assert.equal((await conn.resumeTenant(tenant)).suspended, false);
    await store.getProduct("camiseta-basica");
    const reset = await conn.setTenantSettings(tenant, {});
    assert.deepEqual(reset.settings, {});
    assert.equal(reset.inEffect.maxAnswers, 10_000);
    assert.equal((await conn.getTenant(tenant)).changedAt, reset.changedAt);

    // A full store may not add, but may still change a price.
    await conn.setTenantSettings(tenant, { maxStoredBytes: 1 });
    await assert.rejects(
      store.apply(undefined, op.putCategory({ id: "bones", name: "Bonés", slug: "bones" })),
      (error) => {
        assert.ok(error instanceof CommerceDbError);
        assert.equal(error.code, Code.ResourceExhausted);
        assert.deepEqual(error.quotaExceeded, { quota: "storedBytes", retryAfterMs: 0 });
        return true;
      },
    );
    await store.setPrice("CB-M", { amountMinor: 4190, currency: "BRL" });
    const usage = (await inspector.stats(tenant)).tenant?.usage;
    assert.ok(usage && usage.storedBytes > 0 && usage.refusedForBytes === 1 && usage.maxStoredBytes === 1);
    await conn.setTenantSettings(tenant, {});

    // Without a credential, nothing goes through.
    const anonymous = connect(addr!);
    try {
      await assert.rejects(anonymous.store(tenant).getProduct("camiseta-basica"), (error) => {
        assert.ok(error instanceof CommerceDbError);
        assert.equal(error.code, Code.Unauthenticated);
        return true;
      });
    } finally {
      anonymous.close();
    }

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

it("searches and counts facets against the server", { skip: !addr && "set COMMERCEDB_ADDR to a running commerce-db" }, async () => {
  const conn = connect(addr!, { token });
  try {
    const tenant = `sdk-ts-search-${Date.now()}-${process.pid}`;
    await conn.createTenant(tenant);
    const store = conn.store(tenant);
    await store.apply(
      "setup",
      op.putCategory({ id: "roupas", name: "Roupas", slug: "roupas" }),
      op.upsertProduct({ id: "camiseta-basica", status: "active", title: "Camiseta básica", variants: [{ sku: "CB-M", price: brl(2990) }] }),
      op.upsertProduct({ id: "camiseta-polo", status: "active", title: "Camiseta polo", variants: [{ sku: "CP-M", price: brl(8990) }] }),
      op.upsertProduct({ id: "caneca", status: "active", title: "Caneca", variants: [{ sku: "CN-U", price: brl(2990) }] }),
      op.linkCategory("camiseta-basica", "roupas"),
      op.linkCategory("camiseta-polo", "roupas"),
    );

    // Typing narrows; the mug is never a T-shirt.
    const typing = await store.search({ text: "camisetas pol", sort: { highestPrice: "BRL" } });
    assert.deepEqual(typing?.products.map((p) => p.id), ["camiseta-polo"]);
    const ids = async () =>
      (await store.search({ text: "camiseta ", sort: { highestPrice: "BRL" } }))?.products.map((p) => p.id);
    assert.deepEqual(await ids(), ["camiseta-polo", "camiseta-basica"]);

    // A new price is in the next search through this Store.
    await store.setPrice("CB-M", brl(9990));
    assert.deepEqual(await ids(), ["camiseta-basica", "camiseta-polo"]);

    const counts = await store.facetCounts({
      category: "roupas",
      facets: [{ kind: "price", currency: "BRL", boundaries: [5000] }],
    });
    assert.deepEqual(counts, {
      total: 2,
      facets: [[
        { value: { kind: "price", max: 4999 }, products: 0 },
        { value: { kind: "price", min: 5000 }, products: 2 },
      ]],
    });

    await assert.rejects(store.search({ sort: "categoryRank" }), (error: unknown) => {
      assert.ok(error instanceof CommerceDbError);
      assert.equal(error.code, Code.InvalidArgument);
      return true;
    });
  } finally {
    conn.close();
  }
});

it("imports against the server", { skip: !addr && "set COMMERCEDB_ADDR to a running commerce-db" }, async () => {
  const conn = connect(addr!, { token });
  try {
    const tenant = `sdk-ts-import-${Date.now()}-${process.pid}`;
    await conn.createTenant(tenant);
    const store = conn.store(tenant);
    const catalog = (products: number, price: number) => [
      op.putCategory({ id: "c", name: "C", slug: "c" }),
      ...Array.from({ length: products }, (_, i) => {
        const id = `p${String(i).padStart(3, "0")}`;
        return [
          op.upsertProduct({ id, status: "active", title: `Product ${id}`, variants: [{ sku: `${id}-M`, price: brl(price) }] }),
          op.linkCategory(id, "c", i),
        ];
      }).flat(),
    ];

    const monday = await store.import("monday", catalog(50, 1990), { chunkSize: 15 });
    assert.equal(monday.chunks, 7);
    assert.equal((await store.getProduct("p049"))?.priceFrom?.amountMinor, 1990);

    // Tuesday's dump: new prices, and p040 to p049 gone. A replace deletes them.
    const tuesday = await store.import("tuesday", catalog(40, 1790), { mode: "replace" });
    assert.deepEqual([tuesday.products, tuesday.deleted], [40, 10]);
    assert.equal(await store.getProduct("p045"), undefined);
    assert.equal((await store.getProduct("p001"))?.priceFrom?.amountMinor, 1790);

    // The same import again replays every chunk and deletes nothing more.
    const again = await store.import("tuesday", catalog(40, 1790), { mode: "replace" });
    assert.equal(again.deleted, 0);
  } finally {
    conn.close();
  }
});
