import { notFound } from "next/navigation";

import { Cards } from "@/components/Cards";
import { Facets } from "@/components/Facets";
import { AnswerFooter } from "@/components/format";
import { readAsVisitor, store } from "@/lib/db";
import { facetsOfStore } from "@/lib/catalog";
import { facetsOf, filtersOf, type Params } from "@/lib/filters";

export const dynamic = "force-dynamic";

const SIZE = 6;

export default async function CategoryPage({
  params,
  searchParams,
}: {
  params: Promise<{ tenant: string; category: string }>;
  searchParams: Promise<Params>;
}) {
  const { tenant: t, category: c } = await params;
  const [tenant, category] = [decodeURIComponent(t), decodeURIComponent(c)];
  const query = await searchParams;
  const page = Math.max(0, Number(query["page"] ?? 0) || 0);
  const values = await facetsOfStore(tenant);
  const filters = filtersOf(query, values);
  const FACETS = facetsOf(values);
  const s = store(tenant);
  const listing = await readAsVisitor(tenant, (options) =>
    s.listCategoryPage(category, { page, size: SIZE, ...options }),
  );
  if (!listing) notFound();
  // With filters ticked — or nothing directly in the category, as for a
  // parent of subcategories — the products are a search of the category and
  // its subcategories in the merchant's order, with the facet counts.
  // Otherwise, the listing above, and the counts alone.
  const filtered =
    filters.length > 0 || (page === 0 && listing.products.length === 0)
      ? await readAsVisitor(tenant, (options) =>
          s.search({ category, filters, facets: FACETS, sort: "categoryRank", page, size: SIZE }, options),
        )
      : undefined;
  const counts = filtered
    ? undefined
    : await readAsVisitor(tenant, (options) => s.facetCounts({ category, facets: FACETS }, options));
  const facets = filtered?.facets ?? counts?.facets ?? [];
  const base = `/s/${encodeURIComponent(tenant)}`;
  const self = `${base}/c/${encodeURIComponent(category)}`;
  const name = listing.breadcrumb.at(-1)?.name ?? category;
  const pageLink = (to: number) => {
    const next = new URLSearchParams();
    for (const [key, values] of Object.entries(query)) {
      if (key !== "page") for (const v of [values ?? []].flat()) next.append(key, v);
    }
    next.set("page", String(to));
    return `${self}?${next}`;
  };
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
      <p className="muted">
        {filtered
          ? `${filtered.total} product${filtered.total === 1 ? "" : "s"} here and in subcategories, by rank. `
          : "Products directly in this category, by rank; hidden ones do not count. "}
        The counts include subcategories.
      </p>
      <div className="with-facets">
        <Facets facets={facets} params={query} values={values} />
        <div>
          {(filtered?.products ?? listing.products).length === 0 ? (
            <p className="muted">Nothing on this page.</p>
          ) : (
            <Cards
              cards={filtered?.products ?? listing.products}
              href={(id) => `${base}/p/${encodeURIComponent(id)}`}
            />
          )}
          <p>
            {page > 0 && <a href={pageLink(page - 1)}>← previous</a>} <span className="muted">page {page + 1}</span>{" "}
            {(filtered ? (page + 1) * SIZE < filtered.total : listing.hasNext) && (
              <a href={pageLink(page + 1)}>next →</a>
            )}
          </p>
        </div>
      </div>
      {filtered ? (
        <AnswerFooter version={s.seen} />
      ) : (
        <AnswerFooter
          version={s.seen}
          explain={`${base}/inspect/explain?shape=listing&id=${encodeURIComponent(category)}&page=${page}&size=${SIZE}`}
        />
      )}
    </main>
  );
}
