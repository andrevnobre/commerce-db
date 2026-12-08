import type { Sort } from "@commerce-db/sdk";

import { Cards } from "@/components/Cards";
import { Facets } from "@/components/Facets";
import { AnswerFooter } from "@/components/format";
import { readAsVisitor, store } from "@/lib/db";
import { facetsOfStore } from "@/lib/catalog";
import { facetsOf, filtersOf, type Params } from "@/lib/filters";

export const dynamic = "force-dynamic";

const SIZE = 12;

const SORTS: Record<string, { label: string; sort: Sort }> = {
  relevance: { label: "Relevance", sort: "relevance" },
  "price-asc": { label: "Lowest price", sort: { lowestPrice: "BRL" } },
  "price-desc": { label: "Highest price", sort: { highestPrice: "BRL" } },
  newest: { label: "Newest", sort: "newest" },
};

export default async function SearchPage({
  params,
  searchParams,
}: {
  params: Promise<{ tenant: string }>;
  searchParams: Promise<Params>;
}) {
  const tenant = decodeURIComponent((await params).tenant);
  const query = await searchParams;
  const text = typeof query["q"] === "string" ? query["q"] : "";
  const sortKey = typeof query["sort"] === "string" && query["sort"] in SORTS ? query["sort"] : "relevance";
  const page = Math.max(0, Number(query["page"] ?? 0) || 0);
  const s = store(tenant);
  const values = await facetsOfStore(tenant);
  // A finished search: the trailing space tells search the last word is
  // whole, not a prefix still being typed.
  const results = await readAsVisitor(tenant, (options) =>
    s.search(
      { text: text.trim() ? `${text.trim()} ` : "", filters: filtersOf(query, values), facets: facetsOf(values), sort: SORTS[sortKey]!.sort, page, size: SIZE },
      options,
    ),
  );
  const base = `/s/${encodeURIComponent(tenant)}`;
  const link = (changes: Record<string, string>) => {
    const next = new URLSearchParams();
    for (const [key, values] of Object.entries(query)) for (const v of [values ?? []].flat()) next.append(key, v);
    for (const [key, value] of Object.entries(changes)) next.set(key, value);
    return `?${next}`;
  };
  const total = results?.total ?? 0;
  return (
    <main>
      <div className="crumbs">
        <a href={base}>Store</a> / Search
      </div>
      <h1>{text ? `“${text}”` : "Everything"}</h1>
      <p className="muted">
        {total} product{total === 1 ? "" : "s"} · every word must match, in any field ·{" "}
        {Object.entries(SORTS).map(([key, { label }]) => (
          <span key={key}>
            {key === sortKey ? <b>{label}</b> : <a href={link({ sort: key, page: "0" })}>{label}</a>}{" "}
          </span>
        ))}
      </p>
      <div className="with-facets">
        <Facets facets={results?.facets ?? []} params={query} values={values} />
        <div>
          {results && results.products.length > 0 ? (
            <Cards cards={results.products} href={(id) => `${base}/p/${encodeURIComponent(id)}`} />
          ) : (
            <p className="muted">Nothing matches.</p>
          )}
          <p>
            {page > 0 && <a href={link({ page: String(page - 1) })}>← previous</a>}{" "}
            <span className="muted">page {page + 1}</span>{" "}
            {(page + 1) * SIZE < total && <a href={link({ page: String(page + 1) })}>next →</a>}
          </p>
        </div>
      </div>
      <AnswerFooter version={s.seen} />
    </main>
  );
}
