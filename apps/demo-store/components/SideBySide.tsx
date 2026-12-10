"use client";

import { useRouter } from "next/navigation";
import { useEffect, useRef, useState } from "react";

type Side = "engine" | "stack";
type Surface = "page" | "listing" | "related" | "search" | "facets";
const SIDES: Side[] = ["engine", "stack"];
const SURFACES: Surface[] = ["page", "listing", "related", "search", "facets"];

interface Cell {
  price?: number | null;
  count?: number;
  error?: string;
  started: number;
  ended: number;
}
type Reading = Record<Side, Record<Surface, Cell>> & { price: number };
interface Written {
  sent: number;
  acked?: number;
  error?: string;
}
interface Variant {
  sku: string;
  size: string;
  price: number;
  stock: number;
  available: boolean;
}

/** When a surface first showed the change: between `lo` and `hi` ms after the side's ack. */
interface Seen {
  lo: number;
  hi: number;
}

/** The price change being watched. */
interface Change {
  /** What page, listing, related and search should show once they have it. */
  priceFrom: number;
  /** The variant's new price, which facets count. */
  price: number;
  written: Record<Side, Written>;
  /** Per side and surface: the start of the latest read after the ack that did not show it yet. */
  lastMiss: Record<Side, Partial<Record<Surface, number>>>;
  seen: Record<Side, Partial<Record<Surface, Seen>>>;
}

const money = (minor: number | null | undefined) =>
  minor == null
    ? "—"
    : new Intl.NumberFormat("pt-BR", { style: "currency", currency: "BRL" }).format(minor / 100);

/** The product's card price: the lowest it can be bought at, else the lowest of any variant (`Page::price_from`). */
function priceFrom(variants: Variant[]): number {
  const buyable = variants.filter((v) => v.available && v.stock > 0).map((v) => v.price);
  return Math.min(...(buyable.length > 0 ? buyable : variants.map((v) => v.price)));
}

const LABELS: Record<Surface, [string, string]> = {
  page: ["Product page", "its price"],
  listing: ["Category listing", "its card"],
  related: ["Related block", "its card on another product"],
  search: ["Search", "its card in the results"],
  facets: ["Facet counts", "products at the new price"],
};

const POLICY: Record<"median" | "tuned", string> = {
  tuned:
    "tuned policy: a price change deletes the product page, its category listings and every related block that shows it from Redis",
  median: "median policy: a price change deletes the product page from Redis; listings and related blocks wait for their TTL",
};

export function SideBySide({
  products,
  subject,
  variants: initial,
  about,
}: {
  products: { id: string; title: string }[];
  subject: { id: string; title: string; category: string; shownBy: string };
  variants: Variant[];
  about: { policy: "median" | "tuned"; ttl_seconds: number };
}) {
  const router = useRouter();
  const [variants, setVariants] = useState(initial);
  const firstBuyable = initial.find((v) => v.available && v.stock > 0) ?? initial[0]!;
  const [sku, setSku] = useState(firstBuyable.sku);
  const [newPrice, setNewPrice] = useState(cheaper(priceFrom(initial)));
  const [reading, setReading] = useState<Reading>();
  const [change, setChange] = useState<Change>();
  const [writing, setWriting] = useState(false);
  const [error, setError] = useState<string>();
  const [now, setNow] = useState(Date.now());
  const changeRef = useRef<Change>(undefined);
  changeRef.current = change;
  const askedPrice = change?.price ?? priceFrom(variants);
  const askedRef = useRef(askedPrice);
  askedRef.current = askedPrice;

  // Read every surface on both sides, one reading in flight at a time,
  // about every 100 ms.
  useEffect(() => {
    let stop = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      const began = Date.now();
      try {
        const response = await fetch(
          `/api/side-by-side?product=${encodeURIComponent(subject.id)}&price=${askedRef.current}`,
          { cache: "no-store" },
        );
        if (response.ok) {
          const r = (await response.json()) as Reading;
          if (!stop) {
            setReading(r);
            observe(r);
          }
        }
      } catch {
        // the next poll tries again
      }
      if (!stop) timer = setTimeout(poll, Math.max(0, 100 - (Date.now() - began)));
    };
    poll();
    const clock = setInterval(() => setNow(Date.now()), 100);
    return () => {
      stop = true;
      clearTimeout(timer);
      clearInterval(clock);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [subject.id]);

  /** Records, for the change being watched, where each surface stands after this reading. */
  function observe(r: Reading) {
    const c = changeRef.current;
    if (!c) return;
    let changed = false;
    const next: Change = { ...c, lastMiss: { ...c.lastMiss }, seen: { ...c.seen } };
    for (const side of SIDES) {
      const acked = c.written[side].acked;
      if (acked === undefined) continue;
      next.lastMiss[side] = { ...c.lastMiss[side] };
      next.seen[side] = { ...c.seen[side] };
      for (const surface of SURFACES) {
        const cell = r[side][surface];
        // Only reads that started after the ack count: one started before
        // may have been answered before the write.
        if (next.seen[side][surface] || cell.started < acked || cell.error) continue;
        // A reading asked before the change was set counted the old price,
        // which the product's other variants may still have.
        if (surface === "facets" && r.price !== c.price) continue;
        const shows = surface === "facets" ? (cell.count ?? 0) >= 1 : cell.price === c.priceFrom;
        if (shows) {
          const miss = next.lastMiss[side][surface];
          next.seen[side][surface] = { lo: miss === undefined ? 0 : miss - acked, hi: cell.ended - acked };
        } else {
          next.lastMiss[side][surface] = cell.started;
        }
        changed = true;
      }
    }
    if (changed) setChange(next);
  }

  async function send() {
    const price = Math.round(newPrice * 100);
    if (!Number.isSafeInteger(price) || price <= 0) {
      setError("a price above zero");
      return;
    }
    setError(undefined);
    setWriting(true);
    try {
      const response = await fetch("/api/side-by-side", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ product: subject.id, sku, price }),
      });
      const written = (await response.json()) as Record<Side, Written> & { error?: string };
      if (!response.ok) throw new Error(written.error ?? response.statusText);
      const after = variants.map((v) => (v.sku === sku ? { ...v, price } : v));
      setVariants(after);
      setChange({
        priceFrom: priceFrom(after),
        price,
        written: { engine: written.engine, stack: written.stack },
        lastMiss: { engine: {}, stack: {} },
        seen: { engine: {}, stack: {} },
      });
      setNewPrice(cheaper(price));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setWriting(false);
    }
  }

  const agree =
    reading &&
    SURFACES.every((s) => {
      const [e, t] = [reading.engine[s], reading.stack[s]];
      return !e.error && !t.error && e.price === t.price && e.count === t.count;
    });

  return (
    <>
      <form
        className="inline sbs-controls"
        onSubmit={(e) => {
          e.preventDefault();
          send();
        }}
      >
        <label>
          Product
          <select value={subject.id} onChange={(e) => router.push(`/side-by-side?p=${encodeURIComponent(e.target.value)}`)}>
            {products.map((p) => (
              <option key={p.id} value={p.id}>
                {p.title}
              </option>
            ))}
          </select>
        </label>
        <label>
          Variant
          <select value={sku} onChange={(e) => setSku(e.target.value)}>
            {variants.map((v) => (
              <option key={v.sku} value={v.sku}>
                {v.size} · {money(v.price)} · {v.stock > 0 ? `${v.stock} in stock` : "out of stock"}
              </option>
            ))}
          </select>
        </label>
        <label>
          New price (R$)
          <input
            type="number"
            step="0.01"
            min="0.01"
            value={newPrice}
            onChange={(e) => setNewPrice(Number(e.target.value))}
          />
        </label>
        <button disabled={writing}>{writing ? "Sending…" : "Change the price on both"}</button>
      </form>
      {error && <p className="flash bad">{error}</p>}
      <p className="muted sbs-status">
        {change ? (
          <>
            Watching for <b>{money(change.priceFrom)}</b> on every surface.
          </>
        ) : agree ? (
          <>✓ Both sides show the same thing on every surface.</>
        ) : reading ? (
          <>The two sides differ: was each loaded from the same file?</>
        ) : (
          <>Reading…</>
        )}
      </p>

      <div className="sbs">
        {SIDES.map((side) => {
          const written = change?.written[side];
          return (
            <section key={side} className="sbs-side">
              <h2>{side === "engine" ? "commerce-db" : `Typical stack · ${about.policy}`}</h2>
              <p className="muted sbs-what">
                {side === "engine"
                  ? "One process. A write drops exactly the kept answers that showed the old price, before it is acknowledged."
                  : `Postgres → Debezium → Kafka → sync worker → Elasticsearch, Redis in front (TTL ${about.ttl_seconds} s); ${POLICY[about.policy]}.`}
              </p>
              <p className="sbs-ack mono">
                {!written ? (
                  <span className="muted">no write yet</span>
                ) : written.error ? (
                  <span className="bad-text">write failed: {written.error}</span>
                ) : (
                  <>write acknowledged in {written.acked! - written.sent} ms</>
                )}
              </p>
              <ul className="sbs-cells">
                {SURFACES.map((surface) => {
                  const cell = reading?.[side][surface];
                  const seen = change?.seen[side][surface];
                  const acked = written?.acked;
                  const state = !change || !acked ? "idle" : seen ? "seen" : "stale";
                  return (
                    <li key={surface} className={`sbs-cell ${state}`}>
                      <span className="sbs-name">
                        {LABELS[surface][0]}
                        <span className="muted"> · {LABELS[surface][1]}</span>
                      </span>
                      <span className="sbs-value mono">
                        {cell?.error ? (
                          <span className="bad-text" title={cell.error}>
                            error
                          </span>
                        ) : surface === "facets" ? (
                          `${cell?.count ?? "—"} at ${money(askedPrice)}`
                        ) : (
                          money(cell?.price)
                        )}
                      </span>
                      <span className="sbs-time mono">
                        {state === "seen"
                          ? seen!.lo === 0
                            ? `≤ ${seen!.hi} ms`
                            : `${fmt(seen!.lo)}–${fmt(seen!.hi)}`
                          : state === "stale"
                            ? `still old · ${fmt(now - acked!)}`
                            : ""}
                      </span>
                    </li>
                  );
                })}
              </ul>
            </section>
          );
        })}
      </div>
      <p className="muted small">
        A time is how long after the side acknowledged the write the surface first showed the new price: between
        the start of the last read that did not show it and the end of the first that did. Reads carry no
        version, as another shopper&apos;s wouldn&apos;t. The tables in <code>docs/benchmarks.md</code> measure the
        same thing with a probe, thousands of times.
      </p>
    </>
  );
}

/** About 10% less, in reais, ending in ,90: what the form suggests next. */
function cheaper(minor: number): number {
  return Math.max(0.9, Math.floor((minor * 0.9) / 100) - 0.1);
}

function fmt(ms: number): string {
  return ms < 1000 ? `${ms} ms` : `${(ms / 1000).toFixed(1)} s`;
}
