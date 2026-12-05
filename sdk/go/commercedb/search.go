package commercedb

import (
	"context"

	pb "github.com/andrevnobre/commerce-db/sdk/go/commercev1"
)

// Filters, facets and sorts are the wire's own messages; build them with
// the functions below rather than by hand.
type (
	// Filter narrows facet counts and searches: built by Values, PriceUpTo,
	// IntegerBetween and their kin.
	Filter = pb.Filter
	// Facet is what to count: built by ValuesFacet, IntegerBands and
	// PriceBands.
	Facet = pb.Facet
	// Sort is a search's order: built by SortByRelevance and its kin.
	Sort = pb.Sort
	// FacetCountsResult is the answer to FacetCounts.
	FacetCountsResult = pb.FacetCountsResult
	// SearchPage is the answer to Search.
	SearchPage = pb.SearchPage
	// FacetResult is one facet's counts, in the request's order.
	FacetResult = pb.FacetResult
	// FacetCount is how many products a value or band would leave.
	FacetCount = pb.FacetCount
)

// Values passes variants whose attribute has any of values ("true" and
// "false" for a bool).
func Values(attribute string, values ...string) *Filter {
	return &Filter{Filter: &pb.Filter_Values{Values: &pb.ValuesFilter{Attribute: attribute, Values: values}}}
}

// PriceBetween passes variants priced in currency from min to max
// inclusive, in minor units.
func PriceBetween(currency string, min, max uint64) *Filter {
	return priceRange(currency, &min, &max)
}

// PriceFrom passes variants priced in currency at min or more.
func PriceFrom(currency string, min uint64) *Filter { return priceRange(currency, &min, nil) }

// PriceUpTo passes variants priced in currency at max or less.
func PriceUpTo(currency string, max uint64) *Filter { return priceRange(currency, nil, &max) }

func priceRange(currency string, min, max *uint64) *Filter {
	return &Filter{Filter: &pb.Filter_Price{Price: &pb.PriceRange{Currency: currency, Min: min, Max: max}}}
}

// IntegerBetween passes variants whose integer attribute, as stored
// (scaled), is from min to max inclusive.
func IntegerBetween(attribute string, min, max int64) *Filter {
	return integerRange(attribute, &min, &max)
}

// IntegerFrom passes variants whose integer attribute is min or more.
func IntegerFrom(attribute string, min int64) *Filter { return integerRange(attribute, &min, nil) }

// IntegerUpTo passes variants whose integer attribute is max or less.
func IntegerUpTo(attribute string, max int64) *Filter { return integerRange(attribute, nil, &max) }

func integerRange(attribute string, min, max *int64) *Filter {
	return &Filter{Filter: &pb.Filter_Integer{Integer: &pb.IntegerRange{Attribute: attribute, Min: min, Max: max}}}
}

// ValuesFacet counts each value of an enum, enum set or bool attribute.
func ValuesFacet(attribute string) *Facet {
	return &Facet{Facet: &pb.Facet_Values{Values: &pb.ValuesFacet{Attribute: attribute}}}
}

// IntegerBands counts the bands an integer attribute's boundaries cut:
// below the first, from each to just below the next, from the last up.
func IntegerBands(attribute string, boundaries ...int64) *Facet {
	return &Facet{Facet: &pb.Facet_Integer{Integer: &pb.IntegerBands{Attribute: attribute, Boundaries: boundaries}}}
}

// PriceBands counts the bands of prices in currency that boundaries cut,
// in minor units.
func PriceBands(currency string, boundaries ...uint64) *Facet {
	return &Facet{Facet: &pb.Facet_Price{Price: &pb.PriceBands{Currency: currency, Boundaries: boundaries}}}
}

// SortByRelevance orders by match score; without text, newest first.
func SortByRelevance() *Sort { return &Sort{Sort: &pb.Sort_Relevance{Relevance: &pb.Relevance{}}} }

// SortByNewest orders the most recently created first.
func SortByNewest() *Sort { return &Sort{Sort: &pb.Sort_Newest{Newest: &pb.Newest{}}} }

// SortByLowestPrice orders by the lowest price in currency among the
// variants that matched; products without one last.
func SortByLowestPrice(currency string) *Sort {
	return &Sort{Sort: &pb.Sort_PriceLowest{PriceLowest: &pb.PriceLowest{Currency: currency}}}
}

// SortByHighestPrice orders by the highest price in currency among the
// variants that matched; products without one last.
func SortByHighestPrice(currency string) *Sort {
	return &Sort{Sort: &pb.Sort_PriceHighest{PriceHighest: &pb.PriceHighest{Currency: currency}}}
}

// SortByCategoryRank orders the category's own products by its order,
// then its subcategories' products. The search must name a category.
func SortByCategoryRank() *Sort {
	return &Sort{Sort: &pb.Sort_CategoryRank{CategoryRank: &pb.CategoryRank{}}}
}

// FacetQuery is what FacetCounts counts.
type FacetQuery struct {
	// Category is the category, with its subcategories.
	Category string
	// Filters must all pass, on one variant; at most one per attribute and
	// one for price.
	Filters []*Filter
	// Facets are counted each against every filter but its own.
	Facets []*Facet
	// OnlyPurchasable counts only variants that can be bought.
	OnlyPurchasable bool
}

// FacetCounts counts, for each facet, how many products of a category and
// its subcategories carry each value under the filters. It is nil when the
// category does not exist.
func (s *Store) FacetCounts(ctx context.Context, query FacetQuery, options ...ReadOption) (*FacetCountsResult, error) {
	var resp *pb.FacetCountsResponse
	err := s.conn.retry(ctx, func(ctx context.Context) (err error) {
		resp, err = s.conn.storefront.FacetCounts(ctx, &pb.FacetCountsRequest{
			Tenant:          s.tenant,
			Category:        query.Category,
			Filters:         query.Filters,
			Facets:          query.Facets,
			OnlyPurchasable: query.OnlyPurchasable,
			AtLeast:         s.floor(options),
		})
		return err
	})
	if err != nil {
		return nil, convert(err)
	}
	s.observe(Version{resp.Version})
	return resp.GetResult(), nil
}

// SearchQuery is what Search looks for.
type SearchQuery struct {
	// Text is what the shopper typed: every word must match, and a last
	// word not followed by a space is a prefix. Empty searches everything.
	Text string
	// Category limits the search to a category and its subcategories;
	// empty searches the whole catalog.
	Category string
	// Filters and Facets as in FacetQuery; facets are counted over the
	// result.
	Filters []*Filter
	Facets  []*Facet
	// OnlyPurchasable keeps only variants that can be bought.
	OnlyPurchasable bool
	// Sort is the order; nil is relevance.
	Sort *Sort
	// Page, from 0, of Size (1 to 100) products.
	Page, Size uint32
}

// Search finds the products whose text has every word typed, narrowed by
// the filters, in order, a page at a time, with facet counts over the
// result. It is nil when the query names a category that does not exist.
func (s *Store) Search(ctx context.Context, query SearchQuery, options ...ReadOption) (*SearchPage, error) {
	var category *string
	if query.Category != "" {
		category = &query.Category
	}
	var resp *pb.SearchProductsResponse
	err := s.conn.retry(ctx, func(ctx context.Context) (err error) {
		resp, err = s.conn.storefront.SearchProducts(ctx, &pb.SearchProductsRequest{
			Tenant:          s.tenant,
			Text:            query.Text,
			Category:        category,
			Filters:         query.Filters,
			Facets:          query.Facets,
			OnlyPurchasable: query.OnlyPurchasable,
			Sort:            query.Sort,
			Page:            query.Page,
			Size:            query.Size,
			AtLeast:         s.floor(options),
		})
		return err
	})
	if err != nil {
		return nil, convert(err)
	}
	s.observe(Version{resp.Version})
	return resp.GetPage(), nil
}
