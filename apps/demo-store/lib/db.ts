// The app's one connection to commerce-db, and read-your-writes across
// requests.
//
// A Store remembers the newest version it has seen, but a Store lives for
// one request. To keep "a read after my write sees it" across requests,
// the version of each visitor's latest write goes in a cookie, and every
// read passes it as atLeast — the session consistency of docs/design.md
// §10, done the way a storefront would.

import "server-only";

import { connect, Version, type Conn, type ReadOptions, type Store } from "@commerce-db/sdk";
import { cookies } from "next/headers";

const shared = globalThis as { commerceDb?: Conn };

/** The connection, made once per server process. */
export function conn(): Conn {
  shared.commerceDb ??= connect(process.env.COMMERCEDB_ADDR ?? "127.0.0.1:50051");
  return shared.commerceDb;
}

export function store(tenant: string): Store {
  return conn().store(tenant);
}

const cookieName = (tenant: string) => `cdb-version-${encodeURIComponent(tenant)}`;

/** Read options that see this visitor's latest write to `tenant`. */
export async function seenByVisitor(tenant: string): Promise<ReadOptions> {
  const value = (await cookies()).get(cookieName(tenant))?.value;
  return value ? { atLeast: new Version(Buffer.from(value, "base64url")) } : {};
}

/** Remembers a write's version for this visitor. Only in server actions. */
export async function rememberWrite(tenant: string, version: Version): Promise<void> {
  (await cookies()).set(cookieName(tenant), Buffer.from(version.bytes).toString("base64url"), {
    httpOnly: true,
    sameSite: "lax",
    path: "/",
  });
}
