import "server-only";

import { cache } from "react";

import { Code, CommerceDbError, type RecordKind, type RecordSummary, type Rows } from "@commerce-db/sdk";

import { conn, readAsVisitor, store } from "./db";
import { valueFacets, type ValueFacet } from "./filters";

/** The store's facets, from its attribute schema: read once per request. */
export const facetsOfStore = cache(async (tenant: string): Promise<ValueFacet[]> => {
  return valueFacets(await conn().getSchema(tenant));
});

/**
 * The store's offers: a shape the seed registered for it, in the shape
 * language, called by name like any read. Undefined for a store seeded
 * before shapes could be registered.
 */
export async function offers(tenant: string): Promise<Rows | undefined> {
  try {
    return await readAsVisitor(tenant, (options) => store(tenant).call("ofertas", { n: 4 }, options));
  } catch (error) {
    if (error instanceof CommerceDbError && error.code === Code.NotFound) return undefined;
    throw error;
  }
}

/** Every record of a kind, following pages. */
export async function allRecords(tenant: string, kind: RecordKind): Promise<RecordSummary[]> {
  const inspector = conn().inspector();
  const all: RecordSummary[] = [];
  let after: string | undefined;
  do {
    const page = await inspector.listRecords(tenant, kind, { after: after ?? "", limit: 100 });
    all.push(...page.records);
    after = page.next;
  } while (after);
  return all;
}

export interface CategoryNode {
  id: string;
  name: string;
  children: CategoryNode[];
}

/**
 * The category tree. A storefront would read it from a menu shape; there is
 * none yet, so the ids come from inspection and each category's parent from
 * its breadcrumb, read through the listing shape — which the engine keeps,
 * so the next visit costs nothing.
 */
export async function categoryTree(tenant: string): Promise<CategoryNode[]> {
  const categories = await allRecords(tenant, "category");
  const s = store(tenant);
  const nodes = new Map<string, CategoryNode & { parent?: string }>();
  await Promise.all(
    categories.map(async (c) => {
      const page = await readAsVisitor(tenant, (options) => s.listCategoryPage(c.id, { size: 1, ...options }));
      const parent = page?.breadcrumb.at(-2)?.id;
      nodes.set(c.id, { id: c.id, name: c.label, children: [], ...(parent && { parent }) });
    }),
  );
  const roots: CategoryNode[] = [];
  for (const node of [...nodes.values()].sort((a, b) => a.name.localeCompare(b.name))) {
    const parent = node.parent && nodes.get(node.parent);
    (parent ? parent.children : roots).push(node);
  }
  return roots;
}
