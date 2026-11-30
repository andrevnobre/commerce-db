import { CategoryTree } from "@/components/CategoryTree";
import { categoryTree } from "@/lib/catalog";

export const dynamic = "force-dynamic";

export default async function StoreHome({ params }: { params: Promise<{ tenant: string }> }) {
  const tenant = decodeURIComponent((await params).tenant);
  const tree = await categoryTree(tenant);
  const base = `/s/${encodeURIComponent(tenant)}`;
  return (
    <main>
      <h1>Store</h1>
      <p className="muted">What a shopper sees: every page here is a built-in shape, read from the engine.</p>
      <h2>Categories</h2>
      {tree.length === 0 ? (
        <p className="muted">
          No categories yet — add some in <a href={`${base}/manage`}>Manage</a>.
        </p>
      ) : (
        <CategoryTree nodes={tree} href={(id) => `${base}/c/${encodeURIComponent(id)}`} />
      )}
    </main>
  );
}
