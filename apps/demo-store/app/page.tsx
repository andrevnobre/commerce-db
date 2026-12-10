import { Flash } from "@/components/format";
import { conn } from "@/lib/db";

import { createStore } from "./actions";

export const dynamic = "force-dynamic";

export default async function Home({ searchParams }: { searchParams: Promise<{ error?: string }> }) {
  const { error } = await searchParams;
  let tenants: string[] = [];
  let down: string | undefined;
  try {
    tenants = await conn().inspector().listTenants();
  } catch (e) {
    down = `Cannot reach commerce-db at ${process.env.COMMERCEDB_ADDR ?? "127.0.0.1:50051"}: ${String(e)}`;
  }
  return (
    <main>
      <h1>commerce-db demo store</h1>
      <p className="muted">
        Change a price or a stock level in <b>Manage</b>, and every page in <b>Store</b> shows it on the next
        read — no cache to purge, no pipeline to wait for. <b>Inspect</b> shows what each answer is made of and
        what each write dropped.
      </p>
      <Flash error={down ?? error} />
      <p>
        <a href="/side-by-side">Side by side →</a>{" "}
        <span className="muted">the same price change sent to commerce-db and to the typical stack, watched on both.</span>
      </p>

      <h2>Stores</h2>
      {tenants.length === 0 ? (
        <p className="muted">No stores yet.</p>
      ) : (
        <div className="grid">
          {tenants.map((tenant) => (
            <a key={tenant} className="card" href={`/s/${encodeURIComponent(tenant)}`}>
              <span className="title">{tenant}</span>
            </a>
          ))}
        </div>
      )}

      <h2>New store</h2>
      <form className="inline" action={createStore}>
        <label>
          Name
          <input name="name" required maxLength={256} placeholder="loja-demo" />
        </label>
        <label style={{ display: "flex", gap: 6, alignItems: "center" }}>
          <input type="checkbox" name="seed" defaultChecked /> with the demo catalog
        </label>
        <button>Create</button>
      </form>
    </main>
  );
}
