// The SDK's own types: plain objects with numbers, easy to pass to
// templates, JSON and React components, rather than the generated
// messages with bigints. Converting is the SDK's job (convert.ts).

/** An amount in a currency's minor unit: BRL 19.90 is 1990. */
export interface Price {
  amountMinor: number;
  /** ISO 4217, such as "BRL". */
  currency: string;
}

/** BRL 49.90 is `brl(4990)`. */
export function brl(centavos: number): Price {
  return { amountMinor: centavos, currency: "BRL" };
}

/** One attribute's value, of the attribute's kind. */
export type AttributeValue =
  | { kind: "enum"; value: string }
  | { kind: "enumSet"; values: string[] }
  /** Scaled: with scale 2, 1.50 is 150n. A bigint, as it may exceed 2^53. */
  | { kind: "integer"; value: bigint }
  | { kind: "bool"; value: boolean }
  | { kind: "text"; value: string };

/** Attribute values by attribute name. */
export type Attributes = Record<string, AttributeValue>;

/** An attribute's type. */
export type AttributeKind = "enum" | "enumSet" | "bool" | "text" | { integer: { scale: number } };

/** A product's lifecycle status. Only active products are shown. */
export type Status = "draft" | "active" | "archived";

/** A product as written: at least one variant. */
export interface ProductInput {
  id: string;
  status: Status;
  title: string;
  description?: string;
  /** Shared by every variant unless a variant sets its own. */
  attributes?: Attributes;
  variants: VariantInput[];
}

/** A variant as written with its product. */
export interface VariantInput {
  sku: string;
  attributes?: Attributes;
  /** Absent keeps the current price. */
  price?: Price;
}

/** A category as written. */
export interface CategoryInput {
  id: string;
  name: string;
  slug: string;
  /** Absent for a root. Fixed once created: `op.moveCategory` changes it. */
  parent?: string;
  /** Order among its siblings: lower comes first. */
  rank?: number;
}

/** A category as a link: what a breadcrumb shows. */
export interface CategoryRef {
  id: string;
  name: string;
  slug: string;
}

/** A product page. */
export interface ProductView {
  id: string;
  title: string;
  description: string;
  attributes: Attributes;
  variants: VariantView[];
  /** One breadcrumb, root first, per category the product is directly in. */
  breadcrumbs: CategoryRef[][];
  /** The lowest price it can be bought at, or of any priced variant. */
  priceFrom?: Price;
  purchasable: boolean;
}

/** A variant on a product page. */
export interface VariantView {
  sku: string;
  /** The product's attributes with the variant's own over them. */
  attributes: Attributes;
  price?: Price;
  stock: number;
  available: boolean;
  /** Offered, in stock and priced. */
  purchasable: boolean;
}

/** A product in a listing or a related block. */
export interface ProductCard {
  id: string;
  title: string;
  priceFrom?: Price;
  purchasable: boolean;
}

/** A page of a category listing. */
export interface CategoryPage {
  /** Root first, ending with the category. */
  breadcrumb: CategoryRef[];
  products: ProductCard[];
  hasNext: boolean;
}

/** What one operation did. */
export type Result =
  | { kind: "done" }
  | { kind: "created" }
  | { kind: "updated" }
  /** The stock after an adjustment. */
  | { kind: "stock"; stock: number }
  /** Whether an unlink removed an edge. */
  | { kind: "unlinked"; unlinked: boolean };

/**
 * One filter of a facet count or a search. Bounds are inclusive, in the
 * unit values are written in (minor units, the scaled integer); an absent
 * bound is open.
 */
export type Filter =
  /** Any of these values of an enum, enum set or bool ("true", "false") attribute. */
  | { kind: "values"; attribute: string; values: string[] }
  | { kind: "integer"; attribute: string; min?: number; max?: number }
  | { kind: "price"; currency: string; min?: number; max?: number };

/** What to count. Bands: below the first boundary, from each to just below the next, from the last up. */
export type Facet =
  | { kind: "values"; attribute: string }
  | { kind: "integer"; attribute: string; boundaries: number[] }
  | { kind: "price"; currency: string; boundaries: number[] };

/** A search's order. Every order ends with the newest product first, so pages are stable. */
export type Sort =
  /** By match score; without text, newest first. */
  | "relevance"
  | "newest"
  /** By the lowest price in a currency among the variants that matched. */
  | { lowestPrice: string }
  /** By the highest price in a currency among the variants that matched. */
  | { highestPrice: string }
  /** The category's own order, then its subcategories' products. Needs a category. */
  | "categoryRank";

/** What a count counts: an attribute value, or a band (bounds inclusive, absent at an open end). */
export type FacetValue =
  | { kind: "value"; name: string }
  | { kind: "integer"; min?: number; max?: number }
  | { kind: "price"; min?: number; max?: number };

/** How many products a value or band would leave. */
export interface FacetCount {
  value: FacetValue;
  products: number;
}

/** What `store.facetCounts` counts. */
export interface FacetQuery {
  /** The category, with its subcategories. */
  category: string;
  /** All must pass on one variant; at most one per attribute and one for price. */
  filters?: Filter[];
  /** Each counted against every filter but its own. */
  facets?: Facet[];
  /** Count only variants that can be bought. */
  onlyPurchasable?: boolean;
}

/** The answer to `store.facetCounts`. */
export interface FacetCountsResult {
  /** How many products pass every filter. */
  total: number;
  /** Each facet's counts, in the query's order. */
  facets: FacetCount[][];
}

/** What `store.search` looks for. */
export interface SearchQuery {
  /** What the shopper typed: every word must match; a last word not followed by a space is a prefix. */
  text?: string;
  /** A category, with its subcategories; absent for the whole catalog. */
  category?: string;
  filters?: Filter[];
  /** Counted over the result. */
  facets?: Facet[];
  onlyPurchasable?: boolean;
  /** Default "relevance". */
  sort?: Sort;
  /** From 0. */
  page?: number;
  /** 1 to 100; default 24. */
  size?: number;
}

/** One page of search results. */
export interface SearchPage {
  /** How many products matched. */
  total: number;
  products: ProductCard[];
  /** Each facet's counts over the result, in the query's order. */
  facets: FacetCount[][];
  /** The word being typed starts more terms than search expands it into. */
  truncated: boolean;
}
