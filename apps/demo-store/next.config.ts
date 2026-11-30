import path from "node:path";
import type { NextConfig } from "next";

const root = path.join(import.meta.dirname, "../..");

const config: NextConfig = {
  // The SDK is linked from ../../sdk/ts: let Next see outside the app.
  outputFileTracingRoot: root,
  turbopack: { root },
  // The SDK speaks gRPC over Node's http2: keep it out of the bundle.
  serverExternalPackages: ["@commerce-db/sdk"],
};

export default config;
