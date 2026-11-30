import type { CategoryNode } from "@/lib/catalog";

export function CategoryTree({ nodes, href }: { nodes: CategoryNode[]; href: (id: string) => string }) {
  if (nodes.length === 0) return null;
  return (
    <ul>
      {nodes.map((node) => (
        <li key={node.id}>
          <a href={href(node.id)}>{node.name}</a>
          <CategoryTree nodes={node.children} href={href} />
        </li>
      ))}
    </ul>
  );
}
