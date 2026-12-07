# commerce-db Go SDK

```sh
go get github.com/andrevnobre/commerce-db/sdk/go
```

```go
// Every call carries a credential: a token the server's Admin service made.
conn, err := commercedb.Dial("127.0.0.1:50051", commercedb.WithToken(os.Getenv("COMMERCEDB_TOKEN")))
defer conn.Close()
store := conn.Store("loja-demo")

// One write: idempotent, retried safely on UNAVAILABLE.
err = store.SetPrice(ctx, "CB-M", commercedb.BRL(49_90))

// A read through the same Store sees that write.
page, err := store.GetProduct(ctx, "camiseta-basica")

// Several operations, atomically, keyed by the order they belong to:
// sending it again applies nothing and returns the same results.
ack, err := store.Apply(ctx, "pedido-1001",
	commercedb.AdjustStock("CB-M", -1),
	commercedb.AdjustStock("CB-G", -2))

// Search: every word typed, filters, facet counts over the result.
results, err := store.Search(ctx, commercedb.SearchQuery{
	Text:    "camiseta azu",
	Filters: []*commercedb.Filter{commercedb.Values("size", "M"), commercedb.PriceUpTo("BRL", 100_00)},
	Facets:  []*commercedb.Facet{commercedb.ValuesFacet("colour"), commercedb.PriceBands("BRL", 50_00, 100_00)},
	Sort:    commercedb.SortByLowestPrice("BRL"),
	Size:    24,
})

// A whole catalog, as one import: chunks at bulk priority, resumed by
// sending it again. Replace deletes the products it does not mention.
result, err := store.Import(ctx, "erp-2026-12-06", ops, commercedb.ImportOptions{Mode: commercedb.Replace})

// A shape of your own (docs/shapes.md), registered once, then called by
// name; its answers are kept fresh like the built-in shapes'.
_, err = conn.RegisterShape(ctx, "loja-demo", `DEFINE SHAPE ofertas (categoria, n) AS
	SELECT product.id, product.title, product.price FROM product
	WHERE product IN CATEGORY TREE $categoria AND PURCHASABLE
	ORDER BY product.price['BRL']
	LIMIT $n`)
rows, err := store.Call(ctx, "ofertas", commercedb.Params{
	"categoria": commercedb.TextArg("camisetas"),
	"n":         commercedb.IntArg(6),
})
fmt.Println(rows.Get(0, "title"), rows.Get(0, "price"))

// Errors say what to do next, and what failed.
var e *commercedb.Error
if errors.As(err, &e) && e.InsufficientStock != nil {
	fmt.Println(e.InsufficientStock.SKU, "has", e.InsufficientStock.Stock)
}
// A refused shape: each problem with its line, why, and what instead.
for _, p := range e.ShapeProblems {
	fmt.Printf("line %d: %s. Instead: %s\n", p.Line, p.Message, p.Instead)
}
```

- `commercedb` is the SDK; `commercev1` is the code generated from
  [`commerce.proto`](../../crates/server/proto/commerce/v1/commerce.proto),
  for anything the SDK does not cover.
- After changing the contract, run `buf generate` here; CI checks that the
  committed code matches.
- `go test ./...` runs the SDK's tests against an in-memory fake; with
  `COMMERCEDB_ADDR` set to a running server, it also runs them end to end.

What the SDK adds over the generated code, and why, is in
[`docs/design.md`](../../docs/design.md) §14, *Client libraries*.
