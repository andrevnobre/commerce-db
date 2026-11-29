package commercedb

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"sync"

	pb "github.com/andrevnobre/commerce-db/sdk/go/commercev1"
)

// A Store is one tenant on a connection: every call made through it names
// that tenant. It remembers the newest version it has seen, from writes
// and reads alike, and by default asks every read to be at least that
// fresh, so a read after a write through the same Store sees the write.
// It is safe for concurrent use.
type Store struct {
	conn           *Conn
	tenant         string
	readYourWrites bool

	mu   sync.Mutex
	seen Version
}

// A StoreOption configures Conn.Store.
type StoreOption func(*Store)

// WithoutReadYourWrites stops reads from asking to see the Store's own
// writes; AtLeast still works per call.
func WithoutReadYourWrites() StoreOption {
	return func(s *Store) { s.readYourWrites = false }
}

// Store returns the store named tenant on this connection. It is cheap:
// make one per tenant, or one per user session for read-your-writes per
// session.
func (c *Conn) Store(tenant string, options ...StoreOption) *Store {
	s := &Store{conn: c, tenant: tenant, readYourWrites: true}
	for _, option := range options {
		option(s)
	}
	return s
}

// Tenant is the store's name.
func (s *Store) Tenant() string { return s.tenant }

// Seen is the newest version this Store has seen: pass it to another
// process's AtLeast to have it see this one's writes.
func (s *Store) Seen() Version {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.seen
}

func (s *Store) observe(v Version) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if v.after(s.seen) {
		s.seen = v
	}
}

// ---- Reads ------------------------------------------------------------------

// A ReadOption configures one read.
type ReadOption func(*Version)

// AtLeast asks a read to see every write up to v, such as a version from
// another process's write.
func AtLeast(v Version) ReadOption {
	return func(floor *Version) {
		if v.after(*floor) {
			*floor = v
		}
	}
}

func (s *Store) floor(options []ReadOption) []byte {
	var floor Version
	if s.readYourWrites {
		floor = s.Seen()
	}
	for _, option := range options {
		option(&floor)
	}
	return floor.token
}

// The read answers, as the server sends them.
type (
	// ProductView is a product page.
	ProductView = pb.ProductView
	// VariantView is a variant on a product page.
	VariantView = pb.VariantView
	// CategoryPage is a page of a category listing.
	CategoryPage = pb.CategoryPage
	// ProductCard is a product in a listing or a related block.
	ProductCard = pb.ProductCard
)

// GetProduct reads a product page. It is nil, with no error, when the
// product does not exist or a storefront does not show it.
func (s *Store) GetProduct(ctx context.Context, product string, options ...ReadOption) (*ProductView, error) {
	var resp *pb.GetProductResponse
	err := s.conn.retry(ctx, func(ctx context.Context) (err error) {
		resp, err = s.conn.storefront.GetProduct(ctx, &pb.GetProductRequest{
			Tenant: s.tenant, Product: product, AtLeast: s.floor(options),
		})
		return err
	})
	if err != nil {
		return nil, convert(err)
	}
	s.observe(Version{resp.Version})
	return resp.GetProduct(), nil
}

// ListCategoryPage reads page `page` (from 0) of `size` (1 to 100)
// products directly in a category. It is nil when the category does not
// exist.
func (s *Store) ListCategoryPage(ctx context.Context, category string, page, size uint32, options ...ReadOption) (*CategoryPage, error) {
	var resp *pb.ListCategoryPageResponse
	err := s.conn.retry(ctx, func(ctx context.Context) (err error) {
		resp, err = s.conn.storefront.ListCategoryPage(ctx, &pb.ListCategoryPageRequest{
			Tenant: s.tenant, Category: category, Page: page, Size: size, AtLeast: s.floor(options),
		})
		return err
	})
	if err != nil {
		return nil, convert(err)
	}
	s.observe(Version{resp.Version})
	return resp.GetPage(), nil
}

// RelatedBlock reads the first `limit` (1 to 100) products a product's
// related block shows. It is nil when the product is not shown, and empty
// when it is shown but its block shows nothing.
func (s *Store) RelatedBlock(ctx context.Context, product string, limit uint32, options ...ReadOption) ([]*ProductCard, error) {
	var resp *pb.RelatedBlockResponse
	err := s.conn.retry(ctx, func(ctx context.Context) (err error) {
		resp, err = s.conn.storefront.RelatedBlock(ctx, &pb.RelatedBlockRequest{
			Tenant: s.tenant, Product: product, Limit: limit, AtLeast: s.floor(options),
		})
		return err
	})
	if err != nil {
		return nil, convert(err)
	}
	s.observe(Version{resp.Version})
	if resp.Related == nil {
		return nil, nil
	}
	if resp.Related.Products == nil {
		return []*ProductCard{}, nil
	}
	return resp.Related.Products, nil
}

// ---- Writes -----------------------------------------------------------------

// Ack is what an applied request returns.
type Ack struct {
	// Version is the request's version: reads at it or later see it.
	Version Version
	// Replayed is set when the key had already been applied: nothing was
	// applied this time, and Results are the original ones.
	Replayed bool
	// Results has one entry per operation, in order.
	Results []Result
}

// Result is what one operation did.
type Result struct {
	// Kind says which of the fields below means something.
	Kind ResultKind
	// Stock is the stock after an AdjustStock.
	Stock int64
	// Unlinked is whether an Unlink removed an edge.
	Unlinked bool
}

// ResultKind is what kind of Result an operation gave.
type ResultKind int

// The kinds of Result.
const (
	Done ResultKind = iota
	Created
	Updated
	StockLevel
	UnlinkResult
)

// Apply applies ops as one request: all of them or none, in order, each
// seeing what the earlier ones wrote. key identifies the change for
// retries — an order id, say — and is sent again unchanged by the SDK's
// own retries; an empty key gets a random one, which protects against
// those retries but not against the caller's own.
func (s *Store) Apply(ctx context.Context, key string, ops ...Op) (*Ack, error) {
	if key == "" {
		key = newKey()
	}
	request := &pb.ApplyRequest{Tenant: s.tenant, IdempotencyKey: key, Ops: wire(ops)}
	var ack *pb.Ack
	err := s.conn.retry(ctx, func(ctx context.Context) (err error) {
		ack, err = s.conn.writes.Apply(ctx, request)
		return err
	})
	if err != nil {
		return nil, convert(err)
	}
	version := Version{ack.Version}
	s.observe(version)
	results := make([]Result, len(ack.Results))
	for i, result := range ack.Results {
		switch r := result.Result.(type) {
		case *pb.OpResult_Created:
			results[i] = Result{Kind: Created}
		case *pb.OpResult_Updated:
			results[i] = Result{Kind: Updated}
		case *pb.OpResult_Stock:
			results[i] = Result{Kind: StockLevel, Stock: r.Stock}
		case *pb.OpResult_Unlinked:
			results[i] = Result{Kind: UnlinkResult, Unlinked: r.Unlinked}
		default:
			results[i] = Result{Kind: Done}
		}
	}
	return &Ack{Version: version, Replayed: ack.Replayed, Results: results}, nil
}

// SetPrice sets a variant's price.
func (s *Store) SetPrice(ctx context.Context, sku string, price Price) error {
	_, err := s.Apply(ctx, "", SetPrice(sku, price))
	return err
}

// AdjustStock adds delta to a variant's stock and returns the new stock.
// A decrease below zero fails with an *Error whose InsufficientStock says
// what was there.
func (s *Store) AdjustStock(ctx context.Context, sku string, delta int64) (int64, error) {
	ack, err := s.Apply(ctx, "", AdjustStock(sku, delta))
	if err != nil {
		return 0, err
	}
	return ack.Results[0].Stock, nil
}

// SetAvailability offers a variant for sale, or withdraws it.
func (s *Store) SetAvailability(ctx context.Context, sku string, available bool) error {
	_, err := s.Apply(ctx, "", SetAvailability(sku, available))
	return err
}

// UpsertProduct creates or replaces a product.
func (s *Store) UpsertProduct(ctx context.Context, product Product) error {
	_, err := s.Apply(ctx, "", UpsertProduct(product))
	return err
}

// DeleteProduct deletes a product with its variants and edges.
func (s *Store) DeleteProduct(ctx context.Context, product string) error {
	_, err := s.Apply(ctx, "", DeleteProduct(product))
	return err
}

// newKey is a random idempotency key, 128 bits.
func newKey() string {
	var bytes [16]byte
	if _, err := rand.Read(bytes[:]); err != nil {
		panic("commercedb: no randomness: " + err.Error())
	}
	return "sdk-" + hex.EncodeToString(bytes[:])
}
