import { Code, ConnectError } from "@connectrpc/connect";
import { ErrorDetailSchema, Quota } from "./gen/commerce/v1/commerce_pb.js";
import { toNumber } from "./convert.ts";
import type { ShapeProblem } from "./shapes.ts";

export { Code };

/** What an oversell found. */
export interface InsufficientStock {
  sku: string;
  /** The stock before the refused decrease. */
  stock: number;
}

/** Which quota a call went over (`ResourceExhausted`). */
export interface QuotaExceeded {
  quota: "writeRate" | "storedBytes";
  /** How long to wait before sending the same call again; 0 when waiting alone will not help. */
  retryAfterMs: number;
}

/** A call the server refused or could not complete. */
export class CommerceDbError extends Error {
  /**
   * What to do next: `Code.Unavailable` is worth retrying (the SDK already
   * did); `InvalidArgument`, `NotFound`, `AlreadyExists` and
   * `FailedPrecondition` fail the same way again.
   */
  readonly code: Code;
  /** The failed operation's position in its request, if one failed. */
  readonly opIndex: number | undefined;
  /** Set when a stock decrease would have gone below zero. */
  readonly insufficientStock: InsufficientStock | undefined;
  /** Whether the call's tenant is suspended. */
  readonly tenantSuspended: boolean;
  /** Set when the tenant is over a quota. */
  readonly quotaExceeded: QuotaExceeded | undefined;
  /** Why a shape's text was refused, or why a registered shape no longer compiles. */
  readonly shapeProblems: ShapeProblem[];

  constructor(
    code: Code,
    message: string,
    opIndex?: number,
    insufficientStock?: InsufficientStock,
    tenantSuspended = false,
    quotaExceeded?: QuotaExceeded,
    shapeProblems: ShapeProblem[] = [],
  ) {
    super(`commerce-db: ${Code[code]}: ${message}`);
    this.name = "CommerceDbError";
    this.code = code;
    this.opIndex = opIndex;
    this.insufficientStock = insufficientStock;
    this.tenantSuspended = tenantSuspended;
    this.quotaExceeded = quotaExceeded;
    this.shapeProblems = shapeProblems;
  }

  /** Whether the same call may succeed later. */
  get retryable(): boolean {
    return this.code === Code.Unavailable;
  }
}

/** A failure from the transport as a CommerceDbError, with its details. */
export function convert(error: unknown): unknown {
  if (!(error instanceof ConnectError)) return error;
  const [detail] = error.findDetails(ErrorDetailSchema);
  const stock = detail?.reason.case === "insufficientStock" ? detail.reason.value : undefined;
  const quota = detail?.reason.case === "quotaExceeded" ? detail.reason.value : undefined;
  const refused = detail?.reason.case === "shapeRefused" ? detail.reason.value : undefined;
  return new CommerceDbError(
    error.code,
    error.rawMessage,
    detail?.opIndex,
    stock && { sku: stock.sku, stock: toNumber(stock.stock) },
    detail?.reason.case === "tenantSuspended",
    quota && {
      quota: quota.quota === Quota.WRITE_RATE ? "writeRate" : "storedBytes",
      retryAfterMs: toNumber(quota.retryAfterMs),
    },
    refused?.problems.map((p) => ({
      message: p.message,
      line: p.line,
      column: p.column,
      endLine: p.endLine,
      endColumn: p.endColumn,
      why: p.why,
      instead: p.instead,
    })) ?? [],
  );
}
