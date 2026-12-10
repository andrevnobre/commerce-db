// The typical stack's storefront backend, over HTTP: `stack serve`
// (crates/stack/src/serve.rs), the same backend the comparison benchmark
// measures. Only the side-by-side page uses it.

import "server-only";

/** Where `stack serve` listens: $STACK_URL, http://127.0.0.1:8090 by default. */
export const stackUrl = () => process.env.STACK_URL ?? "http://127.0.0.1:8090";

export interface StackCard {
  id: string;
  title: string;
  price_from: number | null;
}

export interface StackPage {
  id: string;
  title: string;
  variants: { sku: string; price: number; stock: number }[];
  price_from: number | null;
}

/** Which cached answers a price change deletes, and how long one lives. */
export interface StackAbout {
  policy: "median" | "tuned";
  ttl_seconds: number;
}

type StackFilter =
  | { kind: "values"; attribute: string; values: string[] }
  | { kind: "price"; min?: number; max?: number };

/** A JSON call; undefined on a 404. */
async function call<T>(method: string, path: string, body?: unknown): Promise<T | undefined> {
  const response = await fetch(`${stackUrl()}${path}`, {
    method,
    headers: body === undefined ? {} : { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
    cache: "no-store",
  });
  if (response.status === 404) return undefined;
  if (!response.ok) {
    throw new Error(`stack ${method} ${path}: ${response.status} ${await response.text()}`);
  }
  return (await response.json()) as T;
}

const at = (id: string) => encodeURIComponent(id);

export const stack = {
  about: () => call<StackAbout>("GET", "/"),
  page: (product: string) => call<StackPage>("GET", `/products/${at(product)}`),
  listing: (category: string, size = 24) =>
    call<{ cards: StackCard[]; has_next: boolean }>("GET", `/categories/${at(category)}/listing?size=${size}`),
  related: (product: string, limit = 4) => call<StackCard[]>("GET", `/products/${at(product)}/related?limit=${limit}`),
  search: (text: string, size = 24) =>
    call<{ total: number; cards: StackCard[] }>("POST", "/search", { text, size }),
  facets: (category: string, filters: StackFilter[], facets: { kind: "values"; attribute: string }[]) =>
    call<{ total: number; facets: { value?: string; products: number }[][] }>("POST", "/facets", {
      category,
      filters,
      facets,
    }),
  setPrice: async (sku: string, price: number) => {
    if ((await call("PUT", `/skus/${at(sku)}/price`, { price })) === undefined) {
      throw new Error(`stack: no variant ${sku}`);
    }
  },
};
