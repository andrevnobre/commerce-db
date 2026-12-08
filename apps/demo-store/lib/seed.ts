// A small catalog for a new store: what the app shows on first run.

import { brl, op, type Op, type Store } from "@commerce-db/sdk";

/** A catalog to seed: its categories, product families and attributes. */
interface Catalog {
  categories: { id: string; name: string; slug: string; parent?: string; rank: number }[];
  /** The attribute every variant has (a size), and the one every product has. */
  variantAttribute: string;
  productAttribute: string;
  /** The product attribute's values, one per product in turn. */
  values: string[];
  /** Words for the product attribute in a description. */
  describe: (value: string) => string;
  families: { category: string; noun: string; sizes: string[]; price: number; items: string[] }[];
}

/** Clothes and shoes: the default store. */
const roupas: Catalog = {
  categories: [
    { id: "roupas", name: "Roupas", slug: "roupas", rank: 1 },
    { id: "camisetas", name: "Camisetas", slug: "camisetas", parent: "roupas", rank: 1 },
    { id: "calcas", name: "Calças", slug: "calcas", parent: "roupas", rank: 2 },
    { id: "calcados", name: "Calçados", slug: "calcados", rank: 2 },
    { id: "tenis", name: "Tênis", slug: "tenis", parent: "calcados", rank: 1 },
    { id: "acessorios", name: "Acessórios", slug: "acessorios", rank: 3 },
  ],
  variantAttribute: "tamanho",
  productAttribute: "cor",
  values: ["preto", "branco", "azul", "verde", "cinza"],
  describe: (color) => `cor ${color}`,
  families: [
    {
      category: "camisetas",
      noun: "Camiseta",
      sizes: ["P", "M", "G"],
      price: 4990,
      items: ["básica", "listrada", "gola V", "oversized", "manga longa", "polo", "regata", "estampada"],
    },
    {
      category: "calcas",
      noun: "Calça",
      sizes: ["38", "40", "42"],
      price: 14990,
      items: ["jeans reta", "jeans skinny", "chino", "moletom", "cargo", "linho"],
    },
    {
      category: "tenis",
      noun: "Tênis",
      sizes: ["39", "40", "41", "42"],
      price: 29990,
      items: ["corrida", "casual", "couro", "lona", "skate", "trilha"],
    },
    {
      category: "acessorios",
      noun: "Boné",
      sizes: ["U"],
      price: 7990,
      items: ["aba reta", "dad hat", "trucker", "bucket"],
    },
  ],
};

/**
 * A wine shop: another tenant with its own attributes (grape and bottle
 * instead of colour and size), so two stores side by side show that each
 * has its own schema, catalog and versions.
 */
const adega: Catalog = {
  categories: [
    { id: "tintos", name: "Tintos", slug: "tintos", rank: 1 },
    { id: "brancos", name: "Brancos", slug: "brancos", rank: 2 },
    { id: "espumantes", name: "Espumantes", slug: "espumantes", rank: 3 },
  ],
  variantAttribute: "garrafa",
  productAttribute: "uva",
  values: ["malbec", "cabernet", "chardonnay", "touriga", "pinot noir"],
  describe: (grape) => `uva ${grape}`,
  families: [
    {
      category: "tintos",
      noun: "Tinto",
      sizes: ["375 ml", "750 ml", "1,5 L"],
      price: 8990,
      items: ["Mendoza", "Douro", "Campanha", "Serra Gaúcha", "Alentejo"],
    },
    {
      category: "brancos",
      noun: "Branco",
      sizes: ["750 ml"],
      price: 6990,
      items: ["Vale dos Vinhedos", "Minho", "Casablanca", "Borgonha"],
    },
    {
      category: "espumantes",
      noun: "Espumante",
      sizes: ["750 ml", "1,5 L"],
      price: 9990,
      items: ["brut", "nature", "moscatel"],
    },
  ],
};

/** The catalogs a store can be seeded with, by name. */
export const catalogs: Record<string, Catalog> = { roupas, adega };

/**
 * A shape of the store's own, in the shape language (docs/shapes.md): the
 * home page's offers. Every store registers the same text; it is checked
 * against each one's own schema.
 */
export const OFFERS = `DEFINE SHAPE ofertas (n)
  DESCRIPTION 'The cheapest products a shopper can buy now, for the home page'
AS
  SELECT product.id, product.title, product.price FROM product
  WHERE PURCHASABLE
  ORDER BY product.price['BRL']
  LIMIT $n`;

const slug = (text: string) =>
  text
    .normalize("NFD")
    .replace(/[̀-ͯ]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/(^-|-$)/g, "");

/** Loads `catalog` into `store`, which must be empty; returns its product count. */
export async function seed(store: Store, catalog: Catalog = roupas): Promise<number> {
  const { families, values, variantAttribute, productAttribute } = catalog;
  const ops: Op[] = [
    op.defineAttribute(variantAttribute, "enum"),
    op.defineAttribute(productAttribute, "enum"),
    ...[...new Set(families.flatMap((f) => f.sizes))].map((size) => op.addEnumValue(variantAttribute, size)),
    ...values.map((value) => op.addEnumValue(productAttribute, value)),
    ...catalog.categories.map((category) => op.putCategory(category)),
  ];
  const related: Op[] = [];
  let n = 0;
  for (const family of families) {
    const ids = family.items.map((item) => slug(`${family.noun} ${item}`));
    family.items.forEach((item, i) => {
      const id = ids[i]!;
      const value = values[(n + i) % values.length]!;
      ops.push(
        op.upsertProduct({
          id,
          status: i === family.items.length - 1 ? "draft" : "active",
          title: `${family.noun} ${item}`,
          description: `${family.noun} ${item}, ${catalog.describe(value)}.`,
          attributes: { [productAttribute]: { kind: "enum", value } },
          variants: family.sizes.map((size) => ({
            sku: `${id}-${slug(size)}`,
            attributes: { [variantAttribute]: { kind: "enum", value: size } },
            price: brl(family.price + i * 1000),
          })),
        }),
        ...family.sizes.map((size, s) => op.adjustStock(`${id}-${slug(size)}`, (i + s) % 4 === 0 ? 0 : 5 + i)),
        op.linkCategory(id, family.category, i),
      );
      for (const offset of [1, 2]) {
        related.push(op.linkRelated(id, ids[(i + offset) % ids.length]!, offset));
      }
    });
    n += family.items.length;
  }
  ops.push(...related);
  for (let at = 0; at < ops.length; at += 64) {
    await store.apply(`seed-${at}`, ...ops.slice(at, at + 64));
  }
  return n;
}
