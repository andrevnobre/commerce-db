package commercedb

import (
	"errors"
	"fmt"
	"time"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	pb "github.com/andrevnobre/commerce-db/sdk/go/commercev1"
)

// Error is a call the server refused or could not complete.
type Error struct {
	// Code says what to do next: Unavailable is worth retrying (the SDK
	// already did); InvalidArgument, NotFound, AlreadyExists and
	// FailedPrecondition fail the same way again.
	Code codes.Code
	// Message is the server's explanation, for people.
	Message string
	// OpIndex is the failed operation's position in its request, or -1.
	OpIndex int
	// InsufficientStock is set when a stock decrease would have gone below
	// zero.
	InsufficientStock *InsufficientStock
	// TenantSuspended is set when the call's tenant is suspended.
	TenantSuspended bool
	// QuotaExceeded is set when the tenant is over a quota
	// (ResourceExhausted).
	QuotaExceeded *QuotaExceeded
	// ShapeProblems are why a shape's text was refused (InvalidArgument),
	// or why a registered shape no longer compiles (FailedPrecondition):
	// each with its line and column, why, and what to write instead.
	ShapeProblems []*ShapeProblem
}

// ShapeProblem is one problem with a shape's text.
type ShapeProblem = pb.ShapeProblem

// QuotaExceeded says which quota a call went over.
type QuotaExceeded struct {
	// Quota is pb.Quota_QUOTA_WRITE_RATE or pb.Quota_QUOTA_STORED_BYTES.
	Quota pb.Quota
	// RetryAfter is how long to wait before sending the same call again;
	// 0 when waiting alone will not help.
	RetryAfter time.Duration
}

// InsufficientStock is what an oversell found.
type InsufficientStock struct {
	SKU string
	// Stock is the stock before the refused decrease.
	Stock int64
}

func (e *Error) Error() string {
	return fmt.Sprintf("commerce-db: %s: %s", e.Code, e.Message)
}

// Retryable reports whether the same call may succeed later.
func (e *Error) Retryable() bool { return e.Code == codes.Unavailable }

// CodeOf is err's gRPC code: codes.OK for nil, codes.Unknown for an error
// that did not come from the server.
func CodeOf(err error) codes.Code {
	if err == nil {
		return codes.OK
	}
	var e *Error
	if errors.As(err, &e) {
		return e.Code
	}
	return codes.Unknown
}

// convert turns a gRPC error into an *Error, reading the server's
// ErrorDetail from the status details.
func convert(err error) error {
	if err == nil {
		return nil
	}
	st, ok := status.FromError(err)
	if !ok {
		return err
	}
	e := &Error{Code: st.Code(), Message: st.Message(), OpIndex: -1}
	for _, detail := range st.Details() {
		d, ok := detail.(*pb.ErrorDetail)
		if !ok {
			continue
		}
		if d.OpIndex != nil {
			e.OpIndex = int(d.GetOpIndex())
		}
		if stock := d.GetInsufficientStock(); stock != nil {
			e.InsufficientStock = &InsufficientStock{SKU: stock.Sku, Stock: stock.Stock}
		}
		if d.GetTenantSuspended() != nil {
			e.TenantSuspended = true
		}
		if refused := d.GetShapeRefused(); refused != nil {
			e.ShapeProblems = refused.GetProblems()
		}
		if q := d.GetQuotaExceeded(); q != nil {
			e.QuotaExceeded = &QuotaExceeded{
				Quota:      q.GetQuota(),
				RetryAfter: time.Duration(q.GetRetryAfterMs()) * time.Millisecond,
			}
		}
	}
	return e
}
