import "server-only";

import type { RecordKind, RecordSummary } from "@commerce-db/sdk";

import { conn, seenByVisitor, store } from "./db";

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
  const options = await seenByVisitor(tenant);
  const nodes = new Map<string, CategoryNode & { parent?: string }>();
  await Promise.all(
    categories.map(async (c) => {
      const page = await s.listCategoryPage(c.id, { size: 1, ...options });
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
