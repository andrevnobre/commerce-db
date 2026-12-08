/**
 * The TypeScript client for commerce-db.
 *
 * ```ts
 * import { brl, connect } from "@commerce-db/sdk";
 *
 * const conn = connect("127.0.0.1:50051", { token: process.env.COMMERCEDB_TOKEN });
 * const store = conn.store("loja-demo");
 * await store.setPrice("CB-M", brl(4990));
 * const page = await store.getProduct("camiseta-basica"); // sees the new price
 * ```
 *
 * One connection serves many stores; a Store names its tenant once.
 * Writes are atomic requests of operations (`store.apply(key, ...ops)`)
 * with one-line shortcuts; a write without a key gets one, which the SDK's
 * own retries on UNAVAILABLE resend, so it applies at most once. Reads see
 * the Store's own writes by default. Failures are `CommerceDbError`s with
 * the gRPC code, the failed operation and an oversell's stock.
 *
 * What the SDK adds over the generated code, and why, is in
 * `docs/design.md` §14, *Client libraries*.
 *
 * @module
 */

export {
  connect,
  Conn,
  DEFAULT_CHUNK_SIZE,
  Store,
  type Ack,
  type ConnectOptions,
  type ImportOptions,
  type ImportResult,
  type ReadOptions,
  type Tenant,
  type TenantSettings,
} from "./client.ts";
export { Code, CommerceDbError, type InsufficientStock, type QuotaExceeded } from "./errors.ts";
export {
  Inspector,
  type AttributeRecord,
  type CategoryRecord,
  type Closure,
  type EngineStats,
  type Latency,
  type TenantUsage,
  type Explanation,
  type ProductRecord,
  type RawEntry,
  type RecordDetail,
  type RecordKind,
  type RecordSummary,
  type Shape,
  type Tag,
} from "./inspector.ts";
export { op, type Op } from "./ops.ts";
export {
  decimalText,
  type Arg,
  type Cell,
  type Column,
  type Decimal,
  type ParamTypeName,
  type Rows,
  type ShapeCost,
  type ShapeInfo,
  type ShapeProblem,
} from "./shapes.ts";
export { Version } from "./version.ts";
export * from "./types.ts";
