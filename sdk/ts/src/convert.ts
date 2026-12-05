// Between the SDK's plain types and the generated messages.

import { create, type MessageInitShape } from "@bufbuild/protobuf";
import {
  AttributeKind as WireKind,
  type AttributeValue as WireValue,
  type Ack as WireAck,
  type CategoryPage as WirePage,
  type CategoryRef as WireRef,
  type Price as WirePrice,
  type ProductCard as WireCard,
  type ProductView as WireView,
  type FacetCountsResult as WireCounts,
  type FacetResult as WireFacetResult,
  type SearchPage as WireSearchPage,
  type FilterSchema,
  type FacetSchema,
  type SortSchema,
  AttributeValueSchema,
  Status as WireStatus,
} from "./gen/commerce/v1/commerce_pb.js";
import type {
  AttributeKind,
  AttributeValue,
  Attributes,
  CategoryPage,
  CategoryRef,
  Price,
  ProductCard,
  ProductView,
  Facet,
  FacetCount,
  FacetCountsResult,
  Filter,
  Result,
  SearchPage,
  Sort,
  Status,
} from "./types.ts";

/** A 64-bit value from the wire, as a number: exact up to 2^53. */
export function toNumber(value: bigint): number {
  const number = Number(value);
  if (!Number.isSafeInteger(number)) {
    throw new RangeError(`${value} does not fit a JavaScript number exactly`);
  }
  return number;
}

/** A number for a 64-bit field. */
export function toBigInt(value: number, what: string): bigint {
  if (!Number.isSafeInteger(value)) {
    throw new RangeError(`${what} must be an integer, got ${value}`);
  }
  return BigInt(value);
}

export function priceOut(price: WirePrice | undefined): Price | undefined {
  return price && { amountMinor: toNumber(price.amountMinor), currency: price.currency };
}

export function priceIn(price: Price): MessageInitShape<typeof import("./gen/commerce/v1/commerce_pb.js").PriceSchema> {
  return { amountMinor: toBigInt(price.amountMinor, "price"), currency: price.currency };
}

function attributeOut(value: WireValue): AttributeValue {
  const v = value.value;
  switch (v.case) {
    case "enum":
      return { kind: "enum", value: v.value };
    case "enumSet":
      return { kind: "enumSet", values: [...v.value.values] };
    case "integer":
      return { kind: "integer", value: v.value };
    case "bool":
      return { kind: "bool", value: v.value };
    case "text":
      return { kind: "text", value: v.value };
    default:
      throw new Error("an attribute value with no value");
  }
}

export function attributesOut(attributes: { [name: string]: WireValue }): Attributes {
  return Object.fromEntries(Object.entries(attributes).map(([name, v]) => [name, attributeOut(v)]));
}

export function attributesIn(attributes: Attributes | undefined): { [name: string]: WireValue } {
  const out: { [name: string]: WireValue } = {};
  for (const [name, a] of Object.entries(attributes ?? {})) {
    const value =
      a.kind === "enum"
        ? { case: "enum" as const, value: a.value }
        : a.kind === "enumSet"
          ? { case: "enumSet" as const, value: { values: a.values } }
          : a.kind === "integer"
            ? { case: "integer" as const, value: a.value }
            : a.kind === "bool"
              ? { case: "bool" as const, value: a.value }
              : { case: "text" as const, value: a.value };
    out[name] = create(AttributeValueSchema, { value });
  }
  return out;
}

export function statusIn(status: Status): WireStatus {
  switch (status) {
    case "draft":
      return WireStatus.DRAFT;
    case "active":
      return WireStatus.ACTIVE;
    case "archived":
      return WireStatus.ARCHIVED;
  }
}

export function kindIn(kind: AttributeKind): { kind: WireKind; scale: number } {
  if (typeof kind === "object") return { kind: WireKind.INTEGER, scale: kind.integer.scale };
  const kinds = {
    enum: WireKind.ENUM,
    enumSet: WireKind.ENUM_SET,
    bool: WireKind.BOOL,
    text: WireKind.TEXT,
  } as const;
  return { kind: kinds[kind], scale: 0 };
}

function refOut(ref: WireRef): CategoryRef {
  return { id: ref.id, name: ref.name, slug: ref.slug };
}

export function cardOut(card: WireCard): ProductCard {
  return {
    id: card.id,
    title: card.title,
    ...(card.priceFrom && { priceFrom: priceOut(card.priceFrom) }),
    purchasable: card.purchasable,
  };
}

export function viewOut(view: WireView): ProductView {
  return {
    id: view.id,
    title: view.title,
    description: view.description,
    attributes: attributesOut(view.attributes),
    variants: view.variants.map((v) => ({
      sku: v.sku,
      attributes: attributesOut(v.attributes),
      ...(v.price && { price: priceOut(v.price) }),
      stock: toNumber(v.stock),
      available: v.available,
      purchasable: v.purchasable,
    })),
    breadcrumbs: view.breadcrumbs.map((b) => b.categories.map(refOut)),
    ...(view.priceFrom && { priceFrom: priceOut(view.priceFrom) }),
    purchasable: view.purchasable,
  };
}

export function pageOut(page: WirePage): CategoryPage {
  return {
    breadcrumb: page.breadcrumb.map(refOut),
    products: page.products.map(cardOut),
    hasNext: page.hasNext,
  };
}

export function resultsOut(ack: WireAck): Result[] {
  return ack.results.map((r): Result => {
    const result = r.result;
    switch (result.case) {
      case "created":
        return { kind: "created" };
      case "updated":
        return { kind: "updated" };
      case "stock":
        return { kind: "stock", stock: toNumber(result.value) };
      case "unlinked":
        return { kind: "unlinked", unlinked: result.value };
      default:
        return { kind: "done" };
    }
  });
}

// ---- Facets and search ------------------------------------------------------

const optional = (value: number | undefined, what: string) =>
  value === undefined ? undefined : toBigInt(value, what);

export function filtersIn(filters: Filter[] = []): MessageInitShape<typeof FilterSchema>[] {
  return filters.map((filter) => {
    switch (filter.kind) {
      case "values":
        return { filter: { case: "values", value: { attribute: filter.attribute, values: filter.values } } };
      case "integer":
        return {
          filter: {
            case: "integer",
            value: {
              attribute: filter.attribute,
              min: optional(filter.min, "minimum"),
              max: optional(filter.max, "maximum"),
            },
          },
        };
      case "price":
        return {
          filter: {
            case: "price",
            value: {
              currency: filter.currency,
              min: optional(filter.min, "minimum"),
              max: optional(filter.max, "maximum"),
            },
          },
        };
    }
  });
}

export function facetsIn(facets: Facet[] = []): MessageInitShape<typeof FacetSchema>[] {
  return facets.map((facet) => {
    switch (facet.kind) {
      case "values":
        return { facet: { case: "values", value: { attribute: facet.attribute } } };
      case "integer":
        return {
          facet: {
            case: "integer",
            value: { attribute: facet.attribute, boundaries: facet.boundaries.map((b) => toBigInt(b, "boundary")) },
          },
        };
      case "price":
        return {
          facet: {
            case: "price",
            value: { currency: facet.currency, boundaries: facet.boundaries.map((b) => toBigInt(b, "boundary")) },
          },
        };
    }
  });
}

export function sortIn(sort: Sort = "relevance"): MessageInitShape<typeof SortSchema> {
  if (sort === "relevance") return { sort: { case: "relevance", value: {} } };
  if (sort === "newest") return { sort: { case: "newest", value: {} } };
  if (sort === "categoryRank") return { sort: { case: "categoryRank", value: {} } };
  if ("lowestPrice" in sort) return { sort: { case: "priceLowest", value: { currency: sort.lowestPrice } } };
  return { sort: { case: "priceHighest", value: { currency: sort.highestPrice } } };
}

const bound = (value: bigint | undefined) => (value === undefined ? {} : { value: toNumber(value) });

function facetResultsOut(facets: WireFacetResult[]): FacetCount[][] {
  return facets.map((facet) =>
    facet.counts.map((count): FacetCount => {
      const products = toNumber(count.products);
      const v = count.value;
      switch (v.case) {
        case "name":
          return { value: { kind: "value", name: v.value }, products };
        case "integer":
        case "price": {
          const min = bound(v.value.min).value;
          const max = bound(v.value.max).value;
          return {
            value: {
              kind: v.case,
              ...(min === undefined ? {} : { min }),
              ...(max === undefined ? {} : { max }),
            },
            products,
          };
        }
        default:
          throw new Error("a facet count without a value");
      }
    }),
  );
}

export function countsOut(counts: WireCounts): FacetCountsResult {
  return { total: toNumber(counts.total), facets: facetResultsOut(counts.facets) };
}

export function searchPageOut(page: WireSearchPage): SearchPage {
  return {
    total: toNumber(page.total),
    products: page.products.map(cardOut),
    facets: facetResultsOut(page.facets),
    truncated: page.truncated,
  };
}
