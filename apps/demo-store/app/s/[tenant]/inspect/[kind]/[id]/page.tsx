import type { RecordKind } from "@commerce-db/sdk";
import { notFound } from "next/navigation";

import { conn } from "@/lib/db";

export const dynamic = "force-dynamic";

const kinds: RecordKind[] = ["product", "category", "attribute"];

export default async function StoredKeys({ params }: { params: Promise<{ tenant: string; kind: string; id: string }> }) {
  const { tenant: t, kind, id: i } = await params;
  const [tenant, id] = [decodeURIComponent(t), decodeURIComponent(i)];
  if (!kinds.includes(kind as RecordKind)) notFound();
  const detail = await conn().inspector().getRecord(tenant, kind as RecordKind, id);
  if (!detail) notFound();
  const base = `/s/${encodeURIComponent(tenant)}`;
  const record = detail.product ?? detail.category ?? detail.attribute;
  return (
    <main>
      <div className="crumbs">
        <a href={`${base}/inspect`}>Inspect</a> / {kind} / {id}
      </div>
      <h1>
        {kind} <span className="mono">{id}</span>
      </h1>
      <p>
        {kind === "product" && (
          <>
            <a href={`${base}/p/${encodeURIComponent(id)}`}>view in Store</a> ·{" "}
            <a href={`${base}/inspect/explain?shape=product&id=${encodeURIComponent(id)}`}>explain its page</a> ·{" "}
            <a href={`${base}/manage/p/${encodeURIComponent(id)}`}>edit</a>
          </>
        )}
        {kind === "category" && (
          <>
            <a href={`${base}/c/${encodeURIComponent(id)}`}>view in Store</a> ·{" "}
            <a href={`${base}/manage/c/${encodeURIComponent(id)}`}>edit</a>
          </>
        )}
      </p>

      <h2>Stored keys ({detail.entries.length})</h2>
      <p className="muted">
        Everything the storage holds for this record, in key order: its own keys and the index entries that point to
        it. Keys are tuples of (tenant, record type, …); values are the stored messages.
      </p>
      <div className="scroll">
        <table>
          <thead>
            <tr>
              <th>Key</th>
              <th>Value</th>
              <th className="num">Bytes</th>
            </tr>
          </thead>
          <tbody>
            {detail.entries.map((e) => (
              <tr key={e.key}>
                <td className="mono" style={{ whiteSpace: "nowrap" }}>
                  {e.key}
                </td>
                <td className="mono">{e.value || <span className="muted">(index entry: all key)</span>}</td>
                <td className="num">{e.size}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      {record && (
        <>
          <h2>As the catalog reads it</h2>
          <pre className="mono" style={{ overflowX: "auto", background: "var(--panel)", padding: 12, borderRadius: 8 }}>
            {JSON.stringify(record, (_, value) => (typeof value === "bigint" ? value.toString() : value), 2)}
          </pre>
        </>
      )}
    </main>
  );
}
