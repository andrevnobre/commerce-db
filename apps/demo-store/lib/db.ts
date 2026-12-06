// The app's one connection to commerce-db, and read-your-writes across
// requests.
//
// A Store remembers the newest version it has seen, but a Store lives for
// one request. To keep "a read after my write sees it" across requests,
// the version of each visitor's latest write goes in a cookie, and every
// read passes it as atLeast — the session consistency of docs/design.md
// §10, done the way a storefront would.

import "server-only";

import { Code, CommerceDbError, connect, Version, type Conn, type ReadOptions, type Store } from "@commerce-db/sdk";
import { cookies } from "next/headers";

const shared = globalThis as { commerceDb?: Conn };

/**
 * The connection, made once per server process, with the credential in
 * COMMERCEDB_TOKEN. The demo reads, writes and inspects through one
 * credential; a real storefront would hold one with read alone.
 */
export function conn(): Conn {
  shared.commerceDb ??= connect(process.env.COMMERCEDB_ADDR ?? "127.0.0.1:50051", {
    token: process.env.COMMERCEDB_TOKEN,
  });
  return shared.commerceDb;
}

export function store(tenant: string): Store {
  return conn().store(tenant);
}

const cookieName = (tenant: string) => `cdb-version-${encodeURIComponent(tenant)}`;

/** Read options that see this visitor's latest write to `tenant`. */
async function seenByVisitor(tenant: string): Promise<ReadOptions> {
  const value = (await cookies()).get(cookieName(tenant))?.value;
  return value ? { atLeast: new Version(Buffer.from(value, "base64url")) } : {};
}

/**
 * Runs `read` so that it sees this visitor's latest write.
 *
 * A cookie can hold a version from another database — the store seeded
 * again, an in-memory server restarted — which the server refuses with
 * INVALID_ARGUMENT, since no read there will ever see it. The read is
 * made again without the requirement.
 */
export async function readAsVisitor<T>(tenant: string, read: (options: ReadOptions) => Promise<T>): Promise<T> {
  const options = await seenByVisitor(tenant);
  try {
    return await read(options);
  } catch (error) {
    if (options.atLeast && error instanceof CommerceDbError && error.code === Code.InvalidArgument) {
      console.warn(`ignoring a version from another database for ${tenant}: ${error.message}`);
      return read({});
    }
    throw error;
  }
}

/** Remembers a write's version for this visitor. Only in server actions. */
export async function rememberWrite(tenant: string, version: Version): Promise<void> {
  (await cookies()).set(cookieName(tenant), Buffer.from(version.bytes).toString("base64url"), {
    httpOnly: true,
    sameSite: "lax",
    path: "/",
  });
}
