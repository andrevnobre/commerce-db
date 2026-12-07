import { AutoRefresh } from "@/components/AutoRefresh";
import { Tags } from "@/components/Tags";
import { allRecords } from "@/lib/catalog";
import { conn } from "@/lib/db";

export const dynamic = "force-dynamic";

const kib = (bytes: number) => (bytes < 1024 * 1024 ? `${(bytes / 1024).toFixed(1)} KiB` : `${(bytes / 1024 / 1024).toFixed(1)} MiB`);
const quota = (limit: number | undefined, show: (n: number) => string) => (limit === undefined ? "no limit" : `limit ${show(limit)}`);
const ms = (value: number) => (value < 1 ? `${(value * 1000).toFixed(0)} µs` : `${value.toFixed(2)} ms`);

export default async function Inspect({ params }: { params: Promise<{ tenant: string }> }) {
  const tenant = decodeURIComponent((await params).tenant);
  const inspector = conn().inspector();
  const [stats, closures, products, categories, attributes] = await Promise.all([
    inspector.stats(tenant),
    inspector.recentClosures(tenant, 20),
    allRecords(tenant, "product"),
    allRecords(tenant, "category"),
    allRecords(tenant, "attribute"),
  ]);
  const base = `/s/${encodeURIComponent(tenant)}`;
  const reads = stats.hits + stats.misses;
  const visible = stats.tenant?.writeToVisible;
  return (
    <main>
      <h1>Inspect</h1>
      <p className="muted">
        Read-only questions for operators, answered by the engine's inspection API. Every call is audited by the
        server: which credential asked, what for, and the answer.
      </p>

      <h2>Engine</h2>
      <div className="grid">
        <div className="card">
          <span className="muted">reads served from kept answers</span>
          <span className="title">{reads ? `${((stats.hits / reads) * 100).toFixed(1)}%` : "—"}</span>
          <span className="muted">
            {stats.hits} hits · {stats.misses} computed · {stats.coalesced} waited
          </span>
        </div>
        <div className="card">
          <span className="muted">this store keeps</span>
          <span className="title">
            {stats.tenant?.kept ?? 0} / {stats.tenant?.budget ?? 0} answers
          </span>
          <span className="muted">
            {kib(stats.tenant?.keptBytes ?? 0)} of {kib(stats.tenant?.budgetBytes ?? 0)} ·{" "}
            {stats.tenant?.remembered ?? 0} tag changes remembered
          </span>
        </div>
        <div className="card">
          <span className="muted">this store stores</span>
          <span className="title">{kib(stats.tenant?.usage.storedBytes ?? 0)}</span>
          <span className="muted">
            {quota(stats.tenant?.usage.maxStoredBytes, kib)} · writes {quota(stats.tenant?.usage.maxWriteRate, (n) => `${n}/s`)}
          </span>
        </div>
        <div className="card">
          <span className="muted">this store's writes visible in (p99)</span>
          <span className="title">{visible ? ms(visible.p99Ms) : "—"}</span>
          <span className="muted">
            {visible
              ? `${visible.count} writes · p50 ${ms(visible.p50Ms)} · max ${ms(visible.maxMs)}`
              : "no writes since the server started"}
          </span>
        </div>
        <div className="card">
          <span className="muted">closures (all stores)</span>
          <span className="title">{stats.closures}</span>
          <span className="muted">
            {stats.invalidated} answers dropped · largest {stats.largestClosure} · mean{" "}
            {stats.closures ? ms(stats.closureMs / stats.closures) : "—"}
          </span>
        </div>
      </div>

      <h2 style={{ display: "flex", gap: 12, alignItems: "center" }}>
        Recent writes <AutoRefresh />
      </h2>
      <p className="muted">
        Each write's closure: what it changed, and how many kept answers it dropped before it was acknowledged.
      </p>
      {closures.length === 0 ? (
        <p className="muted">No writes yet.</p>
      ) : (
        <div className="scroll">
          <table>
            <thead>
              <tr>
                <th>Version</th>
                <th>When</th>
                <th>Changed</th>
                <th className="num">Dropped</th>
                <th className="num">Took</th>
              </tr>
            </thead>
            <tbody>
              {closures.map((c) => (
                <tr key={c.version.toString()}>
                  <td className="mono">{c.version.toString()}</td>
                  <td className="muted">{c.at.toLocaleTimeString("en-GB")}</td>
                  <td>{c.changed.length ? <Tags tags={c.changed} base={base} /> : <span className="muted">nothing shown</span>}</td>
                  <td className="num">{c.dropped}</td>
                  <td className="num">{ms(c.tookMs)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}

      <h2>Records</h2>
      <div className="split">
        {(
          [
            ["product", "Products", products],
            ["category", "Categories", categories],
            ["attribute", "Attributes", attributes],
          ] as const
        ).map(([kind, title, records]) => (
          <section key={kind}>
            <h3>
              {title} ({records.length})
            </h3>
            <ul>
              {records.map((r) => (
                <li key={r.id}>
                  <a className="mono" href={`${base}/inspect/${kind}/${encodeURIComponent(r.id)}`}>
                    {r.id}
                  </a>{" "}
                  <span className="muted">{r.label}</span>
                </li>
              ))}
            </ul>
          </section>
        ))}
      </div>
    </main>
  );
}
