// The inspection API, for operator tools: kept apart from Store so that a
// storefront that only reads shapes never sees it.

import { Code, createClient, type Client } from "@connectrpc/connect";

import { CommerceDbError } from "./errors.ts";
import { toNumber } from "./convert.ts";
import {
  Inspection,
  RecordKind as WireKind,
  type Tag as WireTag,
} from "./gen/commerce/v1/commerce_pb.js";
import type { Conn } from "./client.ts";
import { Version } from "./version.ts";

/** The kinds of record an operator can list. */
export type RecordKind = "product" | "category" | "attribute";

/** A part of a tenant's data that answers depend on and writes change. */
export interface Tag {
  kind: "product" | "productCard" | "related" | "category" | "categoryMembers" | "attribute";
  /** The external id, or the attribute's name. */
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
  tenant?: { kept: number; budget: number; remembered: number };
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

  /** Every stored key of one record, in key order; undefined if it does not exist. */
  async getRecord(tenant: string, kind: RecordKind, id: string): Promise<RawEntry[] | undefined> {
    try {
      const response = await this.#conn.retry(() => this.#client.getRecord({ tenant, kind: kinds[kind], id }));
      return response.entries.map((e) => ({ key: e.key, value: e.value, size: e.valueSize }));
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
      ...(s.tenant && {
        tenant: {
          kept: toNumber(s.tenant.kept),
          budget: toNumber(s.tenant.budget),
          remembered: toNumber(s.tenant.remembered),
        },
      }),
    };
  }
}
