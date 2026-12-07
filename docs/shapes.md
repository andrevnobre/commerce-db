# The shape language

A **shape** is a read with a name, typed parameters and a fixed form of
answer. Storefronts call shapes by name; they never send a query. Six
shapes are built in (`get_product`, `list_category_page`,
`related_block`, `facet_counts`, `search_products`, and later
`get_cart`). A provider adds its own by registering a `DEFINE SHAPE`
statement for a tenant. The engine then keeps the answers of the new
shape correct as writes arrive, as it does for the built-in ones.

This page is the reference: what a shape may say, what it answers, and
everything the language refuses, with what to write instead. The
reasoning is in the [design](design.md#7-query-interface) (§7) and the
decisions in [§14](design.md#the-shape-language).

## An example

```sql
DEFINE SHAPE sale_reds (category, country, limit)
  DESCRIPTION 'Red wines on sale, cheapest first'
AS
  SELECT product.id, product.title, product.price
  FROM product
  WHERE product IN CATEGORY TREE $category
    AND product.colour = 'red'
    AND product.country = $country
    AND PURCHASABLE
  ORDER BY product.price['EUR']
  LIMIT $limit;
```

Called as `sale_reds(category: "sale", country: "PT", limit: 6)`, it
answers up to six rows of `id`, `title` and `price`.

## The parts of a shape

**Header.** `DEFINE SHAPE name (parameters)`, an optional `DESCRIPTION
'…'` saying what the shape is for, then `AS`. Names are lower case,
digits and `_`, and may not be a built-in shape's. Parameters are
declared by name only; each one's type comes from where it is used, and
each must be used. At most 16.

**Fields.** `SELECT *` answers a product card: `id`, `title`, `price`
(the lowest price the product can be bought at) and `purchasable`. Or
name the fields: `product.id`, `product.title`, `product.description`,
`product.price`, `product.purchasable`, or any of the tenant's
attributes, such as `product.vintage`. `TRAVERSE` always answers cards.

**Where products come from.** At most one of:

| Source | Reads | Order | Answers kept |
|---|---|---|---|
| `product.id = $id`, alone | one product | — | yes |
| `product IN CATEGORY $c` | the category's direct members | the merchant's rank | yes |
| `TRAVERSE RELATED_TO FROM $p` | the product's related block | the merchant's | yes |
| `product IN CATEGORY TREE $c` | the category and its subcategories | rank, newest, or price | no: computed per call |
| `product MATCHES TEXT $words` | products with every word | relevance, newest, or price | no: computed per call |
| none | the whole catalog | newest, or price | no: computed per call |

`IN CATEGORY TREE` and `MATCHES TEXT` may be used together. Kept answers
are dropped exactly when a write changes something they were made from.
The others are answered from the indexes on every call, as
`search_products` is.

**Conditions**, joined by `AND`. A product passes when one of its
variants passes every condition, so `colour = 'red' AND price['EUR']
BETWEEN 0 AND 2000` means one variant that is both. One condition per
attribute.

| Condition | On |
|---|---|
| `product.a = value` | an enum, enum set, bool or integer attribute |
| `product.a IN ('x', 'y')`, `product.a IN $list` | an enum, enum set or bool attribute |
| `product.a BETWEEN low AND high` | an integer attribute; both ends included |
| `product.price['EUR'] BETWEEN low AND high` | the price in a currency, in minor units (1990 for 19.90) |
| `product MATCHES $filters` | the filters a shopper ticked, as `facet_counts` takes them |
| `PURCHASABLE` | only products a shopper can buy now |

An integer attribute's value is written as a decimal with at most its
scale's places (`0.75`); passed as a parameter, it is the scaled integer
(`75` at scale 2).

**Order.** `ORDER BY rank`, `newest`, `relevance`, or
`product.price['EUR']` with `ASC` or `DESC`. One key: every order ends
with the newest product, so pages never shift on ties. By default:
relevance with words, rank with a category, newest otherwise.

**Size.** `LIMIT n` or `PAGE p SIZE n`, always, with at most 100 rows.
Pages count from 0.

**Lexical rules.** Keywords in any case; names case-sensitive; strings
in single quotes, `''` for a quote; `--` starts a comment. The grammar is
in [design §7](design.md#the-registration-dsl).

## Registering a shape

Through the `Shapes` service, for one tenant:

- **`ValidateShape`** (role `validate`) answers what registering would
  make — the parameters and their types, the columns, whether answers
  are kept — or why the text is refused. It writes nothing.
- **`RegisterShape`** (role `register`) registers it, or replaces the
  shape of the same name. Each registration takes a new version; the old
  version's kept answers are dropped at once.
- **`DropShape`** (role `register`) removes it and its kept answers.

Both answer what the shape would cost the tenant, from its catalog now:
how many different answers it can keep, about how many bytes one takes,
and its *fan-out* — how many kept answers one write to one product can
drop — with what each answer depends on, in words. Past a fan-out of
1,000, or with no bound on answers (filters from the shopper), it warns.

A refusal is `INVALID_ARGUMENT` with a `ShapeRefused` detail: every
problem, each with its line and column, why, and what to write instead.

While a shape is registered, the enum values it writes — `'red'` in
`product.colour = 'red'` — can't be renamed: the rename fails with
`FAILED_PRECONDITION` naming the shape. Register the shape again without
the value, or drop it, first.

## Listing shapes and the schema

`ListShapes` (role `read`) lists every shape a tenant can be asked: the
built-in ones first, then the registered ones by name, each with its
parameters and their types, a description, and the method that calls it.
A registered shape that no longer compiles is listed with its problems.
`GetSchema` (role `read`) lists the tenant's attributes, their types, and
every value of an enum: what a filter, a facet or a shape may name.

## Calling a shape

`Storefront.Call` (role `read`) names the shape and passes every
parameter by name, typed: text, integer, bool, list of text, or filters.
The answer holds the columns and the rows; a cell is text, a list of
text, an exact decimal, a bool, money, or empty when the product has no
value there. `found` is false when what the shape starts from doesn't
exist. In the SDKs: `store.Call(ctx, "name", commercedb.Params{…})` in
Go, `store.call("name", { … })` in TypeScript.

## What the language refuses

Every refusal names what it refuses, says why, and says what to write
instead. A shape with several problems gets all of them, in text order.

### SQL the language does not have

These parse — the engine recognizes them — and are refused, because an
answer built with them can't be kept correct as writes arrive.

| Construct | Message | Why | Instead |
|---|---|---|---|
| `JOIN`, `FROM a, b` | shapes can't join entities | A join's answer depends on rows of both sides: a write to either could change any answer, so no write can be traced to the answers it changes. | keep what you need from the other entity as an attribute of the product, and filter on it |
| `OR` | shapes can't combine conditions with OR | Each condition narrows by one index; OR merges what different indexes find. | `IN` for several values of one attribute; a shape for each otherwise |
| `NOT` | shapes can't negate a condition | NOT matches everything except a set, so the answer depends on every product in scope. | name the values you want with `IN` |
| `GROUP BY`, `HAVING`, `COUNT`, `SUM`, `AVG`, `MIN`, `MAX` | shapes can't aggregate | A count or a total depends on every product it covers. | the built-in `facet_counts`; keep a total as an attribute |
| other functions, such as `LOWER(…)` | shapes can't call LOWER(…) | A function's result is in no index. | store the value computed as an attribute; `MATCHES TEXT` ignores case and accents |
| `(SELECT …)`, `EXISTS` | shapes can't nest a query in another | The outer answer would depend on whatever the inner query reads. | register the inner query as a shape, pass its answer as a parameter |
| `DISTINCT` | shapes need no DISTINCT | Each row is already one product. | leave it out |
| `UNION`, `INTERSECT`, `EXCEPT` | shapes can't combine queries with UNION | Each query's answer is kept on its own terms. | register each part, call both |
| `OFFSET` | shapes don't skip rows with OFFSET | Any offset can be asked for, so the answers to keep would have no bound. | `PAGE $page SIZE 24` |
| `<`, `>`, `<=`, `>=`, `<>` | shapes don't compare with > | Ranges are read from the index with both ends known. | `BETWEEN $min AND $max` |
| `LIKE`, `ILIKE` | shapes don't match patterns with LIKE | A pattern is in no index. | `product MATCHES TEXT $words` |
| `IS NULL` | shapes have no NULL | A product without an attribute doesn't pass a condition on it. | leave the condition out |
| `+`, `-`, `*`, `/` | shapes can't compute values | A computed value is in no index. | store it as an attribute |
| `AS` | shapes can't rename fields | Columns are named after their fields, for typed clients. | rename in the client |

### What the engine can't do yet, or ever

| Shape says | Message, in short | Instead |
|---|---|---|
| `FROM category` | shapes read products, not category | `FROM product`, with `IN CATEGORY` and `TRAVERSE` |
| `IN CATEGORY $c ORDER BY price…` | a category's direct members are listed in rank order | `IN CATEGORY TREE`, which the indexes order |
| `ORDER BY product.vintage` | the indexes don't order by vintage — that needs a sort index, not built yet | rank, newest, relevance or price |
| `ORDER BY product.price` | a price is ordered in a currency | `product.price['EUR']` |
| `ORDER BY rank` without a category | rank is a category's order | add `IN CATEGORY TREE`, or `newest` |
| `ORDER BY relevance` without words | relevance needs words to match | add `MATCHES TEXT`, or `newest` |
| two `ORDER BY` keys | one ORDER BY key | one |
| no `LIMIT` or `PAGE` | a shape's answer must be bounded | `LIMIT $limit`, at most 100 |
| `LIMIT 500` | a shape answers 1 to 100 rows | at most 100 |
| `product.media` | the product has no field or attribute media | a field, or declare the attribute |
| `product.notes = 'x'`, a text attribute | notes is a text attribute | `MATCHES TEXT` |
| `product.title = 'x'` | the title is matched as text, not compared | `MATCHES TEXT` |
| `product.colour = 'blue'` | 'blue' is not a value of colour | one of its values, listed |
| `product.vintage IN (…)` | vintage is a number: give it a range | `BETWEEN` |
| `product.colour BETWEEN …` | colour has values, not a range | `IN` |
| `product.price BETWEEN …` | a price is in a currency | `product.price['EUR'] BETWEEN …` |
| `price['EUR'] BETWEEN 1.5 AND …` | prices are whole minor units | `150` |
| two conditions on one attribute | colour has a condition already | `IN` or `BETWEEN` |
| `IN CATEGORY` with `MATCHES TEXT` | text is matched over a category with its subcategories | `IN CATEGORY TREE` |
| `product.id = $id AND …` | a shape by id reads one product, with no other condition | the id alone |
| `TRAVERSE BOUGHT_WITH` | the catalog has no BOUGHT_WITH edge | `RELATED_TO` |
| `TRAVERSE … ORDER BY` | a related block is in the merchant's order | leave it out |
| a parameter used as two types | $p is used as integer here, and as text before | a parameter per use |
| a parameter never used | parameter q is never used | use it, or drop it |
| a built-in's name | get_product is a built-in shape | a name of its own |
