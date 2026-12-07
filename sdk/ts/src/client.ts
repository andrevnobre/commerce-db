import { randomBytes } from "node:crypto";

import { create } from "@bufbuild/protobuf";
import { Code, ConnectError, createClient, type Client, type Interceptor, type Transport } from "@connectrpc/connect";
import { createGrpcTransport, Http2SessionManager } from "@connectrpc/connect-node";

import {
  cardOut,
  countsOut,
  facetsIn,
  filtersIn,
  pageOut,
  resultsOut,
  searchPageOut,
  sortIn,
  toNumber,
  viewOut,
} from "./convert.ts";
import { convert } from "./errors.ts";
import { attributeRecordOut, type AttributeRecord } from "./inspector.ts";
import { argsIn, cellOut, columnsOut, shapeInfoOut, type Arg, type Rows, type ShapeInfo } from "./shapes.ts";
import {
  Admin,
  ApplyRequestSchema,
  ImportMode as WireImportMode,
  ImportRequestSchema,
  Inspection,
  Shapes,
  Storefront,
  TenantStatus,
  type TenantInfo,
  Writes,
} from "./gen/commerce/v1/commerce_pb.js";
import { Inspector } from "./inspector.ts";
import type { Op } from "./ops.ts";
import type {
  CategoryPage,
  FacetCountsResult,
  FacetQuery,
  Price,
  ProductCard,
  ProductInput,
  ProductView,
  Result,
  SearchPage,
  SearchQuery,
} from "./types.ts";
import { op } from "./ops.ts";
import { Version } from "./version.ts";

/** A tenant's limits. One left out takes the server's default. */
export interface TenantSettings {
  /** Most answers the tenant may keep in memory, up to 1,000,000. */
  maxAnswers?: number;
  /** Most bytes its kept answers may take, up to 2^40. Answers are kept while both limits allow. */
  maxAnswerBytes?: number;
  /**
   * Its write quota, in operations a second (1 to 1,000,000): an `apply`
   * over it fails with `ResourceExhausted`, an import waits. Left out: no
   * limit.
   */
  maxWriteRate?: number;
  /**
   * Its storage quota in bytes (1 to 2^50): at or over it, writes that may
   * add data fail with `ResourceExhausted`. Left out: no limit.
   */
  maxStoredBytes?: number;
}

/** A tenant as the server holds it. */
export interface Tenant {
  name: string;
  /** A suspended tenant's storefront and write calls fail with `FailedPrecondition`; its data is kept. */
  suspended: boolean;
  /** As given. */
  settings: TenantSettings;
  /** With the server's defaults filled in. */
  inEffect: TenantSettings;
  /** The config version of its last change. */
  changedAt: number;
  /** The server's config version when it answered. */
  configVersion: number;
}

/** How to connect. */
export interface ConnectOptions {
  /** Attempts per call in all, at least 1. Default 3. */
  attempts?: number;
  /** The wait before the first retry, doubling after each. Default 25 ms. */
  backoffMs?: number;
  /** A transport to use instead of one made for the address. */
  transport?: Transport;
  /**
   * The credential sent with every call, as `authorization: Bearer
   * <token>`. Every call needs one: the server answers `Unauthenticated`
   * without it. Ignored with `transport`, which carries its own.
   */
  token?: string;
}

/**
 * Connects to the server at `address`, such as "127.0.0.1:50051" or
 * "http://127.0.0.1:50051". The connection is made on the first call.
 */
export function connect(address: string, options: ConnectOptions = {}): Conn {
  const baseUrl = /^https?:\/\//.test(address) ? address : `http://${address}`;
  let sessions: Http2SessionManager | undefined;
  let transport = options.transport;
  if (!transport) {
    sessions = new Http2SessionManager(baseUrl);
    const token = options.token;
    const interceptors: Interceptor[] = token
      ? [(next) => (request) => {
          request.header.set("authorization", `Bearer ${token}`);
          return next(request);
        }]
      : [];
    transport = createGrpcTransport({ baseUrl, sessionManager: sessions, interceptors });
  }
  return new Conn(transport, sessions, Math.max(options.attempts ?? 3, 1), options.backoffMs ?? 25);
}

/** A connection to a commerce-db server, shared by every Store made from it. */
export class Conn {
  readonly #sessions: Http2SessionManager | undefined;
  /** @internal */
  readonly storefront: Client<typeof Storefront>;
  /** @internal */
  readonly writes: Client<typeof Writes>;
  readonly #admin: Client<typeof Admin>;
  readonly #shapes: Client<typeof Shapes>;
  readonly #attempts: number;
  readonly #backoffMs: number;
  readonly #transport: Transport;

  /** @internal */
  constructor(transport: Transport, sessions: Http2SessionManager | undefined, attempts: number, backoffMs: number) {
    this.#transport = transport;
    this.#sessions = sessions;
    this.storefront = createClient(Storefront, transport);
    this.writes = createClient(Writes, transport);
    this.#admin = createClient(Admin, transport);
    this.#shapes = createClient(Shapes, transport);
    this.#attempts = attempts;
    this.#backoffMs = backoffMs;
  }

  /**
   * The store named `tenant` on this connection. Cheap: make one per
   * tenant, or one per user session for read-your-writes per session.
   */
  store(tenant: string, options: { readYourWrites?: boolean } = {}): Store {
    return new Store(this, tenant, options.readYourWrites ?? true);
  }

  /** The inspection API, for operator tools; storefronts do not need it. */
  inspector(): Inspector {
    return new Inspector(this, createClient(Inspection, this.#transport));
  }

  /**
   * Every shape a tenant can be asked: the built-in ones first, then those
   * registered for it, by name, each with the method that calls it. Needs
   * the read role.
   */
  async listShapes(tenant: string): Promise<ShapeInfo[]> {
    const response = await this.retry(() => this.#shapes.listShapes({ tenant }));
    return response.shapes.map(shapeInfoOut);
  }

  /**
   * A tenant's attributes, by name: their types, and every value of an
   * enum. What a filter, a facet or a shape may name. Needs the read role.
   */
  async getSchema(tenant: string): Promise<AttributeRecord[]> {
    const response = await this.retry(() => this.#shapes.getSchema({ tenant }));
    return response.attributes.map(attributeRecordOut);
  }

  /**
   * Checks a DEFINE SHAPE statement for a tenant, writing nothing: what
   * registering it would make, or a CommerceDbError whose `shapeProblems`
   * say why it would be refused. Needs the validate role.
   */
  async validateShape(tenant: string, text: string): Promise<ShapeInfo> {
    return shapeInfoOut(await this.retry(() => this.#shapes.validateShape({ tenant, text })));
  }

  /**
   * Registers a shape for a tenant, replacing one of the same name; its
   * earlier version's kept answers are dropped. Needs the register role.
   */
  async registerShape(tenant: string, text: string): Promise<ShapeInfo> {
    return shapeInfoOut(await this.retry(() => this.#shapes.registerShape({ tenant, text })));
  }

  /** Drops a tenant's shape and its kept answers; NotFound if there is none. Needs the register role. */
  async dropShape(tenant: string, name: string): Promise<void> {
    await this.retry(() => this.#shapes.dropShape({ tenant, name }));
  }

  /** Creates a store. Not retried: a retry after a lost reply would find the name taken. */
  async createTenant(name: string): Promise<void> {
    try {
      await this.#admin.createTenant({ name });
    } catch (error) {
      throw convert(error);
    }
  }

  /** A tenant's status and settings. */
  async getTenant(name: string): Promise<Tenant> {
    return this.#tenant(() => this.#admin.getTenant({ name }));
  }

  /**
   * Replaces every setting of a tenant: one left out goes back to the
   * server's default. Applies at once. Sending the settings a tenant
   * already has changes nothing, so it is retried like a read.
   */
  async setTenantSettings(name: string, settings: TenantSettings): Promise<Tenant> {
    const big = (n: number | undefined) => (n === undefined ? undefined : BigInt(n));
    const wire = {
      maxAnswers: big(settings.maxAnswers),
      maxAnswerBytes: big(settings.maxAnswerBytes),
      maxWriteRate: big(settings.maxWriteRate),
      maxStoredBytes: big(settings.maxStoredBytes),
    };
    return this.#tenant(() => this.#admin.setTenantSettings({ name, settings: wire }));
  }

  /** Refuses a tenant's storefront and write calls, keeping its data, until `resumeTenant`. */
  async suspendTenant(name: string): Promise<Tenant> {
    return this.#tenant(() => this.#admin.setTenantStatus({ name, status: TenantStatus.SUSPENDED }));
  }

  /** Serves a suspended tenant again. */
  async resumeTenant(name: string): Promise<Tenant> {
    return this.#tenant(() => this.#admin.setTenantStatus({ name, status: TenantStatus.ACTIVE }));
  }

  /** Runs an Admin call that answers a tenant: each is safe to repeat. */
  async #tenant(call: () => Promise<TenantInfo>): Promise<Tenant> {
    let info: TenantInfo;
    try {
      info = await this.retry(call);
    } catch (error) {
      throw convert(error);
    }
    const settings = (s: TenantInfo["settings"]): TenantSettings => ({
      ...(s?.maxAnswers !== undefined && { maxAnswers: toNumber(s.maxAnswers) }),
      ...(s?.maxAnswerBytes !== undefined && { maxAnswerBytes: toNumber(s.maxAnswerBytes) }),
      ...(s?.maxWriteRate !== undefined && { maxWriteRate: toNumber(s.maxWriteRate) }),
      ...(s?.maxStoredBytes !== undefined && { maxStoredBytes: toNumber(s.maxStoredBytes) }),
    });
    return {
      name: info.name,
      suspended: info.status === TenantStatus.SUSPENDED,
      settings: settings(info.settings),
      inEffect: settings(info.inEffect),
      changedAt: toNumber(info.changedAt),
      configVersion: toNumber(info.configVersion),
    };
  }

  /** Closes the connection, unless it came from `options.transport`. */
  close(): void {
    this.#sessions?.abort();
  }

  /**
   * Runs `call` until it succeeds, fails with anything but UNAVAILABLE,
   * runs out of attempts, or `signal` aborts. Callers make sure a repeated
   * call is safe: reads are, and writes resend the same idempotency key.
   *
   * @internal
   */
  async retry<T>(call: () => Promise<T>): Promise<T> {
    let delay = this.#backoffMs;
    for (let attempt = 1; ; attempt++) {
      try {
        return await call();
      } catch (error) {
        const retry =
          error instanceof ConnectError && error.code === Code.Unavailable && attempt < this.#attempts;
        if (!retry) throw convert(error);
      }
      await new Promise((resolve) => setTimeout(resolve, delay));
      delay *= 2;
    }
  }
}

/** How many operations an import sends per chunk unless told otherwise. */
export const DEFAULT_CHUNK_SIZE = 100;

/** Options for an import. */
export interface ImportOptions {
  /**
   * What the import does with the products it does not mention: `"merge"`
   * (default) keeps them; `"replace"` deletes them when it finishes. The SDK
   * sends how many distinct products it upserted, and the server deletes
   * nothing unless it saw exactly that many, so an import cut short deletes
   * nothing.
   */
  mode?: "merge" | "replace";
  /**
   * Operations per chunk, 1 to 1000. Each chunk is one batch on the server:
   * bigger chunks import faster, and a storefront write may wait behind
   * one chunk's sync. Default `DEFAULT_CHUNK_SIZE`.
   */
  chunkSize?: number;
}

/** What a finished import did. */
export interface ImportResult {
  chunks: number;
  /** Distinct products upserted; counted for a replace only. */
  products: number;
  /** Products a replace deleted. */
  deleted: number;
  /** Reads at this version or later see everything the import did. */
  version: Version;
}

/** Options for one read. */
export interface ReadOptions {
  /** See every write up to this version, such as one from another process. */
  atLeast?: Version;
}

/** What an applied request returns. */
export interface Ack {
  /** Reads at this version or later see the request. */
  version: Version;
  /** The key had already been applied: nothing was applied this time. */
  replayed: boolean;
  /** One per operation, in order. */
  results: Result[];
}

/**
 * One tenant on a connection. It remembers the newest version it has
 * seen, from writes and reads alike, and by default asks every read to be
 * at least that fresh, so a read after a write through the same Store sees
 * the write.
 */
export class Store {
  readonly #conn: Conn;
  readonly tenant: string;
  readonly #readYourWrites: boolean;
  #seen: Version = Version.none;

  /** @internal */
  constructor(conn: Conn, tenant: string, readYourWrites: boolean) {
    this.#conn = conn;
    this.tenant = tenant;
    this.#readYourWrites = readYourWrites;
  }

  /** The newest version this Store has seen. */
  get seen(): Version {
    return this.#seen;
  }

  #observe(bytes: Uint8Array): Version {
    const version = new Version(bytes);
    this.#seen = Version.newest(this.#seen, version);
    return version;
  }

  #floor(options: ReadOptions): Uint8Array {
    let floor = this.#readYourWrites ? this.#seen : Version.none;
    if (options.atLeast) floor = Version.newest(floor, options.atLeast);
    return floor.bytes;
  }

  // ---- Reads ----------------------------------------------------------------

  /** A product page; undefined when the product does not exist or is not shown. */
  async getProduct(product: string, options: ReadOptions = {}): Promise<ProductView | undefined> {
    const response = await this.#conn.retry(() =>
      this.#conn.storefront.getProduct({ tenant: this.tenant, product, atLeast: this.#floor(options) }),
    );
    this.#observe(response.version);
    return response.product && viewOut(response.product);
  }

  /** A page (from 0) of `size` (1 to 100) products directly in a category; undefined when it does not exist. */
  async listCategoryPage(
    category: string,
    { page = 0, size = 24, ...options }: ReadOptions & { page?: number; size?: number } = {},
  ): Promise<CategoryPage | undefined> {
    const response = await this.#conn.retry(() =>
      this.#conn.storefront.listCategoryPage({
        tenant: this.tenant,
        category,
        page,
        size,
        atLeast: this.#floor(options),
      }),
    );
    this.#observe(response.version);
    return response.page && pageOut(response.page);
  }

  /**
   * How many products of a category and its subcategories carry each value
   * of each facet, under the filters; undefined when the category does not
   * exist.
   */
  async facetCounts(query: FacetQuery, options: ReadOptions = {}): Promise<FacetCountsResult | undefined> {
    const filters = filtersIn(query.filters);
    const facets = facetsIn(query.facets);
    const response = await this.#conn.retry(() =>
      this.#conn.storefront.facetCounts({
        tenant: this.tenant,
        category: query.category,
        filters,
        facets,
        onlyPurchasable: query.onlyPurchasable ?? false,
        atLeast: this.#floor(options),
      }),
    );
    this.#observe(response.version);
    return response.result && countsOut(response.result);
  }

  /**
   * The products whose text has every word typed, narrowed by the filters,
   * in order, a page at a time, with facet counts over the result;
   * undefined when the query names a category that does not exist.
   */
  async search(query: SearchQuery, options: ReadOptions = {}): Promise<SearchPage | undefined> {
    const filters = filtersIn(query.filters);
    const facets = facetsIn(query.facets);
    const response = await this.#conn.retry(() =>
      this.#conn.storefront.searchProducts({
        tenant: this.tenant,
        text: query.text ?? "",
        category: query.category,
        filters,
        facets,
        onlyPurchasable: query.onlyPurchasable ?? false,
        sort: sortIn(query.sort),
        page: query.page ?? 0,
        size: query.size ?? 24,
        atLeast: this.#floor(options),
      }),
    );
    this.#observe(response.version);
    return response.page && searchPageOut(response.page);
  }

  /**
   * The first `limit` (1 to 100) products a product's related block shows;
   * undefined when the product is not shown.
   */
  async relatedBlock(
    product: string,
    { limit = 4, ...options }: ReadOptions & { limit?: number } = {},
  ): Promise<ProductCard[] | undefined> {
    const response = await this.#conn.retry(() =>
      this.#conn.storefront.relatedBlock({ tenant: this.tenant, product, limit, atLeast: this.#floor(options) }),
    );
    this.#observe(response.version);
    return response.related?.products.map(cardOut);
  }

  /**
   * Answers a registered shape with `params`, one per parameter, by name.
   * A missing, unknown or mistyped value fails with InvalidArgument naming
   * the parameter; a shape the tenant hasn't registered with NotFound.
   */
  async call(shape: string, params: Record<string, Arg> = {}, options: ReadOptions = {}): Promise<Rows> {
    const response = await this.#conn.retry(() =>
      this.#conn.storefront.call({ tenant: this.tenant, shape, params: argsIn(params), atLeast: this.#floor(options) }),
    );
    this.#observe(response.version);
    return {
      found: response.found,
      columns: columnsOut(response.columns),
      rows: response.rows.map((row) => row.cells.map(cellOut)),
      hasNext: response.hasNext,
      shapeVersion: toNumber(response.shapeVersion),
    };
  }

  // ---- Writes ---------------------------------------------------------------

  /**
   * Applies `ops` as one request: all or none, in order, each seeing what
   * the earlier ones wrote. `key` identifies the change for retries — an
   * order id, say — and the SDK's own retries resend it unchanged; without
   * one, a random key protects against those retries but not the caller's.
   */
  async apply(key: string | undefined, ...ops: Op[]): Promise<Ack> {
    const request = create(ApplyRequestSchema, {
      tenant: this.tenant,
      idempotencyKey: key || newKey(),
      ops: ops.map((o) => o.wire),
    });
    const ack = await this.#conn.retry(() => this.#conn.writes.apply(request));
    return { version: this.#observe(ack.version), replayed: ack.replayed, results: resultsOut(ack) };
  }

  /**
   * Loads `ops` as one import named `id`: a stream of chunks, each applied
   * atomically at bulk priority, so that the server slows the import down
   * before storefront writes when it falls behind. Every chunk is
   * acknowledged once it is durable and the answers it changed are dropped.
   *
   * If the stream breaks, the import is sent again from the start: each
   * chunk's idempotency key is the import's id and its number, so the
   * chunks already applied are replayed for free. Use a new id for a new
   * import — tomorrow's re-sync — and the same id to retry this one.
   */
  async import(id: string, ops: Op[], options: ImportOptions = {}): Promise<ImportResult> {
    const size = options.chunkSize ?? DEFAULT_CHUNK_SIZE;
    if (!Number.isInteger(size) || size < 1 || size > 1000) {
      throw new RangeError(`chunk size must be 1 to 1000, got ${size}`);
    }
    const replace = options.mode === "replace";
    let products: bigint | undefined;
    if (replace) {
      const distinct = new Set<string>();
      for (const o of ops) {
        if (o.wire.op?.case === "upsertProduct") distinct.add(o.wire.op.value.externalId ?? "");
      }
      products = BigInt(distinct.size);
    }
    const tenant = this.tenant;
    const requests = async function* () {
      yield create(ImportRequestSchema, {
        message: {
          case: "start",
          value: { tenant, importId: id, mode: replace ? WireImportMode.REPLACE : WireImportMode.MERGE },
        },
      });
      for (let begin = 0; begin < ops.length; begin += size) {
        const chunk = ops.slice(begin, begin + size).map((o) => o.wire);
        yield create(ImportRequestSchema, { message: { case: "chunk", value: { ops: chunk } } });
      }
      yield create(ImportRequestSchema, {
        message: { case: "finish", value: products === undefined ? {} : { products } },
      });
    };
    const done = await this.#conn.retry(async () => {
      for await (const response of this.#conn.writes.import(requests())) {
        if (response.message.case === "done") return response.message.value;
      }
      throw new ConnectError("the import ended without its result", Code.Unavailable);
    });
    return {
      chunks: Number(done.chunks),
      products: Number(done.products),
      deleted: Number(done.deleted),
      version: this.#observe(done.version),
    };
  }

  /** Sets a variant's price. */
  async setPrice(sku: string, price: Price): Promise<void> {
    await this.apply(undefined, op.setPrice(sku, price));
  }

  /** Adds `delta` to a variant's stock and returns the new stock. */
  async adjustStock(sku: string, delta: number): Promise<number> {
    const ack = await this.apply(undefined, op.adjustStock(sku, delta));
    const [result] = ack.results;
    return result?.kind === "stock" ? result.stock : Number.NaN;
  }

  /** Offers a variant for sale, or withdraws it. */
  async setAvailability(sku: string, available: boolean): Promise<void> {
    await this.apply(undefined, op.setAvailability(sku, available));
  }

  /** Creates or replaces a product. */
  async upsertProduct(product: ProductInput): Promise<void> {
    await this.apply(undefined, op.upsertProduct(product));
  }

  /** Deletes a product with its variants and edges. */
  async deleteProduct(product: string): Promise<void> {
    await this.apply(undefined, op.deleteProduct(product));
  }
}

/** A random idempotency key, 128 bits. */
function newKey(): string {
  return `sdk-${randomBytes(16).toString("hex")}`;
}
