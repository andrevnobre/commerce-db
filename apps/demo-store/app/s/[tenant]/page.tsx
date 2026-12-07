import type { Price } from "@commerce-db/sdk";

import { CategoryTree } from "@/components/CategoryTree";
import { Money } from "@/components/format";
import { categoryTree, offers } from "@/lib/catalog";

export const dynamic = "force-dynamic";

export default async function StoreHome({ params }: { params: Promise<{ tenant: string }> }) {
  const tenant = decodeURIComponent((await params).tenant);
  const [tree, deals] = await Promise.all([categoryTree(tenant), offers(tenant)]);
  const base = `/s/${encodeURIComponent(tenant)}`;
  return (
    <main>
      <h1>Store</h1>
      <p className="muted">What a shopper sees: every page here is a built-in shape, read from the engine.</p>
      <h2>Categories</h2>
      {tree.length === 0 ? (
        <p className="muted">
          No categories yet — add some in <a href={`${base}/manage`}>Manage</a>.
        </p>
      ) : (
        <CategoryTree nodes={tree} href={(id) => `${base}/c/${encodeURIComponent(id)}`} />
      )}
      {deals && deals.rows.length > 0 && (
        <>
          <h2>Offers</h2>
          <p className="muted">
            A shape this store registered — <span className="mono">ofertas</span>, in the shape language — called by
            name.
          </p>
          <div className="grid">
            {deals.rows.map(([id, title, price]) => (
              <a key={String(id)} className="card" href={`${base}/p/${encodeURIComponent(String(id))}`}>
                <span className="title">{String(title)}</span>
                <span>
                  <Money price={price as Price | undefined} />
                </span>
              </a>
            ))}
          </div>
        </>
      )}
    </main>
  );
}
