import type { Tag } from "@commerce-db/sdk";

const describe: Record<Tag["kind"], { label: string; record: string }> = {
  product: { label: "product page", record: "product" },
  productCard: { label: "product card", record: "product" },
  related: { label: "related block", record: "product" },
  category: { label: "category", record: "category" },
  categoryMembers: { label: "category members", record: "category" },
  attribute: { label: "attribute", record: "attribute" },
};

/** Tags as links to the records they name. */
export function Tags({ tags, base }: { tags: Tag[]; base: string }) {
  return (
    <span style={{ display: "inline-flex", gap: 4, flexWrap: "wrap" }}>
      {tags.map((tag) => {
        const d = describe[tag.kind];
        return (
          <a key={`${tag.kind}:${tag.id}`} className="pill" href={`${base}/inspect/${d.record}/${encodeURIComponent(tag.id)}`}>
            {d.label}: {tag.id}
          </a>
        );
      })}
    </span>
  );
}
