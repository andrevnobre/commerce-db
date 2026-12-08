-- The system of record of the typical stack: the catalog as a shop's own
-- backend would keep it. Run once, by the image's initdb, on an empty
-- database.
--
-- Attribute values are JSONB on the product and the variant: the common
-- choice for a catalog whose attributes change per shop, and one row per
-- product to fetch.

CREATE TABLE attributes (
    name   text PRIMARY KEY,
    type   text NOT NULL CHECK (type IN ('enum', 'enum_set', 'integer', 'bool', 'text')),
    scale  integer,
    values text[] NOT NULL DEFAULT '{}'
);

CREATE TABLE categories (
    id        text PRIMARY KEY,
    name      text NOT NULL,
    slug      text NOT NULL UNIQUE,
    parent_id text REFERENCES categories (id),
    rank      bigint NOT NULL
);
CREATE INDEX categories_parent ON categories (parent_id);

CREATE TABLE products (
    id          text PRIMARY KEY,
    status      text NOT NULL CHECK (status IN ('draft', 'active', 'archived')),
    title       text NOT NULL,
    description text NOT NULL,
    attributes  jsonb NOT NULL DEFAULT '{}',
    updated_at  timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE variants (
    sku         text PRIMARY KEY,
    product_id  text NOT NULL REFERENCES products (id) ON DELETE CASCADE,
    attributes  jsonb NOT NULL DEFAULT '{}',
    price_minor bigint NOT NULL CHECK (price_minor >= 0),
    currency    char(3) NOT NULL,
    stock       bigint NOT NULL,
    updated_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX variants_product ON variants (product_id);

-- A product's place in a category: the category listing reads it in rank
-- order.
CREATE TABLE product_categories (
    product_id  text NOT NULL REFERENCES products (id) ON DELETE CASCADE,
    category_id text NOT NULL REFERENCES categories (id),
    rank        bigint NOT NULL,
    PRIMARY KEY (product_id, category_id)
);
CREATE INDEX product_categories_listing ON product_categories (category_id, rank, product_id);

-- The "bought together" block: the products shown on a product's page.
CREATE TABLE related (
    product_id text NOT NULL REFERENCES products (id) ON DELETE CASCADE,
    position   bigint NOT NULL,
    shown_id   text NOT NULL REFERENCES products (id) ON DELETE CASCADE,
    PRIMARY KEY (product_id, position)
);
-- The reverse lookup the tuned write path uses: which blocks show this
-- product.
CREATE INDEX related_shown ON related (shown_id);
