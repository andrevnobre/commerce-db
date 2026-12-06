//! Bulk import: a store's catalog loaded as a stream of chunks.
//!
//! Each chunk is one request — one batch, one sync, one closure — applied
//! at [`Priority::Bulk`], so the storage slows it down before typed writes
//! when it falls behind. A chunk's idempotency key is the import's id and
//! the chunk's number, so an import sent again from the start after a
//! broken stream replays the chunks already applied, applying nothing,
//! and goes on from the first that was not.
//!
//! A re-sync that sends a mostly unchanged catalog writes only what
//! changed: the write path leaves out every write whose value is already
//! stored. In [`ImportMode::Replace`], products the import did not mention
//! are deleted when it finishes — but only when the client says how many
//! products it sent and that is how many the import saw, so that a dump
//! cut short deletes nothing. The decisions are in `docs/design.md` §7,
//! *Bulk import*.

use std::ops::Bound;

use keys::TenantId;
use sha2::{Digest, Sha256};
use storage::{Priority, Storage};

use crate::catalog::check_name;
use crate::layout;
use crate::model::{Request, Version, WriteOp};
use crate::record::RecordType;
use crate::writes::Applied;
use crate::{Catalog, Error, MAX_NAME_LEN, Result, stored};

/// Most operations in one chunk: what one batch holds, and what a typed
/// write may have to wait behind.
pub const MAX_CHUNK_OPS: usize = 1_000;

/// Products deleted per batch when a replace finishes.
const DELETE_CHUNK: usize = 100;

/// How an import treats the products it does not mention.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImportMode {
    /// They are kept: the import adds and updates.
    #[default]
    Merge,
    /// They are deleted when the import finishes: the import is the whole
    /// catalog.
    Replace,
}

/// An import under way: what [`Catalog::import_chunk`] and
/// [`Catalog::finish_import`] need to know about it.
#[derive(Debug)]
pub struct Import {
    tenant: TenantId,
    id: String,
    mode: ImportMode,
    chunks: u64,
    /// One bit per product id the import upserted, for a replace.
    seen: Vec<u64>,
    seen_count: u64,
}

/// What a finished import did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportSummary {
    /// Chunks received.
    pub chunks: u64,
    /// Distinct products the import upserted.
    pub products: u64,
    /// Products a replace deleted.
    pub deleted: u64,
    /// A version at which everything the import did is visible.
    pub version: Version,
}

impl Import {
    fn mark(&mut self, product: u64) {
        let (word, bit) = ((product / 64) as usize, product % 64);
        if self.seen.len() <= word {
            self.seen.resize(word + 1, 0);
        }
        if self.seen[word] & (1 << bit) == 0 {
            self.seen[word] |= 1 << bit;
            self.seen_count += 1;
        }
    }

    fn saw(&self, product: u64) -> bool {
        let (word, bit) = ((product / 64) as usize, product % 64);
        self.seen.get(word).is_some_and(|w| w & (1 << bit) != 0)
    }

    /// Chunks received so far.
    pub fn chunks(&self) -> u64 {
        self.chunks
    }
}

impl<S: Storage> Catalog<S> {
    /// Starts an import into `tenant`. `id` names it: sent again with the
    /// same id, an import replays the chunks already applied.
    pub fn begin_import(&self, tenant: TenantId, id: &str, mode: ImportMode) -> Result<Import> {
        check_name("import id", id)?;
        // Room for "/delete/" and a chunk number in the keys built from it.
        if id.len() > MAX_NAME_LEN - 30 {
            return Err(Error::Invalid(format!(
                "import id must be at most {} bytes, got {}",
                MAX_NAME_LEN - 30,
                id.len()
            )));
        }
        Ok(Import {
            tenant,
            id: id.to_owned(),
            mode,
            chunks: 0,
            seen: Vec::new(),
            seen_count: 0,
        })
    }

    /// Applies the next chunk of `import`: its operations as one request,
    /// at bulk priority, keyed by the import and the chunk's number. Once
    /// it returns, the chunk is durable and no read gets an answer it
    /// changed.
    pub fn import_chunk(&self, import: &mut Import, ops: Vec<WriteOp>) -> Result<Applied> {
        if ops.len() > MAX_CHUNK_OPS {
            return Err(Error::Invalid(format!(
                "a chunk holds at most {MAX_CHUNK_OPS} operations, got {}",
                ops.len()
            )));
        }
        import.chunks += 1;
        let request = Request {
            idempotency_key: format!("{}/{}", import.id, import.chunks),
            ops,
        };
        let applied = self.apply_tracked_with(import.tenant, &request, Priority::Bulk)?;
        if import.mode == ImportMode::Replace {
            let reader = self.read(import.tenant)?;
            for op in &request.ops {
                if let WriteOp::UpsertProduct(product) = op
                    && let Some(id) = reader.view.product_id(&product.external_id)?
                {
                    import.mark(id);
                }
            }
        }
        Ok(applied)
    }

    /// Finishes `import`. A merge has nothing left to do. A replace first
    /// checks that `products`, what the client says it sent, is how many
    /// distinct products the import upserted — a dump cut short fails here
    /// and deletes nothing — then deletes every product it did not
    /// mention, in batches at bulk priority.
    pub fn finish_import(&self, import: Import, products: Option<u64>) -> Result<ImportSummary> {
        let mut summary = ImportSummary {
            chunks: import.chunks,
            products: import.seen_count,
            deleted: 0,
            version: self.read(import.tenant)?.version()?,
        };
        if import.mode == ImportMode::Merge {
            return Ok(summary);
        }
        match products {
            Some(declared) if declared == import.seen_count => {}
            declared => {
                return Err(Error::Invalid(format!(
                    "a replace deletes what it did not see, so it must see every product: \
                     the client says {}, the import saw {}; nothing was deleted",
                    declared.map_or("nothing".to_owned(), |n| n.to_string()),
                    import.seen_count
                )));
            }
        }

        let tenant = import.tenant;
        let all = layout::all_of(tenant, RecordType::ProductByExternalId);
        let mut start = all.start().clone();
        loop {
            let reader = self.read(tenant)?;
            let range = storage::KeyRange::new(start, all.end().clone());
            let page = reader.view.scan_limit(&range, DELETE_CHUNK * 10)?;
            let Some((last, _)) = page.last() else {
                break;
            };
            start = Bound::Excluded(last.clone());
            let mut doomed = Vec::new();
            for (_, value) in &page {
                let id = stored::decode::<stored::IdRef>(value)?.id;
                if !import.saw(id) {
                    doomed.push(reader.view.header(id)?.external_id);
                }
            }
            drop(reader);
            for chunk in doomed.chunks(DELETE_CHUNK) {
                // Named by what it deletes: a finish run again replays the
                // batches it already applied, and a different batch gets a
                // key of its own.
                let mut hash = Sha256::new();
                for product in chunk {
                    hash.update(product.as_bytes());
                    hash.update([0]);
                }
                let digest: String = hash.finalize()[..8]
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                let request = Request {
                    idempotency_key: format!("{}/delete/{digest}", import.id),
                    ops: chunk
                        .iter()
                        .map(|product| WriteOp::DeleteProduct {
                            product: product.clone(),
                        })
                        .collect(),
                };
                let applied = self.apply_tracked_with(tenant, &request, Priority::Bulk)?;
                summary.deleted += chunk.len() as u64;
                summary.version = applied.ack.version;
            }
        }
        Ok(summary)
    }
}
