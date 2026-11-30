import { notFound } from "next/navigation";

import { Cards } from "@/components/Cards";
import { AnswerFooter, Money, attributeText } from "@/components/format";
import { seenByVisitor, store } from "@/lib/db";

export const dynamic = "force-dynamic";

export default async function ProductPage({ params }: { params: Promise<{ tenant: string; product: string }> }) {
  const { tenant: t, product: p } = await params;
  const [tenant, id] = [decodeURIComponent(t), decodeURIComponent(p)];
  const s = store(tenant);
  const options = await seenByVisitor(tenant);
  const [view, related] = await Promise.all([s.getProduct(id, options), s.relatedBlock(id, { limit: 4, ...options })]);
  if (!view) notFound();
  const base = `/s/${encodeURIComponent(tenant)}`;
  return (
    <main>
      {view.breadcrumbs.map((crumbs, i) => (
        <div key={i} className="crumbs">
          <a href={base}>Store</a>
          {crumbs.map((crumb) => (
            <span key={crumb.id}>
              {" / "}
              <a href={`${base}/c/${encodeURIComponent(crumb.id)}`}>{crumb.name}</a>
            </span>
          ))}
        </div>
      ))}
      <h1>{view.title}</h1>
      <p>
        {view.priceFrom && <>from </>}
        <Money price={view.priceFrom} />{" "}
        {view.purchasable ? <span className="pill ok">in stock</span> : <span className="pill warn">sold out</span>}
      </p>
      <p>{view.description}</p>
      {Object.keys(view.attributes).length > 0 && (
        <p className="muted">
          {Object.entries(view.attributes)
            .map(([name, value]) => `${name}: ${attributeText(value)}`)
            .join(" · ")}
        </p>
      )}

      <h2>Variants</h2>
      <div className="scroll">
        <table>
          <thead>
            <tr>
              <th>SKU</th>
              <th>Attributes</th>
              <th>Price</th>
              <th className="num">Stock</th>
              <th>Can buy</th>
            </tr>
          </thead>
          <tbody>
            {view.variants.map((v) => (
              <tr key={v.sku}>
                <td className="mono">{v.sku}</td>
                <td>
                  {Object.entries(v.attributes)
                    .map(([name, value]) => `${name}: ${attributeText(value)}`)
                    .join(", ")}
                </td>
                <td>
                  <Money price={v.price} />
                </td>
                <td className="num">{v.stock}</td>
                <td>
                  {v.purchasable ? (
                    <span className="pill ok">yes</span>
                  ) : (
                    <span className="pill warn">{!v.available ? "withdrawn" : v.stock <= 0 ? "out of stock" : "no price"}</span>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      {related && related.length > 0 && (
        <>
          <h2>You may also like</h2>
          <Cards cards={related} href={(rid) => `${base}/p/${encodeURIComponent(rid)}`} />
        </>
      )}

      <p>
        <a href={`${base}/manage/p/${encodeURIComponent(id)}`}>Edit in Manage →</a>
      </p>
      <AnswerFooter version={s.seen} explain={`${base}/inspect/explain?shape=product&id=${encodeURIComponent(id)}`} />
    </main>
  );
}
