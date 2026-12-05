// A fake server: records what the SDK sends and answers from a script.

import { createServer, type Http2Server } from "node:http2";
import type { AddressInfo } from "node:net";

import { create } from "@bufbuild/protobuf";
import { Code, ConnectError, type ConnectRouter } from "@connectrpc/connect";
import { connectNodeAdapter } from "@connectrpc/connect-node";

import {
  AckSchema,
  type ApplyRequest,
  type FacetCountsRequest,
  FacetCountsResponseSchema,
  type GetProductRequest,
  GetProductResponseSchema,
  type SearchProductsRequest,
  SearchProductsResponseSchema,
  OpResultSchema,
  Storefront,
  Writes,
} from "../src/gen/commerce/v1/commerce_pb.js";

/** A version as the server encodes it: field 1, the sequence. */
export function token(seq: number): Uint8Array {
  const bytes = [0x08];
  let n = seq;
  do {
    bytes.push((n & 0x7f) | (n > 0x7f ? 0x80 : 0));
    n >>>= 7;
  } while (n > 0);
  return new Uint8Array(bytes);
}

export class Fake {
  applies: ApplyRequest[] = [];
  reads: GetProductRequest[] = [];
  searches: SearchProductsRequest[] = [];
  counts: FacetCountsRequest[] = [];
  /** Fail this many calls with UNAVAILABLE first. */
  unavailable = 0;
  /** The versions of successive acks. */
  ackSeqs: number[] = [];
  readSeq = 0;
  /** Fail every apply with this. */
  fail: ConnectError | undefined;
  #server: Http2Server | undefined;

  routes = (router: ConnectRouter) => {
    router.service(Writes, {
      apply: (request) => {
        this.applies.push(request);
        if (this.unavailable > 0) {
          this.unavailable--;
          throw new ConnectError("try again", Code.Unavailable);
        }
        if (this.fail) throw this.fail;
        const seq = this.ackSeqs.shift() ?? 1;
        const results = request.ops.map((o) =>
          o.op.case === "adjustStock"
            ? create(OpResultSchema, { result: { case: "stock", value: 10n + o.op.value.delta } })
            : create(OpResultSchema, { result: { case: "done", value: {} } }),
        );
        return create(AckSchema, { results, version: token(seq) });
      },
    });
    router.service(Storefront, {
      getProduct: (request) => {
        this.reads.push(request);
        return create(GetProductResponseSchema, {
          product: { id: request.product, variants: [{ sku: "x", stock: 3n, price: { amountMinor: 990n, currency: "BRL" } }] },
          version: token(this.readSeq),
        });
      },
      searchProducts: (request) => {
        this.searches.push(request);
        return create(SearchProductsResponseSchema, {
          page: {
            total: 1n,
            products: [{ id: "p1", title: "Camiseta" }],
            facets: [{ counts: [{ value: { case: "price", value: { max: 4999n } }, products: 1n }] }],
          },
          version: token(this.readSeq),
        });
      },
      facetCounts: (request) => {
        this.counts.push(request);
        return create(FacetCountsResponseSchema, {
          result: { total: 2n, facets: [{ counts: [{ value: { case: "name", value: "M" }, products: 2n }] }] },
          version: token(this.readSeq),
        });
      },
    });
  };

  /** Listens on a free port; returns its address. */
  async start(): Promise<string> {
    this.#server = createServer(connectNodeAdapter({ routes: this.routes, grpc: true, connect: false, grpcWeb: false }));
    await new Promise<void>((resolve) => this.#server!.listen(0, "127.0.0.1", resolve));
    const { port } = this.#server.address() as AddressInfo;
    return `127.0.0.1:${port}`;
  }

  async stop(): Promise<void> {
    await new Promise((resolve) => this.#server?.close(resolve));
  }
}
