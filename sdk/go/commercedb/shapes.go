package commercedb

import (
	"context"
	"fmt"
	"math/big"

	pb "github.com/andrevnobre/commerce-db/sdk/go/commercev1"
)

// Registered shapes: a provider's own reads, written in the shape
// language (docs/shapes.md) and registered per tenant.

type (
	// ShapeInfo is a shape as validated or registered: its parameters and
	// their types, its columns, and whether its answers are kept.
	ShapeInfo = pb.ShapeInfo
	// ShapeColumn is one column of a registered shape's rows.
	ShapeColumn = pb.ShapeColumn
)

// AttributeRecord is one attribute of a tenant's schema: its type and,
// for enums, every value in the order they were added.
type AttributeRecord = pb.AttributeRecord

// ListShapes lists every shape a tenant can be asked: the built-in ones
// first, then those registered for it, by name, each with the method that
// calls it (Method) and, for registered ones that no longer compile, why
// (Problems). Needs the read role.
func (c *Conn) ListShapes(ctx context.Context, tenant string) ([]*ShapeInfo, error) {
	var resp *pb.ListShapesResponse
	err := c.retry(ctx, func(ctx context.Context) (err error) {
		resp, err = c.shapes.ListShapes(ctx, &pb.ListShapesRequest{Tenant: tenant})
		return err
	})
	if err != nil {
		return nil, convert(err)
	}
	return resp.Shapes, nil
}

// GetSchema reads a tenant's attributes, by name: what a filter, a facet
// or a shape may name. Needs the read role.
func (c *Conn) GetSchema(ctx context.Context, tenant string) ([]*AttributeRecord, error) {
	var resp *pb.GetSchemaResponse
	err := c.retry(ctx, func(ctx context.Context) (err error) {
		resp, err = c.shapes.GetSchema(ctx, &pb.GetSchemaRequest{Tenant: tenant})
		return err
	})
	if err != nil {
		return nil, convert(err)
	}
	return resp.Attributes, nil
}

// ValidateShape checks a DEFINE SHAPE statement for a tenant, writing
// nothing: what registering it would make, or an *Error whose
// ShapeProblems say why it would be refused. Needs the validate role.
func (c *Conn) ValidateShape(ctx context.Context, tenant, text string) (*ShapeInfo, error) {
	var info *ShapeInfo
	err := c.retry(ctx, func(ctx context.Context) (err error) {
		info, err = c.shapes.ValidateShape(ctx, &pb.ValidateShapeRequest{Tenant: tenant, Text: text})
		return err
	})
	return info, convert(err)
}

// RegisterShape registers a shape for a tenant, replacing one of the same
// name; its earlier version's kept answers are dropped. Registering the
// same text again only makes a new version, so it is retried. Needs the
// register role.
func (c *Conn) RegisterShape(ctx context.Context, tenant, text string) (*ShapeInfo, error) {
	var info *ShapeInfo
	err := c.retry(ctx, func(ctx context.Context) (err error) {
		info, err = c.shapes.RegisterShape(ctx, &pb.RegisterShapeRequest{Tenant: tenant, Text: text})
		return err
	})
	return info, convert(err)
}

// DropShape drops a tenant's shape and its kept answers; NotFound if it
// has none by that name. Needs the register role.
func (c *Conn) DropShape(ctx context.Context, tenant, name string) error {
	return convert(c.retry(ctx, func(ctx context.Context) error {
		_, err := c.shapes.DropShape(ctx, &pb.DropShapeRequest{Tenant: tenant, Name: name})
		return err
	}))
}

// Value is a value for a registered shape's parameter: built by TextArg,
// IntArg, BoolArg, TextsArg and FiltersArg, of the parameter's type.
type Value = pb.Value

// Params are a call's values, by parameter name.
type Params map[string]*Value

// TextArg is a value for a text parameter: an id, an enum value, words.
func TextArg(s string) *Value { return &Value{Kind: &pb.Value_Text{Text: s}} }

// IntArg is a value for an integer parameter: a size, a page, minor units
// of a price, or an integer attribute's scaled value (75 for 0.75 at
// scale 2).
func IntArg(n int64) *Value { return &Value{Kind: &pb.Value_Integer{Integer: n}} }

// BoolArg is a value for a bool parameter.
func BoolArg(b bool) *Value { return &Value{Kind: &pb.Value_Boolean{Boolean: b}} }

// TextsArg is a value for a list-of-text parameter: enum values for IN.
func TextsArg(values ...string) *Value {
	return &Value{Kind: &pb.Value_TextList{TextList: &pb.TextList{Values: values}}}
}

// FiltersArg is a value for a filters parameter: what a shopper ticked.
func FiltersArg(filters ...*Filter) *Value {
	return &Value{Kind: &pb.Value_Filters{Filters: &pb.FilterList{Filters: filters}}}
}

// Decimal is an integer attribute's value, exactly: Units / 10^Scale.
type Decimal struct {
	Units int64
	Scale uint32
}

// String writes it with its decimals: {75 2} is "0.75".
func (d Decimal) String() string {
	return new(big.Rat).SetFrac(big.NewInt(d.Units), new(big.Int).Exp(big.NewInt(10), big.NewInt(int64(d.Scale)), nil)).FloatString(int(d.Scale))
}

// Rows is a registered shape's answer.
type Rows struct {
	// Found is false when what the shape starts from doesn't exist: the
	// product or category it names, or a product not shown.
	Found bool
	// Columns name what each row holds, in order.
	Columns []*ShapeColumn
	// Rows hold, per column, a string, a []string, a Decimal, a bool, a
	// Price, or nil when the product has no value there.
	Rows [][]any
	// HasNext says a later page has rows; always false with LIMIT.
	HasNext bool
	// ShapeVersion is the registration that answered.
	ShapeVersion uint64
}

// Get is row i's value in the column named column, or nil.
func (r *Rows) Get(i int, column string) any {
	for j, c := range r.Columns {
		if c.Name == column {
			return r.Rows[i][j]
		}
	}
	return nil
}

// Call answers a registered shape with params, one per parameter, by
// name. A missing, unknown or mistyped value fails with InvalidArgument
// naming the parameter; a shape the tenant hasn't registered with
// NotFound.
func (s *Store) Call(ctx context.Context, shape string, params Params, options ...ReadOption) (*Rows, error) {
	var resp *pb.CallResponse
	err := s.conn.retry(ctx, func(ctx context.Context) (err error) {
		resp, err = s.conn.storefront.Call(ctx, &pb.CallRequest{
			Tenant: s.tenant, Shape: shape, Params: params, AtLeast: s.floor(options),
		})
		return err
	})
	if err != nil {
		return nil, convert(err)
	}
	s.observe(Version{resp.Version})
	rows := &Rows{
		Found:        resp.Found,
		Columns:      resp.Columns,
		Rows:         make([][]any, len(resp.Rows)),
		HasNext:      resp.HasNext,
		ShapeVersion: resp.ShapeVersion,
	}
	for i, row := range resp.Rows {
		rows.Rows[i] = make([]any, len(row.Cells))
		for j, cell := range row.Cells {
			v, err := cellOut(cell)
			if err != nil {
				return nil, err
			}
			rows.Rows[i][j] = v
		}
	}
	return rows, nil
}

func cellOut(cell *pb.Cell) (any, error) {
	switch v := cell.GetValue().(type) {
	case nil:
		return nil, nil
	case *pb.Cell_Text:
		return v.Text, nil
	case *pb.Cell_TextList:
		return v.TextList.GetValues(), nil
	case *pb.Cell_Decimal:
		return Decimal{Units: v.Decimal.GetUnits(), Scale: v.Decimal.GetScale()}, nil
	case *pb.Cell_Boolean:
		return v.Boolean, nil
	case *pb.Cell_Money:
		return Price{AmountMinor: v.Money.GetAmountMinor(), Currency: v.Money.GetCurrency()}, nil
	default:
		return nil, fmt.Errorf("commerce-db: a cell of an unknown kind %T", v)
	}
}
