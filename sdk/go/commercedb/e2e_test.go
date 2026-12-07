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
	pb "github.com/andrevnobre/commerce-db/sdk/go/commercev1"
)

// TestAgainstTheServer runs against a real server at $COMMERCEDB_ADDR, as
// CI does; without it the test is skipped. It is also the example the SDK
// exists for: connect, load, read, sell, retry, oversell.
func TestAgainstTheServer(t *testing.T) {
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
	tenant := fmt.Sprintf("sdk-test-%d", time.Now().UnixNano())
	if err := conn.CreateTenant(ctx, tenant); err != nil {
		t.Fatal(err)
	}
	store := conn.Store(tenant)

	// Load a catalog in one atomic request.
	price := commercedb.BRL(49_90)
	_, err = store.Apply(ctx, "setup",
		commercedb.PutCategory(commercedb.Category{ID: "camisetas", Name: "Camisetas", Slug: "camisetas"}),
		commercedb.UpsertProduct(commercedb.Product{
			ID: "camiseta-basica", Status: commercedb.Active, Title: "Camiseta básica",
			Variants: []commercedb.Variant{{SKU: "CB-M", Price: &price}},
		}),
		commercedb.UpsertProduct(commercedb.Product{
			ID: "camiseta-listrada", Status: commercedb.Active, Title: "Camiseta listrada",
			Variants: []commercedb.Variant{{SKU: "CL-M", Price: &price}},
		}),
		commercedb.AdjustStock("CB-M", 10),
		commercedb.LinkCategory("camiseta-basica", "camisetas", 0),
		commercedb.LinkRelated("camiseta-basica", "camiseta-listrada", 0),
	)
	if err != nil {
		t.Fatal(err)
	}

	// A write, then a read through the same Store: it sees the write.
	if err := store.SetPrice(ctx, "CB-M", commercedb.BRL(39_90)); err != nil {
		t.Fatal(err)
	}
	page, err := store.GetProduct(ctx, "camiseta-basica")
	if err != nil {
		t.Fatal(err)
	}
	if page.GetPriceFrom().GetAmountMinor() != 39_90 || page.Variants[0].Stock != 10 {
		t.Fatalf("page %v", page)
	}

	// A sale keyed by its order: a retry of it applies nothing.
	first, err := store.Apply(ctx, "pedido-1001", commercedb.AdjustStock("CB-M", -1))
	if err != nil {
		t.Fatal(err)
	}
	retry, err := store.Apply(ctx, "pedido-1001", commercedb.AdjustStock("CB-M", -1))
	if err != nil {
		t.Fatal(err)
	}
	if first.Results[0].Stock != 9 || retry.Results[0].Stock != 9 || !retry.Replayed {
		t.Fatalf("first %+v, retry %+v", first, retry)
	}

	// Listing and related block.
	listing, err := store.ListCategoryPage(ctx, "camisetas", 0, 24)
	if err != nil {
		t.Fatal(err)
	}
	if len(listing.Products) != 1 || listing.Products[0].GetPriceFrom().GetAmountMinor() != 39_90 {
		t.Fatalf("listing %v", listing)
	}
	related, err := store.RelatedBlock(ctx, "camiseta-basica", 5)
	if err != nil {
		t.Fatal(err)
	}
	if len(related) != 1 || related[0].Id != "camiseta-listrada" {
		t.Fatalf("related %v", related)
	}
	missing, err := store.GetProduct(ctx, "nope")
	if err != nil || missing != nil {
		t.Fatalf("missing product: %v, %v", missing, err)
	}

	// An oversell: typed, with what was there.
	_, err = store.AdjustStock(ctx, "CB-M", -50)
	var e *commercedb.Error
	if !errors.As(err, &e) || e.Code != codes.FailedPrecondition || e.Retryable() ||
		e.OpIndex != 0 || e.InsufficientStock == nil || e.InsufficientStock.Stock != 9 {
		t.Fatalf("oversell: %v (%+v)", err, e)
	}

	// Unlinks report whether there was an edge.
	ack, err := store.Apply(ctx, "",
		commercedb.UnlinkRelated("camiseta-basica", "camiseta-listrada"),
		commercedb.UnlinkRelated("camiseta-basica", "camiseta-listrada"))
	if err != nil {
		t.Fatal(err)
	}
	if !ack.Results[0].Unlinked || ack.Results[1].Unlinked {
		t.Fatalf("unlinks %+v", ack.Results)
	}

	// Inspection sees the same data.
	inspector := conn.Inspector()
	records, _, err := inspector.ListRecords(ctx, tenant, commercedb.ProductRecords, "", 10)
	if err != nil || len(records) != 2 || records[0].Id != "camiseta-basica" {
		t.Fatalf("records %v, %v", records, err)
	}
	record, err := inspector.GetRecord(ctx, tenant, commercedb.ProductRecords, "camiseta-basica")
	if err != nil || len(record.Entries) == 0 || record.GetProduct().GetVariants()[0].Stock != 9 {
		t.Fatalf("record %v, %v", record, err)
	}
	if none, err := inspector.GetRecord(ctx, tenant, commercedb.ProductRecords, "nope"); err != nil || none != nil {
		t.Fatalf("missing record: %v, %v", none, err)
	}
	explained, err := inspector.ExplainProduct(ctx, tenant, "camiseta-basica")
	if err != nil || len(explained.Tags) == 0 {
		t.Fatalf("explained %v, %v", explained, err)
	}
	closures, err := inspector.RecentClosures(ctx, tenant, 1)
	if err != nil || len(closures) != 1 {
		t.Fatalf("closures %v, %v", closures, err)
	}
	stats, err := inspector.Stats(ctx, tenant)
	if err != nil || stats.Tenant == nil || stats.Closures == 0 {
		t.Fatalf("stats %v, %v", stats, err)
	}
	// Every apply above took time to be visible, counted for the store.
	if v := stats.Tenant.WriteToVisible; v == nil || v.Count == 0 || v.P99Ns > v.MaxNs {
		t.Fatalf("write-to-visible %v", v)
	}

	// Settings apply at once; a suspended store is refused, then served.
	one := uint64(1)
	set, err := conn.SetTenantSettings(ctx, tenant, commercedb.TenantSettings{MaxAnswers: &one})
	if err != nil || set.Settings.MaxAnswers == nil || *set.InEffect.MaxAnswers != 1 || set.ConfigVersion < set.ChangedAt {
		t.Fatalf("settings %+v, %v", set, err)
	}
	if stats, err := inspector.Stats(ctx, tenant); err != nil || stats.Tenant.Budget != 1 {
		t.Fatalf("budget %v, %v", stats, err)
	}
	if _, err := conn.SuspendTenant(ctx, tenant); err != nil {
		t.Fatal(err)
	}
	_, err = store.GetProduct(ctx, "camiseta-basica")
	if !errors.As(err, &e) || e.Code != codes.FailedPrecondition || !e.TenantSuspended {
		t.Fatalf("suspended: %v (%+v)", err, e)
	}
	resumed, err := conn.ResumeTenant(ctx, tenant)
	if err != nil || resumed.Suspended {
		t.Fatalf("resumed %+v, %v", resumed, err)
	}
	if _, err := store.GetProduct(ctx, "camiseta-basica"); err != nil {
		t.Fatal(err)
	}
	got, err := conn.GetTenant(ctx, tenant)
	if err != nil || got.Suspended || *got.Settings.MaxAnswers != 1 {
		t.Fatalf("tenant %+v, %v", got, err)
	}

	// A full store may not add, but may still change a price.
	if _, err := conn.SetTenantSettings(ctx, tenant, commercedb.TenantSettings{MaxStoredBytes: &one}); err != nil {
		t.Fatal(err)
	}
	_, err = store.Apply(ctx, "", commercedb.PutCategory(commercedb.Category{ID: "bones", Name: "Bonés", Slug: "bones"}))
	if !errors.As(err, &e) || e.Code != codes.ResourceExhausted || e.QuotaExceeded == nil ||
		e.QuotaExceeded.Quota != pb.Quota_QUOTA_STORED_BYTES {
		t.Fatalf("full: %v (%+v)", err, e)
	}
	if _, err := store.Apply(ctx, "", commercedb.SetPrice("CB-M", commercedb.Price{AmountMinor: 4190, Currency: "BRL"})); err != nil {
		t.Fatal(err)
	}
	if stats, err := inspector.Stats(ctx, tenant); err != nil || stats.Tenant.Usage.RefusedForBytes != 1 {
		t.Fatalf("usage %v, %v", stats, err)
	}
	if _, err := conn.SetTenantSettings(ctx, tenant, commercedb.TenantSettings{}); err != nil {
		t.Fatal(err)
	}

	// Without a credential, nothing goes through.
	anonymous, err := commercedb.Dial(addr)
	if err != nil {
		t.Fatal(err)
	}
	defer anonymous.Close()
	if _, err := anonymous.Store(tenant).GetProduct(ctx, "camiseta-basica"); commercedb.CodeOf(err) != codes.Unauthenticated {
		t.Fatalf("anonymous: %v", err)
	}

	// A store that does not exist.
	_, err = conn.Store("no-such-store").GetProduct(ctx, "x")
	if commercedb.CodeOf(err) != codes.NotFound {
		t.Fatalf("unknown store: %v", err)
	}
}

// TestSearchAgainstTheServer searches and counts facets on a real server,
// right after the writes they must see.
func TestSearchAgainstTheServer(t *testing.T) {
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
	tenant := fmt.Sprintf("sdk-search-%d", time.Now().UnixNano())
	if err := conn.CreateTenant(ctx, tenant); err != nil {
		t.Fatal(err)
	}
	store := conn.Store(tenant)

	cheap, dear := commercedb.BRL(29_90), commercedb.BRL(89_90)
	_, err = store.Apply(ctx, "setup",
		commercedb.PutCategory(commercedb.Category{ID: "roupas", Name: "Roupas", Slug: "roupas"}),
		commercedb.UpsertProduct(commercedb.Product{
			ID: "camiseta-basica", Status: commercedb.Active, Title: "Camiseta básica",
			Variants: []commercedb.Variant{{SKU: "CB-M", Price: &cheap}},
		}),
		commercedb.UpsertProduct(commercedb.Product{
			ID: "camiseta-polo", Status: commercedb.Active, Title: "Camiseta polo",
			Variants: []commercedb.Variant{{SKU: "CP-M", Price: &dear}},
		}),
		commercedb.UpsertProduct(commercedb.Product{
			ID: "caneca", Status: commercedb.Active, Title: "Caneca",
			Variants: []commercedb.Variant{{SKU: "CN-U", Price: &cheap}},
		}),
		commercedb.LinkCategory("camiseta-basica", "roupas", 0),
		commercedb.LinkCategory("camiseta-polo", "roupas", 1),
	)
	if err != nil {
		t.Fatal(err)
	}

	// Typing, priciest first: both T-shirts, and the mug is not one.
	page, err := store.Search(ctx, commercedb.SearchQuery{
		Text:   "camisetas pol",
		Facets: []*commercedb.Facet{commercedb.PriceBands("BRL", 50_00)},
		Sort:   commercedb.SortByHighestPrice("BRL"),
		Size:   10,
	})
	if err != nil {
		t.Fatal(err)
	}
	if page.GetTotal() != 1 || page.GetProducts()[0].GetId() != "camiseta-polo" {
		t.Fatalf("search for a polo found %v", page)
	}
	all, err := store.Search(ctx, commercedb.SearchQuery{
		Text: "camiseta ", Sort: commercedb.SortByHighestPrice("BRL"), Size: 10,
	})
	if err != nil {
		t.Fatal(err)
	}
	if ids := cardIDs(all.GetProducts()); fmt.Sprint(ids) != "[camiseta-polo camiseta-basica]" {
		t.Fatalf("priciest first: %v", ids)
	}

	// A new price is in the next search through this Store.
	if err := store.SetPrice(ctx, "CB-M", commercedb.BRL(99_90)); err != nil {
		t.Fatal(err)
	}
	all, err = store.Search(ctx, commercedb.SearchQuery{
		Text: "camiseta ", Sort: commercedb.SortByHighestPrice("BRL"), Size: 10,
	})
	if err != nil {
		t.Fatal(err)
	}
	if ids := cardIDs(all.GetProducts()); fmt.Sprint(ids) != "[camiseta-basica camiseta-polo]" {
		t.Fatalf("after the price change: %v", ids)
	}

	// Facet counts of the category: both products now cost 50.00 or more.
	counts, err := store.FacetCounts(ctx, commercedb.FacetQuery{
		Category: "roupas",
		Facets:   []*commercedb.Facet{commercedb.PriceBands("BRL", 50_00)},
	})
	if err != nil {
		t.Fatal(err)
	}
	bands := counts.GetFacets()[0].GetCounts()
	if counts.GetTotal() != 2 || bands[0].GetProducts() != 0 || bands[1].GetProducts() != 2 {
		t.Fatalf("counts %v", counts)
	}

	// A bad query is refused, and not retried.
	_, err = store.Search(ctx, commercedb.SearchQuery{Sort: commercedb.SortByCategoryRank(), Size: 10})
	var failure *commercedb.Error
	if !errors.As(err, &failure) || failure.Code != codes.InvalidArgument || failure.Retryable() {
		t.Fatalf("rank without a category: %v", err)
	}
}

func cardIDs(cards []*commercedb.ProductCard) []string {
	ids := make([]string, len(cards))
	for i, card := range cards {
		ids[i] = card.GetId()
	}
	return ids
}

// TestImportAgainstTheServer loads a catalog as an import, re-syncs it with
// one product changed and one gone, and replaces it.
func TestImportAgainstTheServer(t *testing.T) {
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
	tenant := fmt.Sprintf("sdk-import-%d", time.Now().UnixNano())
	if err := conn.CreateTenant(ctx, tenant); err != nil {
		t.Fatal(err)
	}
	store := conn.Store(tenant)

	catalog := func(products int, price uint64) []commercedb.Op {
		ops := []commercedb.Op{commercedb.PutCategory(commercedb.Category{ID: "c", Name: "C", Slug: "c"})}
		for i := range products {
			p := commercedb.BRL(price)
			id := fmt.Sprintf("p%03d", i)
			ops = append(ops,
				commercedb.UpsertProduct(commercedb.Product{
					ID: id, Status: commercedb.Active, Title: "Product " + id,
					Variants: []commercedb.Variant{{SKU: id + "-M", Price: &p}},
				}),
				commercedb.LinkCategory(id, "c", uint64(i)),
			)
		}
		return ops
	}

	result, err := store.Import(ctx, "monday", catalog(50, 19_90), commercedb.ImportOptions{ChunkSize: 15})
	if err != nil {
		t.Fatal(err)
	}
	if result.Chunks != 7 {
		t.Fatalf("101 operations in chunks of 15: %d chunks", result.Chunks)
	}
	page, err := store.GetProduct(ctx, "p049")
	if err != nil || page == nil || page.GetPriceFrom().GetAmountMinor() != 19_90 {
		t.Fatalf("after the import: %v, %v", page, err)
	}

	// Tuesday's dump: new prices, and p040 to p049 gone. A replace deletes them.
	result, err = store.Import(ctx, "tuesday", catalog(40, 17_90), commercedb.ImportOptions{Mode: commercedb.Replace})
	if err != nil {
		t.Fatal(err)
	}
	if result.Products != 40 || result.Deleted != 10 {
		t.Fatalf("replace: %+v", result)
	}
	if gone, err := store.GetProduct(ctx, "p045"); err != nil || gone != nil {
		t.Fatalf("p045 after the replace: %v, %v", gone, err)
	}
	if page, err := store.GetProduct(ctx, "p001"); err != nil || page.GetPriceFrom().GetAmountMinor() != 17_90 {
		t.Fatalf("p001 after the replace: %v, %v", page, err)
	}

	// The same import again replays every chunk and deletes nothing more.
	again, err := store.Import(ctx, "tuesday", catalog(40, 17_90), commercedb.ImportOptions{Mode: commercedb.Replace})
	if err != nil || again.Deleted != 0 {
		t.Fatalf("again: %+v, %v", again, err)
	}
}
