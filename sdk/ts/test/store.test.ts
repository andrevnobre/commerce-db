import assert from "node:assert/strict";
import { after, before, beforeEach, describe, it } from "node:test";

import { Code, ConnectError } from "@connectrpc/connect";
import { create } from "@bufbuild/protobuf";

import { brl, CommerceDbError, connect, op, Version, type Conn } from "../src/index.ts";
import { ErrorDetailSchema } from "../src/gen/commerce/v1/commerce_pb.js";
import { Fake, token } from "./fake.ts";

describe("Store against a fake server", () => {
  const fake = new Fake();
  let conn: Conn;

  before(async () => {
    conn = connect(await fake.start(), { backoffMs: 1 });
  });
  after(async () => {
    conn.close();
    await fake.stop();
  });
  beforeEach(() => {
    Object.assign(fake, {
      applies: [],
      reads: [],
      searches: [],
      counts: [],
      unavailable: 0,
      ackSeqs: [],
      readSeq: 0,
      fail: undefined,
    });
  });

  it("sends searches and facet counts as built, decodes them, and reads its writes", async () => {
    fake.ackSeqs = [9];
    const store = conn.store("loja");
    await store.setPrice("CB-M", brl(4990));
    const page = await store.search({
      text: "camiseta azu",
      filters: [
        { kind: "values", attribute: "size", values: ["M", "G"] },
        { kind: "price", currency: "BRL", max: 5000 },
      ],
      facets: [{ kind: "price", currency: "BRL", boundaries: [5000] }],
      sort: { lowestPrice: "BRL" },
    });
    assert.deepEqual(page, {
      total: 1,
      products: [{ id: "p1", title: "Camiseta", purchasable: false }],
      facets: [[{ value: { kind: "price", max: 4999 }, products: 1 }]],
      truncated: false,
    });
    const counts = await store.facetCounts({
      category: "roupas",
      filters: [{ kind: "integer", attribute: "weight", min: -5 }],
      facets: [{ kind: "values", attribute: "size" }],
    });
    assert.deepEqual(counts, { total: 2, facets: [[{ value: { kind: "value", name: "M" }, products: 2 }]] });

    const search = fake.searches[0]!;
    assert.equal(search.category, undefined, "no category is absent, not empty");
    assert.equal(search.size, 24, "the default page size");
    const price = search.filters[1]!.filter;
    assert.equal(price.case, "price");
    assert.equal(price.case === "price" && price.value.min, undefined, "an open minimum is absent, not 0");
    assert.equal(price.case === "price" && price.value.max, 5000n);
    assert.equal(search.sort?.sort.case, "priceLowest");
    const weight = fake.counts[0]!.filters[0]!.filter;
    assert.equal(weight.case === "integer" && weight.value.min, -5n);
    // Both reads ask to see the write before them.
    assert.deepEqual(search.atLeast, token(9));
    assert.deepEqual(fake.counts[0]!.atLeast, token(9));
  });

  it("keeps a write's key when it retries after UNAVAILABLE", async () => {
    fake.unavailable = 2;
    await conn.store("loja").setPrice("CB-M", brl(4990));
    assert.equal(fake.applies.length, 3);
    const key = fake.applies[0]!.idempotencyKey;
    assert.ok(key.length > 0);
    assert.ok(fake.applies.every((r) => r.idempotencyKey === key));
    const sent = fake.applies[0]!.ops[0]!.op;
    assert.equal(sent.case, "setPrice");
    assert.equal(sent.case === "setPrice" && sent.value.price?.amountMinor, 4990n);
  });

  it("gives each write its own key, and keeps an explicit one", async () => {
    const store = conn.store("loja");
    await store.setPrice("A", brl(1));
    await store.setPrice("A", brl(1));
    await store.apply("pedido-1001", op.adjustStock("A", -1));
    assert.notEqual(fake.applies[0]!.idempotencyKey, fake.applies[1]!.idempotencyKey);
    assert.equal(fake.applies[2]!.idempotencyKey, "pedido-1001");
  });

  it("gives up with a retryable error", async () => {
    fake.unavailable = 10;
    await assert.rejects(conn.store("loja").setPrice("A", brl(1)), (error) => {
      assert.ok(error instanceof CommerceDbError);
      assert.equal(error.code, Code.Unavailable);
      assert.ok(error.retryable);
      return true;
    });
    assert.equal(fake.applies.length, 3);
  });

  it("asks reads for the newest version seen, even with acks out of order", async () => {
    fake.ackSeqs = [7, 5];
    fake.readSeq = 3;
    const store = conn.store("loja");
    await store.setPrice("A", brl(1));
    await store.setPrice("B", brl(1));
    const view = await store.getProduct("p1");
    assert.deepEqual(fake.reads[0]!.atLeast, token(7));
    assert.deepEqual(store.seen.bytes, token(7));
    assert.equal(view?.variants[0]?.stock, 3);
    assert.deepEqual(view?.variants[0]?.price, { amountMinor: 990, currency: "BRL" });
  });

  it("can stop asking for its own writes, and atLeast still works", async () => {
    fake.ackSeqs = [7];
    const store = conn.store("loja", { readYourWrites: false });
    await store.setPrice("A", brl(1));
    await store.getProduct("p1");
    await store.getProduct("p1", { atLeast: new Version(token(9)) });
    assert.equal(fake.reads[0]!.atLeast.length, 0);
    assert.deepEqual(fake.reads[1]!.atLeast, token(9));
  });

  it("returns an oversell typed, without retrying it", async () => {
    fake.fail = new ConnectError('operation 1: insufficient stock for "CB-M": 2 in stock', Code.FailedPrecondition, undefined, [
      {
        desc: ErrorDetailSchema,
        value: create(ErrorDetailSchema, {
          opIndex: 1,
          reason: { case: "insufficientStock", value: { sku: "CB-M", stock: 2n } },
        }),
      },
    ]);
    await assert.rejects(
      conn.store("loja").apply("pedido-1", op.adjustStock("CB-P", -1), op.adjustStock("CB-M", -5)),
      (error) => {
        assert.ok(error instanceof CommerceDbError);
        assert.equal(error.code, Code.FailedPrecondition);
        assert.equal(error.retryable, false);
        assert.equal(error.opIndex, 1);
        assert.deepEqual(error.insufficientStock, { sku: "CB-M", stock: 2 });
        return true;
      },
    );
    assert.equal(fake.applies.length, 1);
  });

  it("names each Store's tenant", async () => {
    await conn.store("loja-a").setPrice("A", brl(1));
    await conn.store("loja-b").getProduct("p1");
    assert.equal(fake.applies[0]!.tenant, "loja-a");
    assert.equal(fake.reads[0]!.tenant, "loja-b");
  });

  it("sends operations as written", async () => {
    await conn.store("loja").apply(
      "setup",
      op.putCategory({ id: "camisetas", name: "Camisetas", slug: "camisetas", parent: "roupas" }),
      op.upsertProduct({
        id: "p1",
        status: "active",
        title: "Camiseta",
        attributes: { material: { kind: "enumSet", values: ["algodão"] } },
        variants: [{ sku: "p1-M", attributes: { size: { kind: "enum", value: "M" } }, price: brl(4990) }],
      }),
      op.linkCategory("p1", "camisetas", 3),
      op.unlinkRelated("p1", "p2"),
      op.defineAttribute("weight", { integer: { scale: 2 } }),
      op.moveCategory("camisetas"),
    );
    const ops = fake.applies[0]!.ops.map((o) => o.op);
    assert.equal(ops[0]?.case === "putCategory" && ops[0].value.parent, "roupas");
    const product = ops[1]?.case === "upsertProduct" ? ops[1].value : undefined;
    assert.equal(product?.variants[0]?.price?.amountMinor, 4990n);
    assert.equal(product?.variants[0]?.attributes["size"]?.value.value, "M");
    assert.equal(ops[2]?.case === "linkCategory" && ops[2].value.rank, 3n);
    assert.equal(ops[3]?.case === "unlinkRelated" && ops[3].value.shown, "p2");
    assert.equal(ops[4]?.case === "defineAttribute" && ops[4].value.scale, 2);
    assert.equal(ops[5]?.case === "moveCategory" && ops[5].value.parent, undefined);
  });

  it("refuses numbers that are not exact integers", () => {
    assert.throws(() => op.adjustStock("A", 1.5), RangeError);
    assert.throws(() => op.setPrice("A", brl(2 ** 60)), RangeError);
  });
});
