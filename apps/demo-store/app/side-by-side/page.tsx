import { SideBySide } from "@/components/SideBySide";
import { conn } from "@/lib/db";
import { subject, subjects, tenant } from "@/lib/sideBySide";
import { stack, stackUrl, type StackAbout } from "@/lib/stack";

export const dynamic = "force-dynamic";

export const metadata = { title: "Side by side — commerce-db demo store" };

export default async function Page({ searchParams }: { searchParams: Promise<{ p?: string }> }) {
  const { p } = await searchParams;
  const s = subject(p);
  let about: StackAbout | undefined;
  let down: string | undefined;
  let variants: { sku: string; size: string; price: number; stock: number; available: boolean }[] = [];
  try {
    const product = await conn().store(tenant()).getProduct(s.id);
    if (!product) throw new Error(`commerce-db: tenant ${tenant()} has no product ${s.id}; run the demo script`);
    variants = product.variants.map((v) => {
      const size = v.attributes["tamanho"];
      return {
        sku: v.sku,
        size: size?.kind === "enum" ? size.value : v.sku,
        price: v.price?.amountMinor ?? 0,
        stock: v.stock,
        available: v.available,
      };
    });
    about = await stack.about();
  } catch (e) {
    down = e instanceof Error ? e.message : String(e);
  }
  return (
    <main className="wide">
      <h1>Side by side</h1>
      <p className="muted">
        The same clothes catalog, loaded from one file into <b>commerce-db</b> and into the <b>typical stack</b>{" "}
        (Postgres, Redis, Debezium, Kafka, a sync worker and Elasticsearch — the stack the comparison benchmark
        measures, through the same backend code). Change a price once: it is sent to both, and every place that
        shows it is read again on each side, about every 100 ms, as another shopper would read it.
      </p>
      {down || !about ? (
        <p className="flash bad">
          {down ?? `the stack's backend at ${stackUrl()} did not answer`}. Start everything with{" "}
          <code>apps/demo-store/side-by-side.sh</code>.
        </p>
      ) : (
        <SideBySide
          key={s.id}
          products={subjects().map((x) => ({ id: x.id, title: x.title }))}
          subject={{ id: s.id, title: s.title, category: s.category, shownBy: s.shownBy }}
          variants={variants}
          about={about}
        />
      )}
    </main>
  );
}
