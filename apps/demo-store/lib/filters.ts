// Filters as query-string parameters, so a filtered page is a link: one
// parameter per enum attribute (repeated for each ticked value) and
// "preco" for a price band, "min-max" in centavos with either end open.

import type { AttributeRecord, Facet, FacetCount, Filter } from "@commerce-db/sdk";

/** An attribute the store shows as a facet, with its label. */
export interface ValueFacet {
  attribute: string;
  label: string;
}

/**
 * The attributes a store shows as facets: every enum, enum set and bool
 * attribute of its schema, read from the engine — each store its own.
 */
export function valueFacets(schema: AttributeRecord[]): ValueFacet[] {
  return schema
    .filter((a) => a.kind === "enum" || a.kind === "enumSet" || a.kind === "bool")
    .map((a) => ({ attribute: a.name, label: a.name.charAt(0).toUpperCase() + a.name.slice(1) }));
}

/** Where the price bands are cut, in centavos: numbers of two significant digits are edges of the index's bands, so they cost no scan. */
export const PRICE_BOUNDARIES = [5000, 10000, 20000];

/** What to count: each facet's values, then the price bands. */
export function facetsOf(values: ValueFacet[]): Facet[] {
  return [
    ...values.map(({ attribute }): Facet => ({ kind: "values", attribute })),
    { kind: "price", currency: "BRL", boundaries: PRICE_BOUNDARIES },
  ];
}

export type Params = Record<string, string | string[] | undefined>;

const all = (value: string | string[] | undefined) => (value === undefined ? [] : [value].flat());

/** A price band as a parameter value, and back. */
export const band = (min?: number, max?: number) => `${min ?? ""}-${max ?? ""}`;
function parseBand(value: string): { min?: number; max?: number } | undefined {
  const match = /^(\d*)-(\d*)$/.exec(value);
  if (!match) return undefined;
  const [, min, max] = match;
  return { ...(min ? { min: Number(min) } : {}), ...(max ? { max: Number(max) } : {}) };
}

/** The filters the parameters tick. */
export function filtersOf(params: Params, values: ValueFacet[]): Filter[] {
  const filters: Filter[] = [];
  for (const { attribute } of values) {
    const values = all(params[attribute]);
    if (values.length > 0) filters.push({ kind: "values", attribute, values });
  }
  const price = all(params["preco"])[0];
  const range = price && parseBand(price);
  if (range) filters.push({ kind: "price", currency: "BRL", ...range });
  return filters;
}

/** The same parameters with one value of `name` ticked or unticked, back to page 1. */
export function toggle(params: Params, name: string, value: string, single = false): string {
  const next = new URLSearchParams();
  for (const [key, values] of Object.entries(params)) {
    if (key === "page") continue;
    for (const v of all(values)) next.append(key, v);
  }
  const ticked = next.getAll(name).includes(value);
  const kept = ticked ? next.getAll(name).filter((v) => v !== value) : single ? [value] : [...next.getAll(name), value];
  next.delete(name);
  for (const v of kept) next.append(name, v);
  const query = next.toString();
  return query ? `?${query}` : "?";
}

/** Whether `name` has `value` ticked. */
export const ticked = (params: Params, name: string, value: string) => all(params[name]).includes(value);

/** A count's label and its parameter value. */
export function describe(count: FacetCount): { label: string; value: string } {
  const reais = (centavos: number) => `R$ ${(centavos / 100).toFixed(0)}`;
  const v = count.value;
  switch (v.kind) {
    case "value":
      return { label: v.name, value: v.name };
    case "price":
      return {
        label:
          v.min === undefined ? `up to ${reais(v.max! + 1)}` : v.max === undefined ? `${reais(v.min)} and up` : `${reais(v.min)}–${reais(v.max + 1)}`,
        value: band(v.min, v.max),
      };
    case "integer":
      return { label: `${v.min ?? ""}–${v.max ?? ""}`, value: band(v.min, v.max) };
  }
}
