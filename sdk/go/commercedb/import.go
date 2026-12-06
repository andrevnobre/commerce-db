package commercedb

import (
	"context"
	"fmt"

	pb "github.com/andrevnobre/commerce-db/sdk/go/commercev1"
)

// ImportMode says what an import does with the products it does not
// mention.
type ImportMode int

// The import modes.
const (
	// Merge keeps them: the import adds and updates.
	Merge ImportMode = iota
	// Replace deletes them when the import finishes: the import is the
	// whole catalog. The SDK sends the number of distinct products it
	// upserted, and the server deletes nothing unless it saw exactly that
	// many, so an import cut short deletes nothing.
	Replace
)

// DefaultChunkSize is how many operations an import sends per chunk unless
// told otherwise.
const DefaultChunkSize = 100

// ImportOptions tune an import. The zero value merges, in chunks of
// DefaultChunkSize.
type ImportOptions struct {
	Mode ImportMode
	// Operations per chunk, 1 to 1000. Each chunk is one batch on the
	// server: bigger chunks import faster, and a storefront write may
	// wait behind one chunk's sync.
	ChunkSize int
}

// ImportResult is what a finished import did.
type ImportResult struct {
	Chunks uint64
	// Distinct products upserted; counted for a replace only.
	Products uint64
	// Products a replace deleted.
	Deleted uint64
	// Pass it to a read to see everything the import did.
	Version Version
}

// Import loads ops into the store as one import named id: a stream of
// chunks, each applied atomically at bulk priority, so that the server
// slows the import down before storefront writes when it falls behind.
// Every chunk is acknowledged once it is durable and the answers it
// changed are dropped.
//
// If the stream breaks, Import sends everything again from the start:
// each chunk's idempotency key is the import's id and its number, so the
// chunks already applied are replayed for free. Use a new id for a new
// import — tomorrow's re-sync — and the same id to retry this one.
func (s *Store) Import(ctx context.Context, id string, ops []Op, options ImportOptions) (*ImportResult, error) {
	size := options.ChunkSize
	if size == 0 {
		size = DefaultChunkSize
	}
	if size < 1 || size > 1000 {
		return nil, fmt.Errorf("commercedb: chunk size must be 1 to 1000, got %d", size)
	}
	mode := pb.ImportMode_IMPORT_MODE_MERGE
	var products *uint64
	if options.Mode == Replace {
		mode = pb.ImportMode_IMPORT_MODE_REPLACE
		distinct := map[string]struct{}{}
		for _, op := range ops {
			if product := op.op.GetUpsertProduct(); product != nil {
				distinct[product.ExternalId] = struct{}{}
			}
		}
		n := uint64(len(distinct))
		products = &n
	}
	var result *ImportResult
	err := s.conn.retry(ctx, func(ctx context.Context) (err error) {
		result, err = s.importOnce(ctx, id, mode, ops, size, products)
		return err
	})
	if err != nil {
		return nil, convert(err)
	}
	s.observe(result.Version)
	return result, nil
}

// importOnce sends one import stream, waiting for each chunk's ack before
// the next.
func (s *Store) importOnce(ctx context.Context, id string, mode pb.ImportMode, ops []Op, size int, products *uint64) (*ImportResult, error) {
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	stream, err := s.conn.writes.Import(ctx)
	if err != nil {
		return nil, err
	}
	start := &pb.ImportRequest{Message: &pb.ImportRequest_Start{Start: &pb.ImportStart{
		Tenant: s.tenant, ImportId: id, Mode: mode,
	}}}
	if err := stream.Send(start); err != nil {
		return nil, recvError(stream, err)
	}
	for begin := 0; begin < len(ops); begin += size {
		end := min(begin+size, len(ops))
		chunk := &pb.ImportRequest{Message: &pb.ImportRequest_Chunk{Chunk: &pb.ImportChunk{
			Ops: wire(ops[begin:end]),
		}}}
		if err := stream.Send(chunk); err != nil {
			return nil, recvError(stream, err)
		}
		answer, err := stream.Recv()
		if err != nil {
			return nil, err
		}
		if answer.GetChunk() == nil {
			return nil, fmt.Errorf("commercedb: expected a chunk ack, got %v", answer)
		}
	}
	finish := &pb.ImportRequest{Message: &pb.ImportRequest_Finish{Finish: &pb.ImportFinish{
		Products: products,
	}}}
	if err := stream.Send(finish); err != nil {
		return nil, recvError(stream, err)
	}
	answer, err := stream.Recv()
	if err != nil {
		return nil, err
	}
	done := answer.GetDone()
	if done == nil {
		return nil, fmt.Errorf("commercedb: expected the import's end, got %v", answer)
	}
	_ = stream.CloseSend()
	return &ImportResult{
		Chunks:   done.Chunks,
		Products: done.Products,
		Deleted:  done.Deleted,
		Version:  Version{done.Version},
	}, nil
}

// recvError is the server's reason when a send fails: gRPC reports a
// failed stream's status on the receiving side.
func recvError(stream pb.Writes_ImportClient, sendErr error) error {
	if _, err := stream.Recv(); err != nil {
		return err
	}
	return sendErr
}
