import type { ProductCard } from "@commerce-db/sdk";

import { Money } from "./format";

export function Cards({ cards, href }: { cards: ProductCard[]; href: (id: string) => string }) {
  return (
    <div className="grid">
      {cards.map((card) => (
        <a key={card.id} className="card" href={href(card.id)}>
          <span className="title">{card.title}</span>
          <span>
            {card.priceFrom ? <>from </> : null}
            <Money price={card.priceFrom} />
          </span>
          <span>{card.purchasable ? <span className="pill ok">in stock</span> : <span className="pill warn">sold out</span>}</span>
        </a>
      ))}
    </div>
  );
}
