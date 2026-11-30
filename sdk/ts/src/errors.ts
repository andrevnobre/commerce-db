import { Code, ConnectError } from "@connectrpc/connect";
import { ErrorDetailSchema } from "./gen/commerce/v1/commerce_pb.js";
import { toNumber } from "./convert.ts";

export { Code };

/** What an oversell found. */
export interface InsufficientStock {
  sku: string;
  /** The stock before the refused decrease. */
  stock: number;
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

  constructor(code: Code, message: string, opIndex?: number, insufficientStock?: InsufficientStock) {
    super(`commerce-db: ${Code[code]}: ${message}`);
    this.name = "CommerceDbError";
    this.code = code;
    this.opIndex = opIndex;
    this.insufficientStock = insufficientStock;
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
  return new CommerceDbError(
    error.code,
    error.rawMessage,
    detail?.opIndex,
    stock && { sku: stock.sku, stock: toNumber(stock.stock) },
  );
}
