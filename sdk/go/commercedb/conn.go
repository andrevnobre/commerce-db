// Package commercedb is the Go client for commerce-db.
//
// It is a thin layer over the generated gRPC code in package commercev1,
// which stays available for anything this package does not cover. What it
// adds is what every caller would otherwise write around each call:
//
//   - One connection serves many stores: Dial once, then Conn.Store for
//     each tenant.
//   - Writes are atomic requests of operations (Store.Apply), with
//     one-operation shortcuts (Store.SetPrice, Store.AdjustStock, …).
//   - Every write is idempotent: a request without a key gets one, and the
//     SDK's own retries resend the same key, so a write applies at most
//     once however often the network fails.
//   - Read-your-writes by default: a Store remembers the newest version it
//     has seen and asks every read to be at least that fresh.
//   - Calls that failed with UNAVAILABLE are retried with backoff; every
//     error is an *Error carrying the gRPC code, the failed operation's
//     index and, for an oversell, the stock found.
//
// A minimal session:
//
//	conn, err := commercedb.Dial("127.0.0.1:50051", commercedb.WithToken(token))
//	store := conn.Store("loja-demo")
//	err = store.SetPrice(ctx, "CB-M", commercedb.BRL(49_90))
//	page, err := store.GetProduct(ctx, "camiseta-basica") // sees the new price
package commercedb

import (
	"context"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/status"

	pb "github.com/andrevnobre/commerce-db/sdk/go/commercev1"
)

// Conn is a connection to a commerce-db server, shared by every Store made
// from it. It is safe for concurrent use.
type Conn struct {
	cc         *grpc.ClientConn
	owned      bool
	storefront pb.StorefrontClient
	writes     pb.WritesClient
	admin      pb.AdminClient
	shapes     pb.ShapesClient
	attempts   int
	backoff    time.Duration
}

// An Option configures Dial.
type Option func(*settings)

type settings struct {
	dial     []grpc.DialOption
	conn     *grpc.ClientConn
	attempts int
	backoff  time.Duration
}

// WithDialOptions adds options to the gRPC connection, after the default
// of plaintext transport: pass credentials here once the server has them.
func WithDialOptions(options ...grpc.DialOption) Option {
	return func(s *settings) { s.dial = append(s.dial, options...) }
}

// WithToken sends token as the call's credential, `authorization: Bearer
// <token>`, on every call. Every call needs one: the server answers
// Unauthenticated without it. Ignored with WithConn, whose connection
// carries its own.
func WithToken(token string) Option {
	return func(s *settings) {
		s.dial = append(s.dial, grpc.WithPerRPCCredentials(bearer(token)))
	}
}

// bearer is a token as gRPC per-call credentials.
type bearer string

func (b bearer) GetRequestMetadata(context.Context, ...string) (map[string]string, error) {
	return map[string]string{"authorization": "Bearer " + string(b)}, nil
}

// RequireTransportSecurity is false: the server speaks plaintext, with
// TLS left to a proxy in front of it, which the caller reaches through
// WithDialOptions.
func (bearer) RequireTransportSecurity() bool { return false }

// WithConn uses an existing gRPC connection instead of dialing; Close then
// leaves it open.
func WithConn(cc *grpc.ClientConn) Option {
	return func(s *settings) { s.conn = cc }
}

// WithRetries sets how many times a call is attempted in all, at least 1,
// and the wait before the first retry, which doubles after each. The
// default is 3 attempts, 25ms apart at first.
func WithRetries(attempts int, backoff time.Duration) Option {
	return func(s *settings) {
		s.attempts = max(attempts, 1)
		s.backoff = backoff
	}
}

// Dial connects to the server at addr, such as "127.0.0.1:50051". The
// connection is made lazily, on the first call.
func Dial(addr string, options ...Option) (*Conn, error) {
	s := settings{attempts: 3, backoff: 25 * time.Millisecond}
	for _, option := range options {
		option(&s)
	}
	cc, owned := s.conn, false
	if cc == nil {
		dial := append([]grpc.DialOption{
			grpc.WithTransportCredentials(insecure.NewCredentials()),
		}, s.dial...)
		var err error
		if cc, err = grpc.NewClient(addr, dial...); err != nil {
			return nil, err
		}
		owned = true
	}
	return &Conn{
		cc:         cc,
		owned:      owned,
		storefront: pb.NewStorefrontClient(cc),
		writes:     pb.NewWritesClient(cc),
		admin:      pb.NewAdminClient(cc),
		shapes:     pb.NewShapesClient(cc),
		attempts:   s.attempts,
		backoff:    s.backoff,
	}, nil
}

// Close closes the connection, unless it came from WithConn.
func (c *Conn) Close() error {
	if !c.owned {
		return nil
	}
	return c.cc.Close()
}

// CreateTenant creates a store. It is not retried: a retry after a lost
// reply would find the name taken.
func (c *Conn) CreateTenant(ctx context.Context, name string) error {
	_, err := c.admin.CreateTenant(ctx, &pb.CreateTenantRequest{Name: name})
	return convert(err)
}

// retry runs call until it succeeds, fails with anything but UNAVAILABLE,
// runs out of attempts, or ctx ends. Callers make sure a repeated call is
// safe: reads are, and writes resend the same idempotency key.
func (c *Conn) retry(ctx context.Context, call func(context.Context) error) error {
	delay := c.backoff
	for attempt := 1; ; attempt++ {
		err := call(ctx)
		if err == nil || status.Code(err) != codes.Unavailable || attempt >= c.attempts {
			return err
		}
		timer := time.NewTimer(delay)
		select {
		case <-timer.C:
		case <-ctx.Done():
			timer.Stop()
			return err
		}
		delay *= 2
	}
}
