package commercedb

import (
	"context"

	"google.golang.org/grpc/codes"

	pb "github.com/andrevnobre/commerce-db/sdk/go/commercev1"
)

// Inspector is the inspection API, for operator tools: tenants, records,
// a record's stored keys, what an answer is made from, recent closures
// and statistics. Every call is logged by the server. Storefronts do not
// need it, which is why it is apart from Store. Answers are the generated
// messages.
type Inspector struct {
	conn   *Conn
	client pb.InspectionClient
}

// RecordKind is a kind of record an operator can list.
type RecordKind = pb.RecordKind

// The kinds of record.
const (
	ProductRecords   = pb.RecordKind_RECORD_KIND_PRODUCT
	CategoryRecords  = pb.RecordKind_RECORD_KIND_CATEGORY
	AttributeRecords = pb.RecordKind_RECORD_KIND_ATTRIBUTE
)

// Inspector returns the inspection API on this connection.
func (c *Conn) Inspector() *Inspector {
	return &Inspector{conn: c, client: pb.NewInspectionClient(c.cc)}
}

// ListTenants is every tenant's name.
func (i *Inspector) ListTenants(ctx context.Context) ([]string, error) {
	var resp *pb.ListTenantsResponse
	err := i.conn.retry(ctx, func(ctx context.Context) (err error) {
		resp, err = i.client.ListTenants(ctx, &pb.ListTenantsRequest{})
		return err
	})
	if err != nil {
		return nil, convert(err)
	}
	return resp.Names, nil
}

// ListRecords is a page of up to limit (1 to 100) records of one kind, by
// id, after `after`; pass the returned next as `after` for the next page,
// which is empty after the last.
func (i *Inspector) ListRecords(ctx context.Context, tenant string, kind RecordKind, after string, limit uint32) (records []*pb.RecordSummary, next string, err error) {
	var resp *pb.ListRecordsResponse
	err = i.conn.retry(ctx, func(ctx context.Context) (err error) {
		resp, err = i.client.ListRecords(ctx, &pb.ListRecordsRequest{Tenant: tenant, Kind: kind, After: after, Limit: limit})
		return err
	})
	if err != nil {
		return nil, "", convert(err)
	}
	return resp.Records, resp.Next, nil
}

// GetRecord is one record as the catalog holds it — drafts included, in
// the response's Record — with every one of its stored keys, decoded, in
// key order; nil if the record does not exist.
func (i *Inspector) GetRecord(ctx context.Context, tenant string, kind RecordKind, id string) (*pb.GetRecordResponse, error) {
	var resp *pb.GetRecordResponse
	err := i.conn.retry(ctx, func(ctx context.Context) (err error) {
		resp, err = i.client.GetRecord(ctx, &pb.GetRecordRequest{Tenant: tenant, Kind: kind, Id: id})
		return err
	})
	if err != nil {
		if err := convert(err); CodeOf(err) == codes.NotFound {
			return nil, nil
		}
		return nil, convert(err)
	}
	return resp, nil
}

// ExplainProduct is what a product page is made from.
func (i *Inspector) ExplainProduct(ctx context.Context, tenant, product string) (*pb.Explanation, error) {
	return i.explain(ctx, &pb.ExplainAnswerRequest{Tenant: tenant, Shape: &pb.ExplainAnswerRequest_GetProduct{
		GetProduct: &pb.GetProductRequest{Product: product},
	}})
}

// ExplainCategoryPage is what a page of a category listing is made from.
func (i *Inspector) ExplainCategoryPage(ctx context.Context, tenant, category string, page, size uint32) (*pb.Explanation, error) {
	return i.explain(ctx, &pb.ExplainAnswerRequest{Tenant: tenant, Shape: &pb.ExplainAnswerRequest_ListCategoryPage{
		ListCategoryPage: &pb.ListCategoryPageRequest{Category: category, Page: page, Size: size},
	}})
}

// ExplainRelatedBlock is what a related block is made from.
func (i *Inspector) ExplainRelatedBlock(ctx context.Context, tenant, product string, limit uint32) (*pb.Explanation, error) {
	return i.explain(ctx, &pb.ExplainAnswerRequest{Tenant: tenant, Shape: &pb.ExplainAnswerRequest_RelatedBlock{
		RelatedBlock: &pb.RelatedBlockRequest{Product: product, Limit: limit},
	}})
}

func (i *Inspector) explain(ctx context.Context, request *pb.ExplainAnswerRequest) (*pb.Explanation, error) {
	var resp *pb.Explanation
	err := i.conn.retry(ctx, func(ctx context.Context) (err error) {
		resp, err = i.client.ExplainAnswer(ctx, request)
		return err
	})
	return resp, convert(err)
}

// RecentClosures is the latest writes' closures, newest first.
func (i *Inspector) RecentClosures(ctx context.Context, tenant string, limit uint32) ([]*pb.Closure, error) {
	var resp *pb.RecentClosuresResponse
	err := i.conn.retry(ctx, func(ctx context.Context) (err error) {
		resp, err = i.client.RecentClosures(ctx, &pb.RecentClosuresRequest{Tenant: tenant, Limit: limit})
		return err
	})
	if err != nil {
		return nil, convert(err)
	}
	return resp.Closures, nil
}

// Stats is what the engine has done, with tenant's share if tenant is not
// empty.
func (i *Inspector) Stats(ctx context.Context, tenant string) (*pb.EngineStats, error) {
	var resp *pb.EngineStats
	err := i.conn.retry(ctx, func(ctx context.Context) (err error) {
		resp, err = i.client.GetStats(ctx, &pb.GetStatsRequest{Tenant: tenant})
		return err
	})
	return resp, convert(err)
}
