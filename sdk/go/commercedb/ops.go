package commercedb

import (
	pb "github.com/andrevnobre/commerce-db/sdk/go/commercev1"
)

// Op is one operation of a request, made by the functions below and
// applied by Store.Apply.
type Op struct{ op *pb.WriteOp }

func wire(ops []Op) []*pb.WriteOp {
	out := make([]*pb.WriteOp, len(ops))
	for i, op := range ops {
		out[i] = op.op
	}
	return out
}

// Price is an amount in a currency's minor unit: BRL 19.90 is 1990.
type Price struct {
	AmountMinor uint64
	// ISO 4217, such as "BRL".
	Currency string
}

// BRL is a price in Brazilian reais, in centavos: BRL(49_90) is R$ 49,90.
func BRL(centavos uint64) Price { return Price{AmountMinor: centavos, Currency: "BRL"} }

func (p Price) wire() *pb.Price { return &pb.Price{AmountMinor: p.AmountMinor, Currency: p.Currency} }

// Status is a product's lifecycle status. Only Active products are shown.
type Status int

// The statuses.
const (
	Draft Status = iota + 1
	Active
	Archived
)

func (s Status) wire() pb.Status {
	switch s {
	case Draft:
		return pb.Status_STATUS_DRAFT
	case Active:
		return pb.Status_STATUS_ACTIVE
	case Archived:
		return pb.Status_STATUS_ARCHIVED
	}
	return pb.Status_STATUS_UNSPECIFIED // refused by the server
}

// AttributeValue is one attribute's value, made by Enum, EnumSet,
// Integer, Bool or Text to match the attribute's kind.
type AttributeValue struct{ v *pb.AttributeValue }

// Enum is a value of an enum attribute: a declared value's name.
func Enum(name string) AttributeValue {
	return AttributeValue{&pb.AttributeValue{Value: &pb.AttributeValue_Enum{Enum: name}}}
}

// EnumSet is a value of an enum-set attribute.
func EnumSet(names ...string) AttributeValue {
	return AttributeValue{&pb.AttributeValue{Value: &pb.AttributeValue_EnumSet{EnumSet: &pb.EnumSet{Values: names}}}}
}

// Integer is a value of an integer attribute, scaled: with scale 2, 1.50
// is Integer(150).
func Integer(scaled int64) AttributeValue {
	return AttributeValue{&pb.AttributeValue{Value: &pb.AttributeValue_Integer{Integer: scaled}}}
}

// Bool is a value of a bool attribute.
func Bool(b bool) AttributeValue {
	return AttributeValue{&pb.AttributeValue{Value: &pb.AttributeValue_Bool{Bool: b}}}
}

// Text is a value of a text attribute.
func Text(s string) AttributeValue {
	return AttributeValue{&pb.AttributeValue{Value: &pb.AttributeValue_Text{Text: s}}}
}

// Attributes are attribute values by attribute name.
type Attributes map[string]AttributeValue

func (a Attributes) wire() map[string]*pb.AttributeValue {
	if len(a) == 0 {
		return nil
	}
	out := make(map[string]*pb.AttributeValue, len(a))
	for name, value := range a {
		out[name] = value.v
	}
	return out
}

// Product is a product as written: at least one variant.
type Product struct {
	ID          string
	Status      Status
	Title       string
	Description string
	// Shared by every variant unless a variant sets its own.
	Attributes Attributes
	Variants   []Variant
}

// Variant is a variant as written with its product.
type Variant struct {
	SKU        string
	Attributes Attributes
	// Nil keeps the current price.
	Price *Price
}

// Category is a category as written.
type Category struct {
	ID   string
	Name string
	Slug string
	// Empty for a root. Fixed once created: MoveCategory changes it.
	Parent string
	// Order among its siblings: lower comes first.
	Rank uint64
}

// AttributeKind is an attribute's type: EnumKind, EnumSetKind, BoolKind,
// TextKind, or IntegerKind(scale).
type AttributeKind struct {
	kind  pb.AttributeKind
	scale uint32
}

// The attribute kinds without a parameter.
var (
	EnumKind    = AttributeKind{kind: pb.AttributeKind_ATTRIBUTE_KIND_ENUM}
	EnumSetKind = AttributeKind{kind: pb.AttributeKind_ATTRIBUTE_KIND_ENUM_SET}
	BoolKind    = AttributeKind{kind: pb.AttributeKind_ATTRIBUTE_KIND_BOOL}
	TextKind    = AttributeKind{kind: pb.AttributeKind_ATTRIBUTE_KIND_TEXT}
)

// IntegerKind is an integer attribute with `scale` decimal places, at most
// 18.
func IntegerKind(scale uint32) AttributeKind {
	return AttributeKind{kind: pb.AttributeKind_ATTRIBUTE_KIND_INTEGER, scale: scale}
}

// UpsertProduct creates or replaces a product.
func UpsertProduct(p Product) Op {
	variants := make([]*pb.VariantInput, len(p.Variants))
	for i, v := range p.Variants {
		variants[i] = &pb.VariantInput{ExternalId: v.SKU, Attributes: v.Attributes.wire()}
		if v.Price != nil {
			variants[i].Price = v.Price.wire()
		}
	}
	return Op{&pb.WriteOp{Op: &pb.WriteOp_UpsertProduct{UpsertProduct: &pb.ProductInput{
		ExternalId:  p.ID,
		Status:      p.Status.wire(),
		Title:       p.Title,
		Description: p.Description,
		Attributes:  p.Attributes.wire(),
		Variants:    variants,
	}}}}
}

// DeleteProduct deletes a product with its variants and edges.
func DeleteProduct(product string) Op {
	return Op{&pb.WriteOp{Op: &pb.WriteOp_DeleteProduct{DeleteProduct: &pb.DeleteProduct{Product: product}}}}
}

// SetPrice sets a variant's price.
func SetPrice(sku string, price Price) Op {
	return Op{&pb.WriteOp{Op: &pb.WriteOp_SetPrice{SetPrice: &pb.SetPrice{Sku: sku, Price: price.wire()}}}}
}

// AdjustStock adds delta to a variant's stock; a decrease below zero fails
// the request.
func AdjustStock(sku string, delta int64) Op {
	return Op{&pb.WriteOp{Op: &pb.WriteOp_AdjustStock{AdjustStock: &pb.AdjustStock{Sku: sku, Delta: delta}}}}
}

// AdjustStockAllowingNegative is AdjustStock where a decrease may take the
// stock below zero: a correction from an ERP, a backorder.
func AdjustStockAllowingNegative(sku string, delta int64) Op {
	return Op{&pb.WriteOp{Op: &pb.WriteOp_AdjustStock{AdjustStock: &pb.AdjustStock{Sku: sku, Delta: delta, AllowNegative: true}}}}
}

// SetAvailability offers a variant for sale, or withdraws it.
func SetAvailability(sku string, available bool) Op {
	return Op{&pb.WriteOp{Op: &pb.WriteOp_SetAvailability{SetAvailability: &pb.SetAvailability{Sku: sku, Available: available}}}}
}

// PutCategory creates a category or updates its name, slug and rank.
func PutCategory(c Category) Op {
	input := &pb.CategoryInput{ExternalId: c.ID, Name: c.Name, Slug: c.Slug, Rank: c.Rank}
	if c.Parent != "" {
		input.Parent = &c.Parent
	}
	return Op{&pb.WriteOp{Op: &pb.WriteOp_PutCategory{PutCategory: input}}}
}

// MoveCategory moves a category with its subtree under parent, or to the
// roots if parent is empty.
func MoveCategory(category, parent string) Op {
	move := &pb.MoveCategory{Category: category}
	if parent != "" {
		move.Parent = &parent
	}
	return Op{&pb.WriteOp{Op: &pb.WriteOp_MoveCategory{MoveCategory: move}}}
}

// DeleteCategory deletes a category that has no children.
func DeleteCategory(category string) Op {
	return Op{&pb.WriteOp{Op: &pb.WriteOp_DeleteCategory{DeleteCategory: &pb.DeleteCategory{Category: category}}}}
}

// DefineAttribute declares an attribute.
func DefineAttribute(name string, kind AttributeKind) Op {
	return Op{&pb.WriteOp{Op: &pb.WriteOp_DefineAttribute{DefineAttribute: &pb.DefineAttribute{Name: name, Kind: kind.kind, Scale: kind.scale}}}}
}

// AddEnumValue adds a value to an enum or enum-set attribute.
func AddEnumValue(attribute, value string) Op {
	return Op{&pb.WriteOp{Op: &pb.WriteOp_AddEnumValue{AddEnumValue: &pb.AddEnumValue{Attribute: attribute, Value: value}}}}
}

// RenameEnumValue renames an enum value.
func RenameEnumValue(attribute, from, to string) Op {
	return Op{&pb.WriteOp{Op: &pb.WriteOp_RenameEnumValue{RenameEnumValue: &pb.RenameEnumValue{Attribute: attribute, From: from, To: to}}}}
}

// LinkCategory puts a product directly in a category at rank, or moves it
// to rank there.
func LinkCategory(product, category string, rank uint64) Op {
	return Op{&pb.WriteOp{Op: &pb.WriteOp_LinkCategory{LinkCategory: &pb.LinkCategory{Product: product, Category: category, Rank: rank}}}}
}

// UnlinkCategory takes a product out of a category.
func UnlinkCategory(product, category string) Op {
	return Op{&pb.WriteOp{Op: &pb.WriteOp_UnlinkCategory{UnlinkCategory: &pb.UnlinkCategory{Product: product, Category: category}}}}
}

// LinkRelated shows `shown` in product's related block at position.
func LinkRelated(product, shown string, position uint64) Op {
	return Op{&pb.WriteOp{Op: &pb.WriteOp_LinkRelated{LinkRelated: &pb.LinkRelated{Product: product, Shown: shown, Position: position}}}}
}

// UnlinkRelated stops showing `shown` in product's related block.
func UnlinkRelated(product, shown string) Op {
	return Op{&pb.WriteOp{Op: &pb.WriteOp_UnlinkRelated{UnlinkRelated: &pb.UnlinkRelated{Product: product, Shown: shown}}}}
}
