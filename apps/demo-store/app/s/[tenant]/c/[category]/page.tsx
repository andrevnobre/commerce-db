import { notFound } from "next/navigation";

import { Cards } from "@/components/Cards";
import { AnswerFooter } from "@/components/format";
import { readAsVisitor, store } from "@/lib/db";

export const dynamic = "force-dynamic";

const SIZE = 6;

export default async function CategoryPage({
  params,
  searchParams,
}: {
  params: Promise<{ tenant: string; category: string }>;
  searchParams: Promise<{ page?: string }>;
}) {
  const { tenant: t, category: c } = await params;
  const [tenant, category] = [decodeURIComponent(t), decodeURIComponent(c)];
  const page = Math.max(0, Number((await searchParams).page ?? 0) || 0);
  const s = store(tenant);
  const listing = await readAsVisitor(tenant, (options) =>
    s.listCategoryPage(category, { page, size: SIZE, ...options }),
  );
  if (!listing) notFound();
  const base = `/s/${encodeURIComponent(tenant)}`;
  const self = `${base}/c/${encodeURIComponent(category)}`;
  const name = listing.breadcrumb.at(-1)?.name ?? category;
  return (
    <main>
      <div className="crumbs">
        <a href={base}>Store</a>
        {listing.breadcrumb.map((crumb) => (
          <span key={crumb.id}>
            {" / "}
            <a href={`${base}/c/${encodeURIComponent(crumb.id)}`}>{crumb.name}</a>
          </span>
        ))}
      </div>
      <h1>{name}</h1>
      <p className="muted">Products directly in this category, by rank; hidden ones do not count.</p>
      {listing.products.length === 0 ? (
        <p className="muted">Nothing on this page.</p>
      ) : (
        <Cards cards={listing.products} href={(id) => `${base}/p/${encodeURIComponent(id)}`} />
      )}
      <p>
        {page > 0 && <a href={`${self}?page=${page - 1}`}>← previous</a>} <span className="muted">page {page + 1}</span>{" "}
        {listing.hasNext && <a href={`${self}?page=${page + 1}`}>next →</a>}
      </p>
      <AnswerFooter
        version={s.seen}
        explain={`${base}/inspect/explain?shape=listing&id=${encodeURIComponent(category)}&page=${page}&size=${SIZE}`}
      />
    </main>
  );
}
