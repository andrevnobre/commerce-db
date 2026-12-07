// The inspection API, for operator tools: kept apart from Store so that a
// storefront that only reads shapes never sees it.

import { Code, createClient, type Client } from "@connectrpc/connect";

import { CommerceDbError } from "./errors.ts";
import { attributesOut, priceOut, toNumber } from "./convert.ts";
import {
  AttributeKind as WireAttributeKind,
  Inspection,
  RecordKind as WireKind,
  Status as WireStatus,
  type GetRecordResponse,
  type Latency as WireLatency,
  type TenantUsage as WireTenantUsage,
  type Tag as WireTag,
} from "./gen/commerce/v1/commerce_pb.js";
import type { AttributeKind, Attributes, Price, Status } from "./types.ts";
import type { Conn } from "./client.ts";
import { Version } from "./version.ts";

/** The kinds of record an operator can list. */
export type RecordKind = "product" | "category" | "attribute";

/** A part of a tenant's data that answers depend on and writes change. */
export interface Tag {
  kind:
    | "product"
    | "productCard"
    | "related"
    | "category"
    | "categoryMembers"
    | "attribute"
    | "shape";
  /** The external id, or the attribute's or registered shape's name. */
  id: string;
}

/** One record in a listing. */
export interface RecordSummary {
  id: string;
  /** A product's title, a category's name, an attribute's kind. */
  label: string;
  /** A product's status and variants, a category's parent. */
  detail: string;
}

/** One stored key of a record, decoded. */
export interface RawEntry {
  /** As a tuple, such as `(t7, Product, 1, Variant, 2, Price)`. */
  key: string;
  /** The stored value; empty for index entries that are all key. */
  value: string;
  size: number;
}

/** A product as the catalog holds it: drafts included, with stock and ranks. */
export interface ProductRecord {
  id: string;
  status: Status;
  title: string;
  description: string;
  attributes: Attributes;
  variants: { sku: string; attributes: Attributes; price?: Price; stock: number; available: boolean }[];
  /** The categories it is directly in. */
  categories: { category: string; rank: number }[];
  /** The products its related block shows, in order. */
  related: string[];
}

/** A category as the catalog holds it. */
export interface CategoryRecord {
  id: string;
  name: string;
  slug: string;
  parent?: string;
  rank: number;
  depth: number;
}

/** An attribute as the catalog holds it. */
export interface AttributeRecord {
  name: string;
  kind: AttributeKind;
  /** For enums and enum sets, in the order they were added. */
  values: string[];
}

/** A record: its stored keys, and the record itself for admin views. */
export interface RecordDetail {
  entries: RawEntry[];
  product?: ProductRecord;
  category?: CategoryRecord;
  attribute?: AttributeRecord;
}

/** What an answer is made from. */
export interface Explanation {
  /** Kept by the engine; if not, computed to explain it and not kept. */
  kept: boolean;
  version: Version;
  /** A write that changes one of these drops the answer. */
  tags: Tag[];
}

/** One write's closure. */
export interface Closure {
  version: Version;
  changed: Tag[];
  /** Kept answers it dropped. */
  dropped: number;
  /** Time spent dropping them, in milliseconds. */
  tookMs: number;
  at: Date;
}

/**
 * A distribution of durations since the server started, within 12.5%.
 * Buckets only grow: subtract two readings bucket by bucket for what
 * happened between them.
 */
export interface Latency {
  count: number;
  p50Ms: number;
  p90Ms: number;
  p99Ms: number;
  p999Ms: number;
  maxMs: number;
  /** The buckets holding a sample, smallest first. */
  buckets: { leMs: number; count: number }[];
}

/** What the engine has done, and one tenant's share. */
export interface EngineStats {
  hits: number;
  misses: number;
  coalesced: number;
  stored: number;
  stale: number;
  evicted: number;
  invalidated: number;
  closures: number;
  largestClosure: number;
  closureMs: number;
  cleared: number;
  /** Reads of shapes never kept (facet counts, search): computed each time. */
  computed: number;
  /** The server's config version: how many changes to tenants it has made. */
  configVersion: number;
  /** Bytes every tenant's kept answers take, and the server's cap on them. */
  answerBytes: number;
  answerBytesCap: number;
  /** Answers pushed out to stay under that cap. */
  capped: number;
  tenant?: {
    kept: number;
    budget: number;
    /** Bytes its kept answers take, and the most they may. */
    keptBytes: number;
    budgetBytes: number;
    remembered: number;
    /**
     * How long its writes took to be visible to every read, from when the
     * server received each `apply` to its ack. Absent before its first
     * write; imports are not counted.
     */
    writeToVisible?: Latency;
    /** What it uses of its quotas. */
    usage: TenantUsage;
  };
}

/** What a tenant uses of its quotas. */
export interface TenantUsage {
  /** About how many bytes its data takes, older versions not yet compacted included; at most a second old. */
  storedBytes: number;
  /** Its quotas in effect; left out: no limit. */
  maxStoredBytes?: number;
  maxWriteRate?: number;
  /** Operations it may write at once now; negative while it pays back a large request. */
  writeTokens: number;
  /** Since the server started. */
  refusedForRate: number;
  refusedForBytes: number;
  importWaitedMs: number;
}

/** The answer to explain. */
export type Shape =
  | { getProduct: string }
  | { listCategoryPage: { category: string; page?: number; size?: number } }
  | { relatedBlock: { product: string; limit?: number } };

const kinds: Record<RecordKind, WireKind> = {
  product: WireKind.PRODUCT,
  category: WireKind.CATEGORY,
  attribute: WireKind.ATTRIBUTE,
};

function tagOut(tag: WireTag): Tag {
  const kind = tag.kind;
  if (kind.case === undefined) throw new Error("a tag with no kind");
  return { kind: kind.case, id: kind.value };
}

const ms = (nanos: bigint): number => Number(nanos) / 1e6;

const statuses: Partial<Record<WireStatus, Status>> = {
  [WireStatus.DRAFT]: "draft",
  [WireStatus.ACTIVE]: "active",
  [WireStatus.ARCHIVED]: "archived",
};

/** @internal An attribute's definition from the wire. */
export function attributeRecordOut(a: { name: string; kind: WireAttributeKind; scale: number; values: string[] }): AttributeRecord {
  const kind: AttributeKind =
    a.kind === WireAttributeKind.INTEGER
      ? { integer: { scale: a.scale } }
      : a.kind === WireAttributeKind.ENUM_SET
        ? "enumSet"
        : a.kind === WireAttributeKind.BOOL
          ? "bool"
          : a.kind === WireAttributeKind.TEXT
            ? "text"
            : "enum";
  return { name: a.name, kind, values: a.values };
}

function recordOut(record: GetRecordResponse["record"]): Omit<RecordDetail, "entries"> {
  switch (record.case) {
    case "product": {
      const p = record.value;
      return {
        product: {
          id: p.id,
          status: statuses[p.status] ?? "draft",
          title: p.title,
          description: p.description,
          attributes: attributesOut(p.attributes),
          variants: p.variants.map((v) => ({
            sku: v.sku,
            attributes: attributesOut(v.attributes),
            ...(v.price && { price: priceOut(v.price) }),
            stock: toNumber(v.stock),
            available: v.available,
          })),
          categories: p.categories.map((m) => ({ category: m.category, rank: toNumber(m.rank) })),
          related: p.related,
        },
      };
    }
    case "category": {
      const c = record.value;
      return {
        category: {
          id: c.id,
          name: c.name,
          slug: c.slug,
          ...(c.parent !== undefined && { parent: c.parent }),
          rank: toNumber(c.rank),
          depth: c.depth,
        },
      };
    }
    case "attribute":
      return { attribute: attributeRecordOut(record.value) };
    default:
      return {};
  }
}

/**
 * Read-only answers for operators: tenants, records, a record's stored
 * keys, what an answer is made from, recent closures and statistics.
 * Every call is logged by the server.
 */
export class Inspector {
  readonly #conn: Conn;
  readonly #client: Client<typeof Inspection>;

  /** @internal */
  constructor(conn: Conn, client: Client<typeof Inspection>) {
    this.#conn = conn;
    this.#client = client;
  }

  /** Every tenant's name. */
  async listTenants(): Promise<string[]> {
    const response = await this.#conn.retry(() => this.#client.listTenants({}));
    return response.names;
  }

  /** A page of a tenant's records of one kind, by id; pass `next` as `after` for the next page. */
  async listRecords(
    tenant: string,
    kind: RecordKind,
    { after = "", limit = 50 }: { after?: string; limit?: number } = {},
  ): Promise<{ records: RecordSummary[]; next?: string }> {
    const response = await this.#conn.retry(() =>
      this.#client.listRecords({ tenant, kind: kinds[kind], after, limit }),
    );
    return {
      records: response.records.map(({ id, label, detail }) => ({ id, label, detail })),
      ...(response.next && { next: response.next }),
    };
  }

  /**
   * One record as the catalog holds it — drafts included — with every one of
   * its stored keys, in key order; undefined if it does not exist.
   */
  async getRecord(tenant: string, kind: RecordKind, id: string): Promise<RecordDetail | undefined> {
    try {
      const response = await this.#conn.retry(() => this.#client.getRecord({ tenant, kind: kinds[kind], id }));
      return {
        entries: response.entries.map((e) => ({ key: e.key, value: e.value, size: e.valueSize })),
        ...recordOut(response.record),
      };
    } catch (error) {
      if (error instanceof CommerceDbError && error.code === Code.NotFound) return undefined;
      throw error;
    }
  }

  /** What an answer depends on. */
  async explain(tenant: string, shape: Shape): Promise<Explanation> {
    const asked =
      "getProduct" in shape
        ? { case: "getProduct" as const, value: { product: shape.getProduct } }
        : "listCategoryPage" in shape
          ? {
              case: "listCategoryPage" as const,
              value: {
                category: shape.listCategoryPage.category,
                page: shape.listCategoryPage.page ?? 0,
                size: shape.listCategoryPage.size ?? 24,
              },
            }
          : {
              case: "relatedBlock" as const,
              value: { product: shape.relatedBlock.product, limit: shape.relatedBlock.limit ?? 4 },
            };
    const response = await this.#conn.retry(() => this.#client.explainAnswer({ tenant, shape: asked }));
    return { kept: response.kept, version: new Version(response.version), tags: response.tags.map(tagOut) };
  }

  /** The latest writes' closures, newest first. */
  async recentClosures(tenant: string, limit = 20): Promise<Closure[]> {
    const response = await this.#conn.retry(() => this.#client.recentClosures({ tenant, limit }));
    return response.closures.map((c) => ({
      version: new Version(c.version),
      changed: c.changed.map(tagOut),
      dropped: toNumber(c.dropped),
      tookMs: ms(c.tookNs),
      at: new Date(Number(c.atUnixMs)),
    }));
  }

  /** What the engine has done, with `tenant`'s share if given. */
  async stats(tenant = ""): Promise<EngineStats> {
    const s = await this.#conn.retry(() => this.#client.getStats({ tenant }));
    return {
      hits: toNumber(s.hits),
      misses: toNumber(s.misses),
      coalesced: toNumber(s.coalesced),
      stored: toNumber(s.stored),
      stale: toNumber(s.stale),
      evicted: toNumber(s.evicted),
      invalidated: toNumber(s.invalidated),
      closures: toNumber(s.closures),
      largestClosure: toNumber(s.largestClosure),
      closureMs: ms(s.closureNs),
      cleared: toNumber(s.cleared),
      computed: toNumber(s.computed),
      configVersion: toNumber(s.configVersion),
      answerBytes: toNumber(s.answerBytes),
      answerBytesCap: toNumber(s.answerBytesCap),
      capped: toNumber(s.capped),
      ...(s.tenant && {
        tenant: {
          kept: toNumber(s.tenant.kept),
          budget: toNumber(s.tenant.budget),
          keptBytes: toNumber(s.tenant.keptBytes),
          budgetBytes: toNumber(s.tenant.budgetBytes),
          remembered: toNumber(s.tenant.remembered),
          ...(s.tenant.writeToVisible && {
            writeToVisible: latency(s.tenant.writeToVisible),
          }),
          usage: usageOut(s.tenant.usage),
        },
      }),
    };
  }
}

function latency(l: WireLatency): Latency {
  return {
    count: toNumber(l.count),
    p50Ms: ms(l.p50Ns),
    p90Ms: ms(l.p90Ns),
    p99Ms: ms(l.p99Ns),
    p999Ms: ms(l.p999Ns),
    maxMs: ms(l.maxNs),
    buckets: l.buckets.map((b) => ({ leMs: ms(b.leNs), count: toNumber(b.count) })),
  };
}

function usageOut(u: WireTenantUsage | undefined): TenantUsage {
  return {
    storedBytes: toNumber(u?.storedBytes ?? 0n),
    ...(u?.maxStoredBytes !== undefined && { maxStoredBytes: toNumber(u.maxStoredBytes) }),
    ...(u?.maxWriteRate !== undefined && { maxWriteRate: toNumber(u.maxWriteRate) }),
    writeTokens: toNumber(u?.writeTokens ?? 0n),
    refusedForRate: toNumber(u?.refusedForRate ?? 0n),
    refusedForBytes: toNumber(u?.refusedForBytes ?? 0n),
    importWaitedMs: toNumber(u?.importWaitedMs ?? 0n),
  };
}
