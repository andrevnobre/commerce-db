import type { FacetCount } from "@commerce-db/sdk";

import { describe, toggle, ticked, type Params, type ValueFacet } from "@/lib/filters";

/**
 * Facet filters: each value with how many products ticking it would leave.
 * A facet's counts ignore its own filter, so ticking one size still shows
 * the others' counts; a ticked value stays listed even at zero.
 */
export function Facets({ facets, params, values }: { facets: FacetCount[][]; params: Params; values: ValueFacet[] }) {
  const groups = [
    ...values.map(({ attribute, label }, i) => ({ name: attribute, label, counts: facets[i] ?? [], single: false })),
    { name: "preco", label: "Price", counts: facets[values.length] ?? [], single: true },
  ];
  return (
    <aside className="facets">
      {groups.map((group) => (
        <section key={group.name}>
          <h3>{group.label}</h3>
          {group.counts.length === 0 ? <p className="muted">—</p> : null}
          <ul>
            {group.counts.map((count) => {
              const { label, value } = describe(count);
              const on = ticked(params, group.name, value);
              return (
                <li key={value}>
                  <a href={toggle(params, group.name, value, group.single)} className={on ? "on" : ""}>
                    {on ? "☑" : "☐"} {label} <span className="muted">({count.products})</span>
                  </a>
                </li>
              );
            })}
          </ul>
        </section>
      ))}
    </aside>
  );
}
