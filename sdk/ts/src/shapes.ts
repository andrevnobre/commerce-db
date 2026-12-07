// Registered shapes: a provider's own reads, written in the shape language
// (docs/shapes.md) and registered per tenant.

import type { MessageInitShape } from "@bufbuild/protobuf";

import { filtersIn, priceOut, toNumber } from "./convert.ts";
import {
  ColumnType,
  ParamType,
  type Cell as WireCell,
  type ShapeInfo as WireShapeInfo,
  type ValueSchema,
} from "./gen/commerce/v1/commerce_pb.js";
import type { Filter, Price } from "./types.ts";

/** A shape as validated or registered. */
export interface ShapeInfo {
  name: string;
  /** Its registration's number in the tenant, higher for later; 0 when only validated. */
  version: number;
  /** What it is for, as its DESCRIPTION says. */
  description: string;
  /** In the order a call passes them. */
  params: { name: string; type: ParamTypeName }[];
  /** What each row holds, in order. */
  columns: Column[];
  /** Whether answers are kept and dropped by the writes that change them; otherwise computed per call. */
  kept: boolean;
  /** The shape in canonical form. */
  text: string;
  /** The tenant's attributes it reads. */
  attributes: string[];
  /** Seconds since the Unix epoch; 0 when only validated. */
  registeredAt: number;
  /** What it costs the tenant, estimated from its catalog now; empty from listShapes. */
  cost: ShapeCost;
  /** The method that calls it: "Storefront.Call" for a registered shape. */
  method: string;
  /** A built-in shape, answered by its own method's typed message, named in `answer`. */
  builtIn: boolean;
  answer: string;
  /** For a registered shape that no longer compiles: why. */
  problems: ShapeProblem[];
}

/** What a shape costs, from the tenant's catalog now: answers and fan-out are upper bounds; bytes an estimate. */
export interface ShapeCost {
  /** Whether answers are kept; otherwise each call is computed. */
  kept: boolean;
  /** What a kept answer depends on. */
  dependsOn: string[];
  /** The structures it reads; registering builds none. */
  reads: string[];
  /** How many different answers it can keep; undefined when unbounded, said in `answersUnbounded`. */
  answers: number | undefined;
  answersUnbounded: string;
  /** About how many bytes one full answer takes, from a sample of products: an estimate, not a bound. */
  bytesPerAnswer: number;
  /** How many kept answers one write to one product can drop; undefined when unbounded. */
  fanOut: number | undefined;
  /** The most products one answer reads. */
  productsRead: number;
  /** What to look at twice before registering. */
  warnings: string[];
}

export type ParamTypeName = "text" | "integer" | "bool" | "textList" | "filters" | "facets" | "sort";

/** One column of a registered shape's rows. */
export interface Column {
  name: string;
  type: "text" | "textList" | "decimal" | "bool" | "money";
  /** For a decimal: its places. */
  scale: number;
}

/**
 * A value for a parameter, of its type: a string for text, a number or
 * bigint for an integer, a boolean, a string array for a list of text, or
 * `{ filters }` for what a shopper ticked.
 */
export type Arg = string | number | bigint | boolean | string[] | { filters: Filter[] };

/** An integer attribute's value, exactly: units / 10^scale. */
export interface Decimal {
  units: bigint;
  scale: number;
}

/** One value of a row; undefined when the product has no value there. */
export type Cell = string | string[] | Decimal | boolean | Price | undefined;

/** A registered shape's answer. */
export interface Rows {
  /** False when what the shape starts from doesn't exist: the product or category it names, or a product not shown. */
  found: boolean;
  columns: Column[];
  /** Per column, in order. */
  rows: Cell[][];
  /** Whether a later page has rows; always false with LIMIT. */
  hasNext: boolean;
  /** The registration that answered. */
  shapeVersion: number;
}

/** One problem with a shape's text: where, why, and what to write instead. */
export interface ShapeProblem {
  message: string;
  /** From 1; columns count characters. */
  line: number;
  column: number;
  endLine: number;
  endColumn: number;
  why: string;
  instead: string;
}

const paramTypes: Record<ParamType, ParamTypeName | undefined> = {
  [ParamType.UNSPECIFIED]: undefined,
  [ParamType.TEXT]: "text",
  [ParamType.INTEGER]: "integer",
  [ParamType.BOOL]: "bool",
  [ParamType.TEXT_LIST]: "textList",
  [ParamType.FILTERS]: "filters",
  [ParamType.FACETS]: "facets",
  [ParamType.SORT]: "sort",
};

const columnTypes: Record<ColumnType, Column["type"] | undefined> = {
  [ColumnType.UNSPECIFIED]: undefined,
  [ColumnType.TEXT]: "text",
  [ColumnType.TEXT_LIST]: "textList",
  [ColumnType.DECIMAL]: "decimal",
  [ColumnType.BOOL]: "bool",
  [ColumnType.MONEY]: "money",
};

function known<T>(value: T | undefined, what: string): T {
  if (value === undefined) throw new Error(`commerce-db: an unknown ${what}`);
  return value;
}

export function columnsOut(columns: WireShapeInfo["columns"]): Column[] {
  return columns.map((c) => ({ name: c.name, type: known(columnTypes[c.type], "column type"), scale: c.scale }));
}

export function shapeInfoOut(info: WireShapeInfo): ShapeInfo {
  return {
    name: info.name,
    version: toNumber(info.version),
    description: info.description,
    params: info.params.map((p) => ({ name: p.name, type: known(paramTypes[p.type], "parameter type") })),
    columns: columnsOut(info.columns),
    kept: info.kept,
    text: info.text,
    attributes: info.attributes,
    registeredAt: toNumber(info.registeredAt),
    cost: {
      kept: info.cost?.kept ?? false,
      dependsOn: info.cost?.dependsOn ?? [],
      reads: info.cost?.reads ?? [],
      answers: info.cost?.answers === undefined ? undefined : toNumber(info.cost.answers),
      answersUnbounded: info.cost?.answersUnbounded ?? "",
      bytesPerAnswer: toNumber(info.cost?.bytesPerAnswer ?? 0n),
      fanOut: info.cost?.fanOut === undefined ? undefined : toNumber(info.cost.fanOut),
      productsRead: toNumber(info.cost?.productsRead ?? 0n),
      warnings: info.cost?.warnings ?? [],
    },
    method: info.method,
    builtIn: info.builtIn,
    answer: info.answer,
    problems: info.problems.map(problemOut),
  };
}

/** @internal */
export function problemOut(p: {
  message: string;
  line: number;
  column: number;
  endLine: number;
  endColumn: number;
  why: string;
  instead: string;
}): ShapeProblem {
  return {
    message: p.message,
    line: p.line,
    column: p.column,
    endLine: p.endLine,
    endColumn: p.endColumn,
    why: p.why,
    instead: p.instead,
  };
}

export function argsIn(params: Record<string, Arg>): { [name: string]: MessageInitShape<typeof ValueSchema> } {
  const out: { [name: string]: MessageInitShape<typeof ValueSchema> } = {};
  for (const [name, arg] of Object.entries(params)) {
    out[name] = { kind: argIn(arg) };
  }
  return out;
}

function argIn(arg: Arg): MessageInitShape<typeof ValueSchema>["kind"] {
  if (typeof arg === "string") return { case: "text", value: arg };
  if (typeof arg === "boolean") return { case: "boolean", value: arg };
  if (typeof arg === "bigint") return { case: "integer", value: arg };
  if (typeof arg === "number") {
    if (!Number.isSafeInteger(arg)) throw new Error(`commerce-db: ${arg} is not a whole number`);
    return { case: "integer", value: BigInt(arg) };
  }
  if (Array.isArray(arg)) return { case: "textList", value: { values: arg } };
  return { case: "filters", value: { filters: filtersIn(arg.filters) } };
}

export function cellOut(cell: WireCell): Cell {
  const value = cell.value;
  switch (value.case) {
    case undefined:
      return undefined;
    case "text":
      return value.value;
    case "textList":
      return value.value.values;
    case "decimal":
      return { units: value.value.units, scale: value.value.scale };
    case "boolean":
      return value.value;
    case "money":
      return priceOut(value.value);
  }
}

/** A decimal written with its places: `{ units: 75n, scale: 2 }` is "0.75". */
export function decimalText({ units, scale }: Decimal): string {
  const negative = units < 0n;
  const digits = (negative ? -units : units).toString().padStart(scale + 1, "0");
  const whole = digits.slice(0, digits.length - scale);
  const fraction = scale > 0 ? `.${digits.slice(digits.length - scale)}` : "";
  return `${negative ? "-" : ""}${whole}${fraction}`;
}
