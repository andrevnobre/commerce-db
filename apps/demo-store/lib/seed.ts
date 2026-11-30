// A small catalog for a new store: what the app shows on first run.

import { brl, op, type Op, type Store } from "@commerce-db/sdk";

const categories = [
  { id: "roupas", name: "Roupas", slug: "roupas", rank: 1 },
  { id: "camisetas", name: "Camisetas", slug: "camisetas", parent: "roupas", rank: 1 },
  { id: "calcas", name: "Calças", slug: "calcas", parent: "roupas", rank: 2 },
  { id: "calcados", name: "Calçados", slug: "calcados", rank: 2 },
  { id: "tenis", name: "Tênis", slug: "tenis", parent: "calcados", rank: 1 },
  { id: "acessorios", name: "Acessórios", slug: "acessorios", rank: 3 },
];

const colors = ["preto", "branco", "azul", "verde", "cinza"];

const families: { category: string; noun: string; sizes: string[]; price: number; items: string[] }[] = [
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
];

const slug = (text: string) =>
  text
    .normalize("NFD")
    .replace(/[̀-ͯ]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/(^-|-$)/g, "");

/** Loads the demo catalog into `store`, which must be empty. */
export async function seed(store: Store): Promise<number> {
  const ops: Op[] = [
    op.defineAttribute("tamanho", "enum"),
    op.defineAttribute("cor", "enum"),
    ...[...new Set(families.flatMap((f) => f.sizes))].map((size) => op.addEnumValue("tamanho", size)),
    ...colors.map((color) => op.addEnumValue("cor", color)),
    ...categories.map((category) => op.putCategory(category)),
  ];
  const related: Op[] = [];
  let n = 0;
  for (const family of families) {
    const ids = family.items.map((item) => slug(`${family.noun} ${item}`));
    family.items.forEach((item, i) => {
      const id = ids[i]!;
      const color = colors[(n + i) % colors.length]!;
      ops.push(
        op.upsertProduct({
          id,
          status: i === family.items.length - 1 ? "draft" : "active",
          title: `${family.noun} ${item}`,
          description: `${family.noun} ${item}, cor ${color}.`,
          attributes: { cor: { kind: "enum", value: color } },
          variants: family.sizes.map((size) => ({
            sku: `${id}-${slug(size)}`,
            attributes: { tamanho: { kind: "enum", value: size } },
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
