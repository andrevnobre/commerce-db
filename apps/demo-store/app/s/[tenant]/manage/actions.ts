"use server";

// Every form in Manage posts here. Each action makes one request of typed
// operations, remembers its version for the visitor (so the next page
// shows the write), and goes back with the Ack or the error in the URL.

import { brl, CommerceDbError, op, type Ack, type AttributeKind, type Op, type Status } from "@commerce-db/sdk";
import { redirect } from "next/navigation";

import { conn, rememberWrite, store } from "@/lib/db";

const text = (form: FormData, name: string) => String(form.get(name) ?? "").trim();
const int = (form: FormData, name: string) => Number.parseInt(text(form, name) || "0", 10);

/** "49,90" or "49.90" as centavos. */
function money(value: string): number {
  const amount = Number(value.replace(",", "."));
  if (!Number.isFinite(amount) || amount < 0) throw new Error(`not a price: ${value}`);
  return Math.round(amount * 100);
}

function summary(ack: Ack): string {
  const results = ack.results.map((r) =>
    r.kind === "stock" ? `stock ${r.stock}` : r.kind === "unlinked" ? (r.unlinked ? "unlinked" : "was not linked") : r.kind,
  );
  return `${results.join(", ")} at ${ack.version}${ack.replayed ? " (replayed)" : ""}`;
}

function back(form: FormData, key: "ok" | "error", message: string): string {
  const url = new URL(text(form, "back") || "/", "http://x");
  url.searchParams.delete("ok");
  url.searchParams.delete("error");
  url.searchParams.set(key, message);
  return url.pathname + url.search;
}

/** Applies `ops` for the form's tenant and goes back to the form's page. */
async function write(form: FormData, what: string, ops: () => Op[] | Promise<Op[]>, after?: string): Promise<never> {
  const tenant = text(form, "tenant");
  let target: string;
  try {
    const ack = await store(tenant).apply(undefined, ...(await ops()));
    await rememberWrite(tenant, ack.version);
    target = after ?? back(form, "ok", `${what}: ${summary(ack)}`);
  } catch (e) {
    target = back(form, "error", e instanceof CommerceDbError || e instanceof Error ? e.message : String(e));
  }
  redirect(target);
}

// ---- Products ---------------------------------------------------------------

/** One variant per line: `SKU price [stock]`. */
function variantLines(value: string) {
  return value
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean)
    .map((line) => {
      const [sku, price, stock] = line.split(/\s+/);
      if (!sku || !price) throw new Error(`a variant line needs a SKU and a price: "${line}"`);
      return { sku, price: brl(money(price)), stock: Number.parseInt(stock ?? "0", 10) || 0 };
    });
}

export async function createProduct(form: FormData) {
  const id = text(form, "id");
  const category = text(form, "category");
  const tenant = text(form, "tenant");
  await write(
    form,
    `created ${id}`,
    () => {
      const variants = variantLines(text(form, "variants"));
      return [
        op.upsertProduct({
          id,
          status: text(form, "status") as Status,
          title: text(form, "title"),
          description: text(form, "description"),
          variants: variants.map(({ sku, price }) => ({ sku, price })),
        }),
        ...variants.filter((v) => v.stock !== 0).map((v) => op.adjustStock(v.sku, v.stock)),
        ...(category ? [op.linkCategory(id, category, int(form, "rank"))] : []),
      ];
    },
    `/s/${encodeURIComponent(tenant)}/manage/p/${encodeURIComponent(id)}?ok=${encodeURIComponent(`created ${id}`)}`,
  );
}

/** The product's variants as they are, to send back unchanged with an upsert. */
async function currentVariants(tenant: string, id: string) {
  const record = await conn().inspector().getRecord(tenant, "product", id);
  if (!record?.product) throw new Error(`product ${id} not found`);
  return record.product;
}

export async function updateProduct(form: FormData) {
  const tenant = text(form, "tenant");
  const id = text(form, "id");
  await write(form, `updated ${id}`, async () => {
    const product = await currentVariants(tenant, id);
    return [
      op.upsertProduct({
        id,
        status: text(form, "status") as Status,
        title: text(form, "title"),
        description: text(form, "description"),
        attributes: product.attributes,
        // Without a price, an upsert keeps the current one.
        variants: product.variants.map((v) => ({ sku: v.sku, attributes: v.attributes })),
      }),
    ];
  });
}

export async function addVariant(form: FormData) {
  const tenant = text(form, "tenant");
  const id = text(form, "id");
  const sku = text(form, "sku");
  await write(form, `added ${sku}`, async () => {
    const product = await currentVariants(tenant, id);
    const stock = int(form, "stock");
    return [
      op.upsertProduct({
        id,
        status: product.status,
        title: product.title,
        description: product.description,
        attributes: product.attributes,
        variants: [
          ...product.variants.map((v) => ({ sku: v.sku, attributes: v.attributes })),
          { sku, price: brl(money(text(form, "price"))) },
        ],
      }),
      ...(stock ? [op.adjustStock(sku, stock)] : []),
    ];
  });
}

export async function setPrice(form: FormData) {
  const sku = text(form, "sku");
  await write(form, `price of ${sku}`, () => [op.setPrice(sku, brl(money(text(form, "price"))))]);
}

export async function adjustStock(form: FormData) {
  const sku = text(form, "sku");
  await write(form, `stock of ${sku}`, () => [op.adjustStock(sku, int(form, "delta"))]);
}

export async function setAvailability(form: FormData) {
  const sku = text(form, "sku");
  const available = text(form, "available") === "true";
  await write(form, `${sku} ${available ? "offered" : "withdrawn"}`, () => [op.setAvailability(sku, available)]);
}

export async function deleteProduct(form: FormData) {
  const tenant = text(form, "tenant");
  const id = text(form, "id");
  await write(
    form,
    `deleted ${id}`,
    () => [op.deleteProduct(id)],
    `/s/${encodeURIComponent(tenant)}/manage?ok=${encodeURIComponent(`deleted ${id}`)}`,
  );
}

export async function linkCategory(form: FormData) {
  const id = text(form, "id");
  const category = text(form, "category");
  await write(form, `${id} in ${category}`, () => [op.linkCategory(id, category, int(form, "rank"))]);
}

export async function unlinkCategory(form: FormData) {
  const id = text(form, "id");
  const category = text(form, "category");
  await write(form, `${id} out of ${category}`, () => [op.unlinkCategory(id, category)]);
}

export async function linkRelated(form: FormData) {
  const id = text(form, "id");
  const shown = text(form, "shown");
  await write(form, `${id} shows ${shown}`, () => [op.linkRelated(id, shown, int(form, "position"))]);
}

export async function unlinkRelated(form: FormData) {
  const id = text(form, "id");
  const shown = text(form, "shown");
  await write(form, `${id} no longer shows ${shown}`, () => [op.unlinkRelated(id, shown)]);
}

// ---- Categories -------------------------------------------------------------

export async function putCategory(form: FormData) {
  const id = text(form, "id");
  const parent = text(form, "parent");
  await write(form, `category ${id}`, () => [
    op.putCategory({
      id,
      name: text(form, "name"),
      slug: text(form, "slug") || id,
      ...(parent && { parent }),
      rank: int(form, "rank"),
    }),
  ]);
}

export async function moveCategory(form: FormData) {
  const id = text(form, "id");
  const parent = text(form, "parent");
  await write(form, `moved ${id}`, () => [op.moveCategory(id, parent || undefined)]);
}

export async function deleteCategory(form: FormData) {
  const tenant = text(form, "tenant");
  const id = text(form, "id");
  await write(
    form,
    `deleted ${id}`,
    () => [op.deleteCategory(id)],
    `/s/${encodeURIComponent(tenant)}/manage?ok=${encodeURIComponent(`deleted category ${id}`)}`,
  );
}

// ---- Attributes -------------------------------------------------------------

export async function defineAttribute(form: FormData) {
  const name = text(form, "name");
  const kind = text(form, "kind");
  const attributeKind: AttributeKind =
    kind === "integer" ? { integer: { scale: int(form, "scale") } } : (kind as AttributeKind);
  await write(form, `attribute ${name}`, () => [op.defineAttribute(name, attributeKind)]);
}

export async function addEnumValue(form: FormData) {
  const attribute = text(form, "attribute");
  const value = text(form, "value");
  await write(form, `${attribute} gets ${value}`, () => [op.addEnumValue(attribute, value)]);
}

export async function renameEnumValue(form: FormData) {
  const attribute = text(form, "attribute");
  await write(form, `renamed in ${attribute}`, () => [
    op.renameEnumValue(attribute, text(form, "from"), text(form, "to")),
  ]);
}
