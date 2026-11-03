//! The storage substrate: ordered, durable key-value storage.
//!
//! Everything above this crate — shapes, indexes, the invalidation closure —
//! talks to storage only through the substrate trait, so the implementation
//! can change underneath without the layers above noticing. It starts as a
//! write-ahead log with an ordered in-memory index and grows into an LSM in
//! steps. See `DESIGN.md` §13 and `ROADMAP.md` M0.
