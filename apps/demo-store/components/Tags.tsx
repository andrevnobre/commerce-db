import type { Tag } from "@commerce-db/sdk";

const describe: Record<Tag["kind"], { label: string; record: string | null }> = {
  product: { label: "product page", record: "product" },
  productCard: { label: "product card", record: "product" },
  related: { label: "related block", record: "product" },
  category: { label: "category", record: "category" },
  categoryMembers: { label: "category members", record: "category" },
  attribute: { label: "attribute", record: "attribute" },
  // A registered shape has no record page to link to.
  shape: { label: "shape", record: null },
};

/** Tags as links to the records they name. */
export function Tags({ tags, base }: { tags: Tag[]; base: string }) {
  return (
    <span style={{ display: "inline-flex", gap: 4, flexWrap: "wrap" }}>
      {tags.map((tag) => {
        const d = describe[tag.kind];
        if (d.record === null) {
          return (
            <span key={`${tag.kind}:${tag.id}`} className="pill">
              {d.label}: {tag.id}
            </span>
          );
        }
        return (
          <a key={`${tag.kind}:${tag.id}`} className="pill" href={`${base}/inspect/${d.record}/${encodeURIComponent(tag.id)}`}>
            {d.label}: {tag.id}
          </a>
        );
      })}
    </span>
  );
}
