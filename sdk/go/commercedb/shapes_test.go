package commercedb_test

import (
	"context"
	"errors"
	"fmt"
	"os"
	"testing"
	"time"

	"google.golang.org/grpc/codes"

	"github.com/andrevnobre/commerce-db/sdk/go/commercedb"
)

func TestShapesAgainstTheServer(t *testing.T) {
	addr := os.Getenv("COMMERCEDB_ADDR")
	if addr == "" {
		t.Skip("set COMMERCEDB_ADDR to a running commerce-db")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	conn, err := commercedb.Dial(addr, commercedb.WithToken(os.Getenv("COMMERCEDB_TOKEN")))
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	tenant := fmt.Sprintf("sdk-shapes-%d", time.Now().UnixNano())
	if err := conn.CreateTenant(ctx, tenant); err != nil {
		t.Fatal(err)
	}
	store := conn.Store(tenant)
	price := commercedb.BRL(49_90)
	_, err = store.Apply(ctx, "setup",
		commercedb.PutCategory(commercedb.Category{ID: "camisetas", Name: "Camisetas", Slug: "camisetas"}),
		commercedb.UpsertProduct(commercedb.Product{
			ID: "camiseta-basica", Status: commercedb.Active, Title: "Camiseta básica",
			Variants: []commercedb.Variant{{SKU: "CB-M", Price: &price}},
		}),
		commercedb.LinkCategory("camiseta-basica", "camisetas", 0),
	)
	if err != nil {
		t.Fatal(err)
	}

	// A refused shape says where and what instead.
	_, err = conn.ValidateShape(ctx, tenant, "DEFINE SHAPE bad () AS SELECT * FROM product")
	var refused *commercedb.Error
	if !errors.As(err, &refused) || refused.Code != codes.InvalidArgument || len(refused.ShapeProblems) != 1 {
		t.Fatalf("refused: %v", err)
	}
	if p := refused.ShapeProblems[0]; p.Line != 1 || p.Instead == "" {
		t.Fatalf("problem: %v", p)
	}

	info, err := conn.RegisterShape(ctx, tenant, `DEFINE SHAPE listing (category, n) AS
		SELECT product.id, product.price FROM product
		WHERE product IN CATEGORY $category LIMIT $n`)
	if err != nil {
		t.Fatal(err)
	}
	if info.Version == 0 || !info.Kept || len(info.Params) != 2 {
		t.Fatalf("info: %v", info)
	}
	shapes, err := conn.ListShapes(ctx, tenant)
	if err != nil {
		t.Fatal(err)
	}
	if len(shapes) != 6 || !shapes[0].BuiltIn || shapes[5].Name != "listing" || shapes[5].Method != "Storefront.Call" {
		t.Fatalf("shapes: %v", shapes)
	}
	if schema, err := conn.GetSchema(ctx, tenant); err != nil || len(schema) != 0 {
		t.Fatalf("schema: %v %v", schema, err)
	}
	rows, err := store.Call(ctx, "listing", commercedb.Params{
		"category": commercedb.TextArg("camisetas"),
		"n":        commercedb.IntArg(10),
	})
	if err != nil {
		t.Fatal(err)
	}
	if !rows.Found || len(rows.Rows) != 1 || rows.Get(0, "id") != "camiseta-basica" || rows.Get(0, "price") != price {
		t.Fatalf("rows: %+v", rows)
	}

	// A write, then a call through the same Store: it sees the write.
	if err := store.SetPrice(ctx, "CB-M", commercedb.BRL(39_90)); err != nil {
		t.Fatal(err)
	}
	rows, err = store.Call(ctx, "listing", commercedb.Params{
		"category": commercedb.TextArg("camisetas"),
		"n":        commercedb.IntArg(10),
	})
	if err != nil {
		t.Fatal(err)
	}
	if rows.Get(0, "price") != commercedb.BRL(39_90) {
		t.Fatalf("after the write: %+v", rows)
	}

	_, err = store.Call(ctx, "listing", commercedb.Params{"category": commercedb.IntArg(1), "n": commercedb.IntArg(1)})
	if commercedb.CodeOf(err) != codes.InvalidArgument {
		t.Fatalf("mistyped: %v", err)
	}
	if err := conn.DropShape(ctx, tenant, "listing"); err != nil {
		t.Fatal(err)
	}
	if _, err := store.Call(ctx, "listing", nil); commercedb.CodeOf(err) != codes.NotFound {
		t.Fatalf("dropped: %v", err)
	}
	if d := (commercedb.Decimal{Units: 75, Scale: 2}).String(); d != "0.75" {
		t.Fatalf("decimal: %s", d)
	}
}
