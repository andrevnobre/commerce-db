package commercedb

import "google.golang.org/protobuf/encoding/protowire"

// Version is a point in a store's history, from an Ack or a read. Pass it
// to AtLeast for a read that must see everything up to it, or keep it as
// bytes (Bytes, VersionFromBytes) to hand to another process. The zero
// Version is "no requirement".
type Version struct{ token []byte }

// Bytes is the version as the server sent it.
func (v Version) Bytes() []byte { return v.token }

// VersionFromBytes is a version kept with Bytes.
func VersionFromBytes(b []byte) Version { return Version{b} }

// IsZero reports whether v is the zero Version.
func (v Version) IsZero() bool { return len(v.token) == 0 }

// after reports whether v is newer than other.
//
// The protocol treats versions as opaque, and other clients must. This
// package ships with the server and is versioned with it, so it may read
// the token — a protobuf message whose field 1 is a sequence number — to
// keep the newest of several: acknowledgements of concurrent writes can
// arrive out of order. A token it cannot read counts as no version.
func (v Version) after(other Version) bool {
	return sequence(v.token) > sequence(other.token)
}

func sequence(token []byte) uint64 {
	for len(token) > 0 {
		number, kind, n := protowire.ConsumeTag(token)
		if n < 0 {
			return 0
		}
		token = token[n:]
		if number == 1 && kind == protowire.VarintType {
			seq, n := protowire.ConsumeVarint(token)
			if n < 0 {
				return 0
			}
			return seq
		}
		n = protowire.ConsumeFieldValue(number, kind, token)
		if n < 0 {
			return 0
		}
		token = token[n:]
	}
	return 0
}
