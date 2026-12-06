package commercedb

import (
	"errors"
	"fmt"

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
	}
	return e
}
