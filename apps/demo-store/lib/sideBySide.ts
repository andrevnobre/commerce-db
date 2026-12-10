// The side-by-side demo (#127): one clothes catalog loaded into both this
// engine and the typical stack, one price change sent to both, and every
// surface that shows the price read again on each side until it shows the
// new one.
//
// Reads go without the visitor's version (no atLeast), as another shopper's
// would: the question is when *everyone* sees the change, not the writer.

import "server-only";

import { brl, type ProductCard } from "@commerce-db/sdk";

import { conn } from "./db";
import { plan, type Planned } from "./seed";
import { stack, type StackCard } from "./stack";

/** The engine's tenant the demo's catalog was loaded into: $SIDE_BY_SIDE_TENANT, lado-a-lado by default. */
export const tenant = () => process.env.SIDE_BY_SIDE_TENANT ?? "lado-a-lado";

export const SURFACES = ["page", "listing", "related", "search", "facets"] as const;
export type Surface = (typeof SURFACES)[number];
export type Side = "engine" | "stack";

/** What one read of one surface found. */
export interface Cell {
  /** For page, listing, related and search: the product's price there; null when it isn't shown. */
  price?: number | null;
  /** For facets: products in the category with a variant at the asked price. */
  count?: number;
  error?: string;
  /** When the read started and ended, by this server's clock (ms). */
  started: number;
  ended: number;
}

/** Both sides' surfaces, and the price facets were asked about. */
export type Reading = Record<Side, Record<Surface, Cell>> & { price: number };

/** A product the demo can change, and where the probe looks for it. */
export interface Subject extends Planned {
  /** A product whose related block shows it. */
  shownBy: string;
}

/** The catalog's products a shopper can see, each with a related block that shows it. */
export function subjects(): Subject[] {
  const all = plan();
  const active = new Set(all.filter((p) => p.status === "active").map((p) => p.id));
  return all.flatMap((p) => {
    if (!active.has(p.id)) return [];
    const shownBy = all.find((q) => active.has(q.id) && q.related.some((r) => r.product === p.id));
    return shownBy ? [{ ...p, shownBy: shownBy.id }] : [];
  });
}

export function subject(id: string | undefined): Subject {
  const all = subjects();
  return all.find((s) => s.id === id) ?? all.find((s) => s.id === "camiseta-listrada") ?? all[0]!;
}

async function timed(read: () => Promise<Omit<Cell, "started" | "ended">>): Promise<Cell> {
  const started = Date.now();
  try {
    const cell = await read();
    return { ...cell, started, ended: Date.now() };
  } catch (e) {
    return { error: e instanceof Error ? e.message : String(e), started, ended: Date.now() };
  }
}

const enginePrice = (cards: ProductCard[] | undefined, id: string) =>
  cards?.find((c) => c.id === id)?.priceFrom?.amountMinor ?? null;
const stackPrice = (cards: StackCard[] | undefined, id: string) => cards?.find((c) => c.id === id)?.price_from ?? null;

/**
 * Every surface on both sides, at once. `price` is what facets are asked
 * about: how many products of the category have a variant at that price.
 */
export async function read(s: Subject, price: number): Promise<Reading> {
  const store = conn().store(tenant());
  const engine = {
    page: timed(async () => ({ price: (await store.getProduct(s.id))?.priceFrom?.amountMinor ?? null })),
    listing: timed(async () => ({
      price: enginePrice((await store.listCategoryPage(s.category, { size: 24 }))?.products, s.id),
    })),
    related: timed(async () => ({ price: enginePrice(await store.relatedBlock(s.shownBy, { limit: 4 }), s.id) })),
    search: timed(async () => ({ price: enginePrice((await store.search({ text: s.title, size: 24 }))?.products, s.id) })),
    facets: timed(async () => ({
      count:
        (
          await store.facetCounts({
            category: s.category,
            filters: [{ kind: "price", currency: "BRL", min: price, max: price }],
            facets: [{ kind: "values", attribute: "cor" }],
          })
        )?.total ?? 0,
    })),
  };
  const typical = {
    page: timed(async () => ({ price: (await stack.page(s.id))?.price_from ?? null })),
    listing: timed(async () => ({ price: stackPrice((await stack.listing(s.category))?.cards, s.id) })),
    related: timed(async () => ({ price: stackPrice(await stack.related(s.shownBy), s.id) })),
    search: timed(async () => ({ price: stackPrice((await stack.search(s.title))?.cards, s.id) })),
    facets: timed(async () => ({
      count:
        (
          await stack.facets(s.category, [{ kind: "price", min: price, max: price }], [
            { kind: "values", attribute: "cor" },
          ])
        )?.total ?? 0,
    })),
  };
  const settle = async (side: Record<Surface, Promise<Cell>>) =>
    Object.fromEntries(await Promise.all(SURFACES.map(async (k) => [k, await side[k]] as const))) as Record<
      Surface,
      Cell
    >;
  const [e, t] = await Promise.all([settle(engine), settle(typical)]);
  return { engine: e, stack: t, price };
}

/** One side's write: when it was sent and acknowledged, or why it failed. */
export interface Written {
  sent: number;
  acked?: number;
  error?: string;
}

/** Sends the same price change to both sides at once. */
export async function write(sku: string, price: number): Promise<Record<Side, Written>> {
  const one = async (send: () => Promise<unknown>): Promise<Written> => {
    const sent = Date.now();
    try {
      await send();
      return { sent, acked: Date.now() };
    } catch (e) {
      return { sent, error: e instanceof Error ? e.message : String(e) };
    }
  };
  const store = conn().store(tenant());
  const [engine, typical] = await Promise.all([
    one(() => store.setPrice(sku, brl(price))),
    one(() => stack.setPrice(sku, price)),
  ]);
  return { engine, stack: typical };
}
