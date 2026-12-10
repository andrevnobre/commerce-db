// The side-by-side page's calls: GET reads every surface on both sides,
// POST sends one price change to both.

import { read, subject, write } from "@/lib/sideBySide";

export const dynamic = "force-dynamic";

const bad = (message: string) => Response.json({ error: message }, { status: 400 });

/** ?product=ID&price=MINOR: every surface on both sides; facets asked about `price`. */
export async function GET(request: Request) {
  const url = new URL(request.url);
  const price = Number(url.searchParams.get("price"));
  if (!Number.isSafeInteger(price) || price <= 0) return bad("price: a positive amount in centavos");
  const s = subject(url.searchParams.get("product") ?? undefined);
  return Response.json(await read(s, price));
}

/** {product, sku, price}: the same price change, sent to both sides at once. */
export async function POST(request: Request) {
  const { product, sku, price } = (await request.json()) as { product?: string; sku?: string; price?: number };
  const s = subject(product);
  if (s.id !== product || !s.variants.some((v) => v.sku === sku)) return bad(`no variant ${sku} of ${product}`);
  if (!Number.isSafeInteger(price) || price! <= 0) return bad("price: a positive amount in centavos");
  return Response.json(await write(sku!, price!));
}
