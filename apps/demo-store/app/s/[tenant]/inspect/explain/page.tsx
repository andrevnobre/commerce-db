import type { Shape } from "@commerce-db/sdk";

import { Tags } from "@/components/Tags";
import { conn } from "@/lib/db";

export const dynamic = "force-dynamic";

export default async function Explain({
  params,
  searchParams,
}: {
  params: Promise<{ tenant: string }>;
  searchParams: Promise<{ shape?: string; id?: string; page?: string; size?: string }>;
}) {
  const tenant = decodeURIComponent((await params).tenant);
  const q = await searchParams;
  const id = q.id ?? "";
  const shape: Shape =
    q.shape === "listing"
      ? { listCategoryPage: { category: id, page: Number(q.page ?? 0), size: Number(q.size ?? 24) } }
      : q.shape === "related"
        ? { relatedBlock: { product: id } }
        : { getProduct: id };
  const what =
    "listCategoryPage" in shape
      ? `list_category_page(${id}, page ${shape.listCategoryPage.page}, size ${shape.listCategoryPage.size})`
      : "relatedBlock" in shape
        ? `related_block(${id})`
        : `get_product(${id})`;
  const explanation = await conn().inspector().explain(tenant, shape);
  const base = `/s/${encodeURIComponent(tenant)}`;
  return (
    <main>
      <div className="crumbs">
        <a href={`${base}/inspect`}>Inspect</a> / explain
      </div>
      <h1 className="mono">{what}</h1>
      <p>
        {explanation.kept ? (
          <span className="pill ok">kept by the engine</span>
        ) : (
          <span className="pill warn">not kept — computed to explain it</span>
        )}{" "}
        correct at <span className="mono">{explanation.version.toString()}</span>
      </p>
      <h2>Depends on ({explanation.tags.length})</h2>
      <p className="muted">
        The shape declared these while computing the answer. A write that changes any of them drops the answer before
        it is acknowledged; any other write leaves it kept.
      </p>
      <Tags tags={explanation.tags} base={base} />
    </main>
  );
}
