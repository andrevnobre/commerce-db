import { Flash } from "@/components/format";
import { Hidden } from "@/components/Hidden";
import { allRecords } from "@/lib/catalog";
import { conn } from "@/lib/db";

import { addEnumValue, createProduct, defineAttribute, putCategory, renameEnumValue } from "./actions";

export const dynamic = "force-dynamic";

export default async function Manage({
  params,
  searchParams,
}: {
  params: Promise<{ tenant: string }>;
  searchParams: Promise<{ ok?: string; error?: string }>;
}) {
  const tenant = decodeURIComponent((await params).tenant);
  const { ok, error } = await searchParams;
  const base = `/s/${encodeURIComponent(tenant)}`;
  const back = `${base}/manage`;
  const [products, categories, schema] = await Promise.all([
    allRecords(tenant, "product"),
    allRecords(tenant, "category"),
    conn().getSchema(tenant),
  ]);
  const enums = schema.filter((a) => a.kind === "enum" || a.kind === "enumSet");

  return (
    <main>
      <h1>Manage</h1>
      <p className="muted">
        Every form is one request of typed operations: atomic, idempotent, and acknowledged only once every page
        that showed the old value has dropped it.
      </p>
      <Flash ok={ok} error={error} />

      <h2>Products ({products.length})</h2>
      <div className="scroll">
        <table>
          <thead>
            <tr>
              <th>Id</th>
              <th>Title</th>
              <th>Status</th>
            </tr>
          </thead>
          <tbody>
            {products.map((p) => (
              <tr key={p.id}>
                <td className="mono">
                  <a href={`${base}/manage/p/${encodeURIComponent(p.id)}`}>{p.id}</a>
                </td>
                <td>{p.label}</td>
                <td className="muted">{p.detail}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <h3>New product</h3>
      <form className="stack" action={createProduct}>
        <Hidden tenant={tenant} back={back} />
        <label>
          Id <input name="id" required placeholder="camiseta-nova" />
        </label>
        <label>
          Title <input name="title" required />
        </label>
        <label>
          Description <textarea name="description" />
        </label>
        <label>
          Status
          <select name="status" defaultValue="active">
            <option value="active">active</option>
            <option value="draft">draft</option>
            <option value="archived">archived</option>
          </select>
        </label>
        <label>
          Variants — one per line: SKU, price, stock
          <textarea name="variants" required placeholder={"CN-P 49,90 10\nCN-M 49,90 5"} />
        </label>
        <label>
          In category
          <select name="category" defaultValue="">
            <option value="">none</option>
            {categories.map((c) => (
              <option key={c.id} value={c.id}>
                {c.label}
              </option>
            ))}
          </select>
        </label>
        <button>Create product</button>
      </form>

      <div className="split">
        <section>
          <h2>Categories ({categories.length})</h2>
          <div className="scroll">
            <table>
              <tbody>
                {categories.map((c) => (
                  <tr key={c.id}>
                    <td>
                      <a href={`${base}/manage/c/${encodeURIComponent(c.id)}`}>{c.label}</a>
                    </td>
                    <td className="muted">{c.detail}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          <h3>New category</h3>
          <form className="stack" action={putCategory}>
            <Hidden tenant={tenant} back={back} />
            <label>
              Id <input name="id" required />
            </label>
            <label>
              Name <input name="name" required />
            </label>
            <label>
              Parent
              <select name="parent" defaultValue="">
                <option value="">none (a root)</option>
                {categories.map((c) => (
                  <option key={c.id} value={c.id}>
                    {c.label}
                  </option>
                ))}
              </select>
            </label>
            <label>
              Rank <input name="rank" type="number" min={0} defaultValue={0} />
            </label>
            <button>Create category</button>
          </form>
        </section>

        <section>
          <h2>Attributes ({schema.length})</h2>
          <div className="scroll">
            <table>
              <tbody>
                {schema.map((a) => (
                  <tr key={a.name}>
                    <td className="mono">
                      <a href={`${base}/inspect/attribute/${encodeURIComponent(a.name)}`}>{a.name}</a>
                    </td>
                    <td className="muted">
                      {typeof a.kind === "string" ? a.kind : `integer, ${a.kind.integer.scale} decimals`}
                      {a.values.length > 0 ? `: ${a.values.join(", ")}` : ""}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          <h3>New attribute</h3>
          <form className="inline" action={defineAttribute}>
            <Hidden tenant={tenant} back={back} />
            <label>
              Name <input name="name" required />
            </label>
            <label>
              Kind
              <select name="kind">
                <option value="enum">enum</option>
                <option value="enumSet">enum set</option>
                <option value="integer">integer</option>
                <option value="bool">bool</option>
                <option value="text">text</option>
              </select>
            </label>
            <label>
              Scale <input name="scale" type="number" min={0} max={18} defaultValue={0} style={{ width: 70 }} />
            </label>
            <button>Define</button>
          </form>
          {enums.length > 0 && (
            <>
              <h3>Enum values</h3>
              <form className="inline" action={addEnumValue}>
                <Hidden tenant={tenant} back={back} />
                <select name="attribute">
                  {enums.map((a) => (
                    <option key={a.name}>{a.name}</option>
                  ))}
                </select>
                <input name="value" required placeholder="new value" />
                <button>Add</button>
              </form>
              <form className="inline" action={renameEnumValue}>
                <Hidden tenant={tenant} back={back} />
                <select name="attribute">
                  {enums.map((a) => (
                    <option key={a.name}>{a.name}</option>
                  ))}
                </select>
                <input name="from" required placeholder="from" />
                <input name="to" required placeholder="to" />
                <button className="quiet">Rename</button>
              </form>
            </>
          )}
        </section>
      </div>
    </main>
  );
}
