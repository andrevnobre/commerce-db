import { notFound } from "next/navigation";

import { Flash } from "@/components/format";
import { Hidden } from "@/components/Hidden";
import { allRecords } from "@/lib/catalog";
import { conn } from "@/lib/db";

import { deleteCategory, moveCategory, putCategory } from "../../actions";

export const dynamic = "force-dynamic";

export default async function EditCategory({
  params,
  searchParams,
}: {
  params: Promise<{ tenant: string; category: string }>;
  searchParams: Promise<{ ok?: string; error?: string }>;
}) {
  const { tenant: t, category: c } = await params;
  const [tenant, id] = [decodeURIComponent(t), decodeURIComponent(c)];
  const { ok, error } = await searchParams;
  const category = (await conn().inspector().getRecord(tenant, "category", id))?.category;
  if (!category) notFound();
  const others = (await allRecords(tenant, "category")).filter((o) => o.id !== id);
  const base = `/s/${encodeURIComponent(tenant)}`;
  const back = `${base}/manage/c/${encodeURIComponent(id)}`;
  const hidden = { tenant, back, id };
  return (
    <main>
      <div className="crumbs">
        <a href={`${base}/manage`}>Manage</a> / {id}
      </div>
      <h1>{category.name}</h1>
      <p>
        <a href={`${base}/c/${encodeURIComponent(id)}`}>view in Store</a> ·{" "}
        <a href={`${base}/inspect/category/${encodeURIComponent(id)}`}>stored keys</a>
      </p>
      <Flash ok={ok} error={error} />
      <div className="split">
        <section>
          <h2>Details</h2>
          <form className="stack" action={putCategory}>
            <Hidden {...hidden} parent={category.parent ?? ""} />
            <label>
              Name <input name="name" required defaultValue={category.name} />
            </label>
            <label>
              Slug <input name="slug" required defaultValue={category.slug} />
            </label>
            <label>
              Rank among siblings <input name="rank" type="number" min={0} defaultValue={category.rank} />
            </label>
            <button>Save</button>
          </form>
        </section>
        <section>
          <h2>Move</h2>
          <p className="muted">Its subtree moves with it.</p>
          <form className="inline" action={moveCategory}>
            <Hidden {...hidden} />
            <select name="parent" defaultValue={category.parent ?? ""}>
              <option value="">none (a root)</option>
              {others.map((o) => (
                <option key={o.id} value={o.id}>
                  {o.label}
                </option>
              ))}
            </select>
            <button>Move</button>
          </form>
          <h2>Danger</h2>
          <form className="inline" action={deleteCategory}>
            <Hidden {...hidden} />
            <button className="danger">Delete this category</button>
          </form>
          <p className="muted">Only a category without children can be deleted.</p>
        </section>
      </div>
    </main>
  );
}
