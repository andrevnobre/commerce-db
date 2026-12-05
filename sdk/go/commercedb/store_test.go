package commercedb_test

import (
	"context"
	"errors"
	"net"
	"sync"
	"testing"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/status"
	"google.golang.org/grpc/test/bufconn"
	"google.golang.org/protobuf/encoding/protowire"

	"github.com/andrevnobre/commerce-db/sdk/go/commercedb"
	pb "github.com/andrevnobre/commerce-db/sdk/go/commercev1"
)

// token is a version as the server encodes it: field 1, the sequence.
func token(seq uint64) []byte {
	b := protowire.AppendTag(nil, 1, protowire.VarintType)
	return protowire.AppendVarint(b, seq)
}

// fake records what the SDK sends and answers from a script.
type fake struct {
	pb.UnimplementedStorefrontServer
	pb.UnimplementedWritesServer

	mu          sync.Mutex
	applies     []*pb.ApplyRequest
	reads       []*pb.GetProductRequest
	searches    []*pb.SearchProductsRequest
	counts      []*pb.FacetCountsRequest
	unavailable int      // fail this many calls with UNAVAILABLE first
	ackSeqs     []uint64 // the versions of successive acks
	readSeq     uint64
	fail        error // fail every Apply with this
}

func (f *fake) Apply(_ context.Context, r *pb.ApplyRequest) (*pb.Ack, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.applies = append(f.applies, r)
	if f.unavailable > 0 {
		f.unavailable--
		return nil, status.Error(codes.Unavailable, "try again")
	}
	if f.fail != nil {
		return nil, f.fail
	}
	var seq uint64 = 1
	if len(f.ackSeqs) > 0 {
		seq, f.ackSeqs = f.ackSeqs[0], f.ackSeqs[1:]
	}
	results := make([]*pb.OpResult, len(r.Ops))
	for i, op := range r.Ops {
		if adjust := op.GetAdjustStock(); adjust != nil {
			results[i] = &pb.OpResult{Result: &pb.OpResult_Stock{Stock: 10 + adjust.Delta}}
		} else {
			results[i] = &pb.OpResult{Result: &pb.OpResult_Done{Done: &pb.Done{}}}
		}
	}
	return &pb.Ack{Results: results, Version: token(seq)}, nil
}

func (f *fake) GetProduct(_ context.Context, r *pb.GetProductRequest) (*pb.GetProductResponse, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.reads = append(f.reads, r)
	if f.unavailable > 0 {
		f.unavailable--
		return nil, status.Error(codes.Unavailable, "try again")
	}
	return &pb.GetProductResponse{Product: &pb.ProductView{Id: r.Product}, Version: token(f.readSeq)}, nil
}

// connect serves f in memory and connects the SDK to it.
func connect(t *testing.T, f *fake) *commercedb.Conn {
	t.Helper()
	listener := bufconn.Listen(1 << 20)
	server := grpc.NewServer()
	pb.RegisterStorefrontServer(server, f)
	pb.RegisterWritesServer(server, f)
	go server.Serve(listener)
	t.Cleanup(server.Stop)
	cc, err := grpc.NewClient("passthrough:///fake",
		grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) {
			return listener.DialContext(ctx)
		}),
		grpc.WithTransportCredentials(insecure.NewCredentials()))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { cc.Close() })
	conn, err := commercedb.Dial("", commercedb.WithConn(cc), commercedb.WithRetries(3, time.Millisecond))
	if err != nil {
		t.Fatal(err)
	}
	return conn
}

func TestAWriteRetriedAfterUnavailableKeepsItsKey(t *testing.T) {
	f := &fake{unavailable: 2}
	store := connect(t, f).Store("loja")
	if err := store.SetPrice(context.Background(), "CB-M", commercedb.BRL(49_90)); err != nil {
		t.Fatal(err)
	}
	if len(f.applies) != 3 {
		t.Fatalf("attempts: %d, want 3", len(f.applies))
	}
	key := f.applies[0].IdempotencyKey
	if key == "" {
		t.Fatal("no idempotency key")
	}
	for _, r := range f.applies {
		if r.IdempotencyKey != key {
			t.Fatalf("a retry changed the key: %q then %q", key, r.IdempotencyKey)
		}
	}
	price := f.applies[0].Ops[0].GetSetPrice()
	if price.Sku != "CB-M" || price.Price.AmountMinor != 4990 || price.Price.Currency != "BRL" {
		t.Fatalf("sent %v", price)
	}
}

func TestEachWriteGetsItsOwnKeyAndAnExplicitKeyIsKept(t *testing.T) {
	f := &fake{}
	store := connect(t, f).Store("loja")
	ctx := context.Background()
	store.SetPrice(ctx, "A", commercedb.BRL(1))
	store.SetPrice(ctx, "A", commercedb.BRL(1))
	store.Apply(ctx, "pedido-1001", commercedb.AdjustStock("A", -1))
	if f.applies[0].IdempotencyKey == f.applies[1].IdempotencyKey {
		t.Fatal("two writes shared a generated key")
	}
	if f.applies[2].IdempotencyKey != "pedido-1001" {
		t.Fatalf("key %q", f.applies[2].IdempotencyKey)
	}
}

func TestGivingUpReturnsARetryableError(t *testing.T) {
	f := &fake{unavailable: 10}
	store := connect(t, f).Store("loja")
	err := store.SetPrice(context.Background(), "A", commercedb.BRL(1))
	var e *commercedb.Error
	if !errors.As(err, &e) || !e.Retryable() {
		t.Fatalf("err %v, want a retryable *Error", err)
	}
	if len(f.applies) != 3 {
		t.Fatalf("attempts: %d, want 3", len(f.applies))
	}
}

func TestReadsAskForTheNewestVersionTheStoreHasSeen(t *testing.T) {
	// Two concurrent writes acknowledged out of order: 7, then 5.
	f := &fake{ackSeqs: []uint64{7, 5}, readSeq: 3}
	store := connect(t, f).Store("loja")
	ctx := context.Background()
	store.SetPrice(ctx, "A", commercedb.BRL(1))
	store.SetPrice(ctx, "B", commercedb.BRL(1))
	if _, err := store.GetProduct(ctx, "p1"); err != nil {
		t.Fatal(err)
	}
	if got := string(f.reads[0].AtLeast); got != string(token(7)) {
		t.Fatalf("at_least %x, want the version of the newer write", got)
	}
	if got := store.Seen().Bytes(); string(got) != string(token(7)) {
		t.Fatalf("seen %x; an older read must not move it back", got)
	}
}

func TestReadYourWritesCanBeTurnedOffAndAtLeastStillWorks(t *testing.T) {
	f := &fake{ackSeqs: []uint64{7}}
	store := connect(t, f).Store("loja", commercedb.WithoutReadYourWrites())
	ctx := context.Background()
	store.SetPrice(ctx, "A", commercedb.BRL(1))
	store.GetProduct(ctx, "p1")
	store.GetProduct(ctx, "p1", commercedb.AtLeast(commercedb.VersionFromBytes(token(9))))
	if len(f.reads[0].AtLeast) != 0 {
		t.Fatalf("at_least %x, want none", f.reads[0].AtLeast)
	}
	if string(f.reads[1].AtLeast) != string(token(9)) {
		t.Fatalf("at_least %x, want the one asked for", f.reads[1].AtLeast)
	}
}

func TestAnOversellComesBackTypedAndIsNotRetried(t *testing.T) {
	index := uint32(1)
	st, err := status.New(codes.FailedPrecondition, `operation 1: insufficient stock for "CB-M": 2 in stock`).
		WithDetails(&pb.ErrorDetail{
			OpIndex: &index,
			Reason:  &pb.ErrorDetail_InsufficientStock{InsufficientStock: &pb.InsufficientStock{Sku: "CB-M", Stock: 2}},
		})
	if err != nil {
		t.Fatal(err)
	}
	f := &fake{fail: st.Err()}
	store := connect(t, f).Store("loja")
	_, err = store.Apply(context.Background(), "pedido-1",
		commercedb.AdjustStock("CB-P", -1), commercedb.AdjustStock("CB-M", -5))
	var e *commercedb.Error
	if !errors.As(err, &e) {
		t.Fatalf("err %v, want *Error", err)
	}
	if e.Code != codes.FailedPrecondition || e.Retryable() || e.OpIndex != 1 {
		t.Fatalf("got %+v", e)
	}
	if e.InsufficientStock == nil || *e.InsufficientStock != (commercedb.InsufficientStock{SKU: "CB-M", Stock: 2}) {
		t.Fatalf("insufficient stock %+v", e.InsufficientStock)
	}
	if len(f.applies) != 1 {
		t.Fatalf("attempts: %d, want 1", len(f.applies))
	}
	if commercedb.CodeOf(err) != codes.FailedPrecondition || commercedb.CodeOf(nil) != codes.OK {
		t.Fatal("CodeOf")
	}
}

func TestEveryCallNamesItsStoresTenant(t *testing.T) {
	f := &fake{}
	conn := connect(t, f)
	ctx := context.Background()
	conn.Store("loja-a").SetPrice(ctx, "A", commercedb.BRL(1))
	conn.Store("loja-b").GetProduct(ctx, "p1")
	if f.applies[0].Tenant != "loja-a" || f.reads[0].Tenant != "loja-b" {
		t.Fatalf("tenants %q, %q", f.applies[0].Tenant, f.reads[0].Tenant)
	}
}

func TestOperationsReachTheWireAsWritten(t *testing.T) {
	f := &fake{}
	store := connect(t, f).Store("loja")
	price := commercedb.BRL(49_90)
	_, err := store.Apply(context.Background(), "setup",
		commercedb.PutCategory(commercedb.Category{ID: "camisetas", Name: "Camisetas", Slug: "camisetas", Parent: "roupas"}),
		commercedb.UpsertProduct(commercedb.Product{
			ID: "p1", Status: commercedb.Active, Title: "Camiseta",
			Attributes: commercedb.Attributes{"material": commercedb.EnumSet("algodão")},
			Variants:   []commercedb.Variant{{SKU: "p1-M", Attributes: commercedb.Attributes{"size": commercedb.Enum("M")}, Price: &price}},
		}),
		commercedb.LinkCategory("p1", "camisetas", 3),
		commercedb.UnlinkRelated("p1", "p2"),
		commercedb.DefineAttribute("weight", commercedb.IntegerKind(2)),
		commercedb.MoveCategory("camisetas", ""),
	)
	if err != nil {
		t.Fatal(err)
	}
	ops := f.applies[0].Ops
	if c := ops[0].GetPutCategory(); c.GetParent() != "roupas" || c.ExternalId != "camisetas" {
		t.Fatalf("category %v", c)
	}
	p := ops[1].GetUpsertProduct()
	if p.Status != pb.Status_STATUS_ACTIVE || p.Variants[0].Price.AmountMinor != 4990 ||
		p.Variants[0].Attributes["size"].GetEnum() != "M" ||
		p.Attributes["material"].GetEnumSet().Values[0] != "algodão" {
		t.Fatalf("product %v", p)
	}
	if l := ops[2].GetLinkCategory(); l.Rank != 3 || l.Category != "camisetas" {
		t.Fatalf("link %v", l)
	}
	if u := ops[3].GetUnlinkRelated(); u.Shown != "p2" {
		t.Fatalf("unlink %v", u)
	}
	if d := ops[4].GetDefineAttribute(); d.Kind != pb.AttributeKind_ATTRIBUTE_KIND_INTEGER || d.Scale != 2 {
		t.Fatalf("define %v", d)
	}
	if m := ops[5].GetMoveCategory(); m.Parent != nil {
		t.Fatalf("move to the roots sent parent %q", m.GetParent())
	}
}

func (f *fake) SearchProducts(_ context.Context, r *pb.SearchProductsRequest) (*pb.SearchProductsResponse, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.searches = append(f.searches, r)
	return &pb.SearchProductsResponse{Page: &pb.SearchPage{Total: 1}, Version: token(f.readSeq)}, nil
}

func (f *fake) FacetCounts(_ context.Context, r *pb.FacetCountsRequest) (*pb.FacetCountsResponse, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.counts = append(f.counts, r)
	return &pb.FacetCountsResponse{Result: &pb.FacetCountsResult{Total: 2}, Version: token(f.readSeq)}, nil
}

func TestSearchesAndCountsReachTheWireAsBuiltAndReadTheirWrites(t *testing.T) {
	f := &fake{ackSeqs: []uint64{9}}
	store := connect(t, f).Store("acme")
	ctx := context.Background()
	if err := store.SetPrice(ctx, "p1-M", commercedb.BRL(1990)); err != nil {
		t.Fatal(err)
	}
	page, err := store.Search(ctx, commercedb.SearchQuery{
		Text:    "camiseta azu",
		Filters: []*commercedb.Filter{commercedb.Values("size", "M", "G"), commercedb.PriceUpTo("BRL", 5000)},
		Facets:  []*commercedb.Facet{commercedb.ValuesFacet("size"), commercedb.PriceBands("BRL", 5000, 10000)},
		Sort:    commercedb.SortByLowestPrice("BRL"),
		Size:    24,
	})
	if err != nil || page.GetTotal() != 1 {
		t.Fatalf("page %v, err %v", page, err)
	}
	counts, err := store.FacetCounts(ctx, commercedb.FacetQuery{
		Category: "roupas",
		Filters:  []*commercedb.Filter{commercedb.IntegerBetween("weight", -5, 150)},
		Facets:   []*commercedb.Facet{commercedb.IntegerBands("weight", 0, 100)},
	})
	if err != nil || counts.GetTotal() != 2 {
		t.Fatalf("counts %v, err %v", counts, err)
	}

	search := f.searches[0]
	if search.Category != nil {
		t.Errorf("an empty category went out as %q", *search.Category)
	}
	if got := search.Filters[0].GetValues().GetValues(); len(got) != 2 || got[1] != "G" {
		t.Errorf("values filter %v", got)
	}
	price := search.Filters[1].GetPrice()
	if price.Min != nil || price.GetMax() != 5000 {
		t.Errorf("price range %v: an open minimum must be absent, not 0", price)
	}
	if search.Sort.GetPriceLowest().GetCurrency() != "BRL" {
		t.Errorf("sort %v", search.Sort)
	}
	weight := f.counts[0].Filters[0].GetInteger()
	if weight.GetMin() != -5 || weight.GetMax() != 150 {
		t.Errorf("integer range %v", weight)
	}
	// Both reads ask to see the write before them.
	for _, floor := range [][]byte{search.AtLeast, f.counts[0].AtLeast} {
		if string(floor) != string(token(9)) {
			t.Errorf("read asked for %v, want the write's version", floor)
		}
	}
}
