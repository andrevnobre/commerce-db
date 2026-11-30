import { notFound } from "next/navigation";

import { Flash, Money, attributeText } from "@/components/format";
import { Hidden } from "@/components/Hidden";
import { allRecords } from "@/lib/catalog";
import { conn } from "@/lib/db";

import {
  addVariant,
  adjustStock,
  deleteProduct,
  linkCategory,
  linkRelated,
  setAvailability,
  setPrice,
  unlinkCategory,
  unlinkRelated,
  updateProduct,
} from "../../actions";

export const dynamic = "force-dynamic";

export default async function EditProduct({
  params,
  searchParams,
}: {
  params: Promise<{ tenant: string; product: string }>;
  searchParams: Promise<{ ok?: string; error?: string }>;
}) {
  const { tenant: t, product: p } = await params;
  const [tenant, id] = [decodeURIComponent(t), decodeURIComponent(p)];
  const { ok, error } = await searchParams;
  const record = await conn().inspector().getRecord(tenant, "product", id);
  const product = record?.product;
  if (!product) notFound();
  const [categories, products] = await Promise.all([allRecords(tenant, "category"), allRecords(tenant, "product")]);
  const base = `/s/${encodeURIComponent(tenant)}`;
  const back = `${base}/manage/p/${encodeURIComponent(id)}`;
  const hidden = { tenant, back, id };

  return (
    <main>
      <div className="crumbs">
        <a href={`${base}/manage`}>Manage</a> / {id}
      </div>
      <h1>{product.title}</h1>
      <p>
        <span className={`pill ${product.status === "active" ? "ok" : "warn"}`}>{product.status}</span>{" "}
        <a href={`${base}/p/${encodeURIComponent(id)}`}>view in Store</a> ·{" "}
        <a href={`${base}/inspect/product/${encodeURIComponent(id)}`}>stored keys</a>
      </p>
      <Flash ok={ok} error={error} />

      <h2>Variants</h2>
      <div className="scroll">
        <table>
          <thead>
            <tr>
              <th>SKU</th>
              <th>Attributes</th>
              <th>Price</th>
              <th className="num">Stock</th>
              <th>Offered</th>
            </tr>
          </thead>
          <tbody>
            {product.variants.map((v) => (
              <tr key={v.sku}>
                <td className="mono">{v.sku}</td>
                <td>
                  {Object.entries(v.attributes)
                    .map(([name, value]) => `${name}: ${attributeText(value)}`)
                    .join(", ")}
                </td>
                <td>
                  <Money price={v.price} />
                  <form className="inline" action={setPrice}>
                    <Hidden {...hidden} sku={v.sku} />
                    <input name="price" required size={7} placeholder="39,90" />
                    <button className="quiet">Set</button>
                  </form>
                </td>
                <td className="num">
                  {v.stock}
                  <form className="inline" action={adjustStock}>
                    <Hidden {...hidden} sku={v.sku} />
                    <input name="delta" type="number" required style={{ width: 70 }} placeholder="±1" />
                    <button className="quiet">Adjust</button>
                  </form>
                </td>
                <td>
                  {v.available ? <span className="pill ok">yes</span> : <span className="pill warn">no</span>}
                  <form className="inline" action={setAvailability}>
                    <Hidden {...hidden} sku={v.sku} available={String(!v.available)} />
                    <button className="quiet">{v.available ? "Withdraw" : "Offer"}</button>
                  </form>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <form className="inline" action={addVariant}>
        <Hidden {...hidden} />
        <label>
          New SKU <input name="sku" required />
        </label>
        <label>
          Price <input name="price" required size={7} placeholder="49,90" />
        </label>
        <label>
          Stock <input name="stock" type="number" defaultValue={0} style={{ width: 80 }} />
        </label>
        <button>Add variant</button>
      </form>

      <div className="split">
        <section>
          <h2>Details</h2>
          <form className="stack" action={updateProduct}>
            <Hidden {...hidden} />
            <label>
              Title <input name="title" required defaultValue={product.title} />
            </label>
            <label>
              Description <textarea name="description" defaultValue={product.description} />
            </label>
            <label>
              Status
              <select name="status" defaultValue={product.status}>
                <option value="active">active</option>
                <option value="draft">draft</option>
                <option value="archived">archived</option>
              </select>
            </label>
            <button>Save</button>
          </form>
          {Object.keys(product.attributes).length > 0 && (
            <p className="muted">
              Attributes:{" "}
              {Object.entries(product.attributes)
                .map(([name, value]) => `${name}: ${attributeText(value)}`)
                .join(" · ")}
            </p>
          )}
        </section>

        <section>
          <h2>Categories</h2>
          {product.categories.map((m) => (
            <form key={m.category} className="inline" action={unlinkCategory}>
              <Hidden {...hidden} category={m.category} />
              <span>
                {m.category} <span className="muted">rank {m.rank}</span>
              </span>
              <button className="quiet">Remove</button>
            </form>
          ))}
          <form className="inline" action={linkCategory}>
            <Hidden {...hidden} />
            <select name="category">
              {categories.map((c) => (
                <option key={c.id} value={c.id}>
                  {c.label}
                </option>
              ))}
            </select>
            <input name="rank" type="number" min={0} defaultValue={0} style={{ width: 70 }} />
            <button>Put in category</button>
          </form>

          <h2>Related block</h2>
          {product.related.map((shown) => (
            <form key={shown} className="inline" action={unlinkRelated}>
              <Hidden {...hidden} shown={shown} />
              <span className="mono">{shown}</span>
              <button className="quiet">Remove</button>
            </form>
          ))}
          <form className="inline" action={linkRelated}>
            <Hidden {...hidden} />
            <select name="shown">
              {products
                .filter((other) => other.id !== id)
                .map((other) => (
                  <option key={other.id} value={other.id}>
                    {other.label}
                  </option>
                ))}
            </select>
            <input name="position" type="number" min={0} defaultValue={product.related.length} style={{ width: 70 }} />
            <button>Show it</button>
          </form>
        </section>
      </div>

      <h2>Danger</h2>
      <form className="inline" action={deleteProduct}>
        <Hidden {...hidden} />
        <button className="danger">Delete this product</button>
      </form>
    </main>
  );
}
