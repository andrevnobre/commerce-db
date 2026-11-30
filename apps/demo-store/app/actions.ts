"use server";

import { CommerceDbError } from "@commerce-db/sdk";
import { redirect } from "next/navigation";

import { conn, rememberWrite, store } from "@/lib/db";
import { seed } from "@/lib/seed";

/** Creates a store, empty or with the demo catalog, and opens it. */
export async function createStore(form: FormData): Promise<void> {
  const name = String(form.get("name") ?? "").trim();
  let error: string | undefined;
  try {
    await conn().createTenant(name);
    if (form.get("seed") === "on") {
      const s = store(name);
      await seed(s);
      await rememberWrite(name, s.seen);
    }
  } catch (e) {
    error = e instanceof CommerceDbError ? e.message : String(e);
  }
  if (error) redirect(`/?error=${encodeURIComponent(error)}`);
  redirect(`/s/${encodeURIComponent(name)}`);
}
