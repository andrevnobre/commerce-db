//! The storage layer: ordered, durable key-value storage.
//!
//! Everything above this crate — shapes, indexes, the invalidation closure —
//! talks to storage only through the storage trait, so the implementation can
//! change underneath without the layers above noticing. It starts as a
//! write-ahead log with an ordered in-memory index and grows into an LSM in
//! steps. See `docs/design.md` §13 and `docs/roadmap.md` M0.
