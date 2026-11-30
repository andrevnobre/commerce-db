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
