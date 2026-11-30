import type { AttributeValue, Price, Version } from "@commerce-db/sdk";

export function Money({ price }: { price: Price | undefined }) {
  if (!price) return <span className="muted">no price</span>;
  const value = new Intl.NumberFormat("pt-BR", { style: "currency", currency: price.currency }).format(
    price.amountMinor / 100,
  );
  return <span className="price">{value}</span>;
}

export function attributeText(value: AttributeValue): string {
  switch (value.kind) {
    case "enumSet":
      return value.values.join(", ");
    case "integer":
      return value.value.toString();
    case "bool":
      return value.value ? "yes" : "no";
    default:
      return value.value;
  }
}

/** Where an answer came from: its version, and a link to explain it. */
export function AnswerFooter({ version, explain }: { version: Version; explain: string }) {
  return (
    <div className="answer">
      <span>
        answer at <span className="mono">{version.toString()}</span>
      </span>
      <a href={explain}>explain this answer →</a>
    </div>
  );
}

/** A message passed back after a write, in the query string. */
export function Flash({ ok, error }: { ok?: string | undefined; error?: string | undefined }) {
  if (error) return <div className="flash bad">{error}</div>;
  if (ok) return <div className="flash ok">{ok}</div>;
  return null;
}
