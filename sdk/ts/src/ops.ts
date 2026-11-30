// The operations of a request, applied by `Store.apply`.

import type { MessageInitShape } from "@bufbuild/protobuf";
import type { WriteOpSchema } from "./gen/commerce/v1/commerce_pb.js";
import { attributesIn, kindIn, priceIn, statusIn, toBigInt } from "./convert.ts";
import type { AttributeKind, CategoryInput, Price, ProductInput } from "./types.ts";

/** One operation of a request, made by the functions of `op`. */
export interface Op {
  /** The operation as sent. */
  readonly wire: MessageInitShape<typeof WriteOpSchema>;
}

function make(value: MessageInitShape<typeof WriteOpSchema>["op"]): Op {
  return { wire: { op: value } };
}

/** Builds the operations of a request. */
export const op = {
  /** Creates or replaces a product. */
  upsertProduct(product: ProductInput): Op {
    return make({
      case: "upsertProduct",
      value: {
        externalId: product.id,
        status: statusIn(product.status),
        title: product.title,
        description: product.description ?? "",
        attributes: attributesIn(product.attributes),
        variants: product.variants.map((v) => ({
          externalId: v.sku,
          attributes: attributesIn(v.attributes),
          ...(v.price && { price: priceIn(v.price) }),
        })),
      },
    });
  },

  /** Deletes a product with its variants and edges. */
  deleteProduct(product: string): Op {
    return make({ case: "deleteProduct", value: { product } });
  },

  /** Sets a variant's price. */
  setPrice(sku: string, price: Price): Op {
    return make({ case: "setPrice", value: { sku, price: priceIn(price) } });
  },

  /** Adds `delta` to a variant's stock; a decrease below zero fails the request. */
  adjustStock(sku: string, delta: number): Op {
    return make({ case: "adjustStock", value: { sku, delta: toBigInt(delta, "delta") } });
  },

  /** `adjustStock` where a decrease may go below zero: an ERP correction, a backorder. */
  adjustStockAllowingNegative(sku: string, delta: number): Op {
    return make({
      case: "adjustStock",
      value: { sku, delta: toBigInt(delta, "delta"), allowNegative: true },
    });
  },

  /** Offers a variant for sale, or withdraws it. */
  setAvailability(sku: string, available: boolean): Op {
    return make({ case: "setAvailability", value: { sku, available } });
  },

  /** Creates a category or updates its name, slug and rank. */
  putCategory(category: CategoryInput): Op {
    return make({
      case: "putCategory",
      value: {
        externalId: category.id,
        name: category.name,
        slug: category.slug,
        ...(category.parent !== undefined && { parent: category.parent }),
        rank: toBigInt(category.rank ?? 0, "rank"),
      },
    });
  },

  /** Moves a category with its subtree under `parent`, or to the roots without one. */
  moveCategory(category: string, parent?: string): Op {
    return make({ case: "moveCategory", value: { category, ...(parent !== undefined && { parent }) } });
  },

  /** Deletes a category that has no children. */
  deleteCategory(category: string): Op {
    return make({ case: "deleteCategory", value: { category } });
  },

  /** Declares an attribute. */
  defineAttribute(name: string, kind: AttributeKind): Op {
    return make({ case: "defineAttribute", value: { name, ...kindIn(kind) } });
  },

  /** Adds a value to an enum or enum-set attribute. */
  addEnumValue(attribute: string, value: string): Op {
    return make({ case: "addEnumValue", value: { attribute, value } });
  },

  /** Renames an enum value. */
  renameEnumValue(attribute: string, from: string, to: string): Op {
    return make({ case: "renameEnumValue", value: { attribute, from, to } });
  },

  /** Puts a product directly in a category at `rank`, or moves it there. */
  linkCategory(product: string, category: string, rank = 0): Op {
    return make({ case: "linkCategory", value: { product, category, rank: toBigInt(rank, "rank") } });
  },

  /** Takes a product out of a category. */
  unlinkCategory(product: string, category: string): Op {
    return make({ case: "unlinkCategory", value: { product, category } });
  },

  /** Shows `shown` in `product`'s related block at `position`. */
  linkRelated(product: string, shown: string, position = 0): Op {
    return make({
      case: "linkRelated",
      value: { product, shown, position: toBigInt(position, "position") },
    });
  },

  /** Stops showing `shown` in `product`'s related block. */
  unlinkRelated(product: string, shown: string): Op {
    return make({ case: "unlinkRelated", value: { product, shown } });
  },
};
