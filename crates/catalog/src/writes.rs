//! Requests: typed operations applied together, at most once per
//! idempotency key.
//!
//! A request runs under its tenant's write lock, in one [`Tx`]:
//!
//! 1. If its idempotency key holds an outcome younger than
//!    [`IDEMPOTENCY_WINDOW`], that outcome is the answer — or a conflict, if
//!    the key was used for other operations — and nothing is applied.
//! 2. Otherwise the operations apply in order, each seeing what the earlier
//!    ones wrote. The first failure fails the request, which writes nothing.
//! 3. The batch holds the operations' writes, the outcome under the key, the
//!    key's entry in the time index, and the removal of up to
//!    [`GC_PER_WRITE`] expired keys.
//!
//! Only successes are kept: a failed request changed nothing, so running it
//! again cannot apply anything twice. Like every write, a request reports
//! what it changed, as [`Tag`]s, to the catalog's
//! [`Observer`](crate::Observer) before it returns, under the lock;
//! [`Catalog::apply_tracked`] returns them too.

use std::collections::BTreeSet;

use keys::TenantId;
use sha2::{Digest, Sha256};
use storage::{Priority, Snapshot, Storage};

use crate::catalog::{Tx, check_name};
use crate::model::{
    Ack, AttributeKind, AttributeValue, Attributes, IDEMPOTENCY_WINDOW, Link, OpResult, Request,
    Status, Tag, Unlink, Version, WriteOp,
};
use crate::{Catalog, Error, Result, attributes, categories, layout, products, stored};

/// Most expired idempotency keys one request removes. A request adds one
/// key, so collection keeps up and catches up after a burst.
pub(crate) const GC_PER_WRITE: usize = 16;

impl<S: Storage> Catalog<S> {
    /// Applies a request: every operation or none, and at most once per
    /// idempotency key within [`IDEMPOTENCY_WINDOW`].
    ///
    /// A retry with the same key and operations returns the original
    /// results with [`Ack::replayed`] set, and applies nothing. Its version
    /// is the current one rather than the original's: the original's is not
    /// known when the outcome is written, in the same batch as the change,
    /// and any later version shows the change too.
    ///
    /// An operation's failure is returned as [`Error::Op`] with its index.
    pub fn apply(&self, tenant: TenantId, request: &Request) -> Result<Ack> {
        self.apply_tracked(tenant, request)
            .map(|applied| applied.ack)
    }

    /// [`Catalog::apply`], also returning the [`Tag`]s of what the request
    /// changed: what a materialized answer must be dropped for. A replay
    /// changes nothing.
    pub fn apply_tracked(&self, tenant: TenantId, request: &Request) -> Result<Applied> {
        self.apply_tracked_with(tenant, request, Priority::Normal)
    }

    /// [`Catalog::apply_tracked`], at `priority`. A bulk load passes
    /// [`Priority::Bulk`], so that when the storage falls behind it is
    /// slowed down before typed writes are.
    pub fn apply_tracked_with(
        &self,
        tenant: TenantId,
        request: &Request,
        priority: Priority,
    ) -> Result<Applied> {
        check_name("idempotency key", &request.idempotency_key)?;
        if request.ops.is_empty() {
            return Err(Error::Invalid(
                "a request needs at least one operation".into(),
            ));
        }
        let fingerprint = fingerprint(&request.ops);
        let now = self.now();
        let window = IDEMPOTENCY_WINDOW.as_secs();
        let id = request.idempotency_key.as_str();

        let written = self.write_versioned_with(tenant, priority, |tx| {
            let tenant = tx.view.tenant();
            let key = layout::idempotency(tenant, id);
            if let Some(record) = tx.view.get::<stored::IdempotencyRecord>(&key)? {
                if now < record.created_at.saturating_add(window) {
                    if record.fingerprint != fingerprint {
                        return Err(Error::IdempotencyConflict(id.to_owned()));
                    }
                    let results = record
                        .results
                        .iter()
                        .map(op_result)
                        .collect::<Result<_>>()?;
                    return Ok((results, true));
                }
                // Expired: the request applies again, and its new outcome
                // replaces this one.
                tx.delete(layout::idempotency_by_time(tenant, record.created_at, id))?;
            }

            let mut results = Vec::with_capacity(request.ops.len());
            for (index, op) in request.ops.iter().enumerate() {
                let result = apply_op(tx, op).map_err(|error| Error::Op {
                    index,
                    source: Box::new(error),
                })?;
                results.push(result);
            }

            if let Some(oldest_valid) = now.checked_sub(window) {
                collect_expired(tx, oldest_valid + 1)?;
            }
            tx.put(
                key,
                &stored::IdempotencyRecord {
                    fingerprint: fingerprint.to_vec(),
                    created_at: now,
                    results: results
                        .iter()
                        .map(|&result| stored_result(result))
                        .collect(),
                },
            )?;
            tx.put_empty(layout::idempotency_by_time(tenant, now, id))?;
            Ok((results, false))
        })?;
        let (results, replayed) = written.result;
        Ok(Applied {
            ack: Ack {
                results,
                version: Version(written.seq),
                replayed,
            },
            changed: written.changed,
        })
    }
}

/// An applied request and what it changed. Made by
/// [`Catalog::apply_tracked`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    /// What the client is told.
    pub ack: Ack,
    /// The tags of everything the request changed, as of
    /// [`Ack::version`]. Empty for a replay.
    pub changed: BTreeSet<Tag>,
}

fn apply_op<Sn: Snapshot>(tx: &mut Tx<'_, Sn>, op: &WriteOp) -> Result<OpResult> {
    let done = |()| OpResult::Done;
    match op {
        WriteOp::UpsertProduct(input) => products::put_product(tx, input),
        WriteOp::DeleteProduct { product } => products::delete_product(tx, product).map(done),
        WriteOp::SetPrice { sku, price } => products::set_price(tx, sku, price).map(done),
        WriteOp::AdjustStock {
            sku,
            delta,
            allow_negative,
        } => products::adjust_stock(tx, sku, *delta, *allow_negative).map(OpResult::Stock),
        WriteOp::SetAvailability { sku, available } => {
            products::set_availability(tx, sku, *available).map(done)
        }
        WriteOp::PutCategory(input) => categories::put_category(tx, input).map(done),
        WriteOp::MoveCategory { category, parent } => {
            categories::move_category(tx, category, parent.as_deref()).map(done)
        }
        WriteOp::DeleteCategory { category } => categories::delete_category(tx, category).map(done),
        WriteOp::DefineAttribute { name, kind } => {
            attributes::define_attribute(tx, name, *kind).map(done)
        }
        WriteOp::AddEnumValue { attribute, value } => {
            attributes::add_enum_value(tx, attribute, value).map(done)
        }
        WriteOp::RenameEnumValue {
            attribute,
            from,
            to,
        } => attributes::rename_enum_value(tx, attribute, from, to).map(done),
        WriteOp::Link(Link::InCategory {
            product,
            category,
            rank,
        }) => categories::link_category(tx, product, category, *rank).map(done),
        WriteOp::Link(Link::RelatedTo {
            product,
            shown,
            position,
        }) => products::link_related(tx, product, shown, *position).map(done),
        WriteOp::Unlink(Unlink::InCategory { product, category }) => {
            categories::unlink_category(tx, product, category).map(OpResult::Unlinked)
        }
        WriteOp::Unlink(Unlink::RelatedTo { product, shown }) => {
            products::unlink_related(tx, product, shown).map(OpResult::Unlinked)
        }
    }
}

/// Removes up to [`GC_PER_WRITE`] idempotency keys created before `cutoff`,
/// oldest first.
fn collect_expired<Sn: Snapshot>(tx: &mut Tx<'_, Sn>, cutoff: u64) -> Result<()> {
    let tenant = tx.view.tenant();
    let range = layout::idempotency_created_before(tenant, cutoff);
    for (entry, _) in tx.view.scan_limit(&range, GC_PER_WRITE)? {
        let (created_at, id) = layout::decode_idempotency_by_time(tenant, &entry)?;
        let key = layout::idempotency(tenant, &id);
        // A newer outcome under the same key replaced this one's entry when
        // it was written, so this check only guards against a stale entry.
        if let Some(record) = tx.view.get::<stored::IdempotencyRecord>(&key)?
            && record.created_at == created_at
        {
            tx.delete(key)?;
        }
        tx.delete(entry.to_vec())?;
    }
    Ok(())
}

fn stored_result(result: OpResult) -> stored::OpResult {
    let outcome = match result {
        OpResult::Done => stored::Outcome::Done(true),
        OpResult::Created => stored::Outcome::Created(true),
        OpResult::Updated => stored::Outcome::Updated(true),
        OpResult::Stock(stock) => stored::Outcome::Stock(stock),
        OpResult::Unlinked(removed) => stored::Outcome::Unlinked(removed),
    };
    stored::OpResult {
        outcome: Some(outcome),
    }
}

fn op_result(result: &stored::OpResult) -> Result<OpResult> {
    Ok(match result.outcome {
        Some(stored::Outcome::Done(_)) => OpResult::Done,
        Some(stored::Outcome::Created(_)) => OpResult::Created,
        Some(stored::Outcome::Updated(_)) => OpResult::Updated,
        Some(stored::Outcome::Stock(stock)) => OpResult::Stock(stock),
        Some(stored::Outcome::Unlinked(removed)) => OpResult::Unlinked(removed),
        None => return Err(Error::Corruption("stored result has no outcome".into())),
    })
}

/// SHA-256 of a canonical encoding of `ops`: every field in a fixed order,
/// each variant behind its own tag, every string and list behind its
/// length, so two different requests never encode alike.
///
/// The encoding is part of the stored format: an outcome written by one
/// version is compared against a retry handled by the next. Changing it
/// makes retries within the window fail as conflicts, so it starts with a
/// format number to change instead.
pub(crate) fn fingerprint(ops: &[WriteOp]) -> [u8; 32] {
    let mut canon = Canon(Sha256::new());
    canon.u64(1); // format
    canon.u64(ops.len() as u64);
    for op in ops {
        canon.op(op);
    }
    canon.0.finalize().into()
}

struct Canon(Sha256);

impl Canon {
    fn u64(&mut self, value: u64) {
        self.0.update(value.to_be_bytes());
    }

    fn i64(&mut self, value: i64) {
        self.0.update(value.to_be_bytes());
    }

    fn bool(&mut self, value: bool) {
        self.0.update([u8::from(value)]);
    }

    fn str(&mut self, value: &str) {
        self.u64(value.len() as u64);
        self.0.update(value.as_bytes());
    }

    fn opt_str(&mut self, value: Option<&str>) {
        self.bool(value.is_some());
        if let Some(value) = value {
            self.str(value);
        }
    }

    fn attributes(&mut self, attributes: &Attributes) {
        self.u64(attributes.len() as u64);
        for (name, value) in attributes {
            self.str(name);
            match value {
                AttributeValue::Enum(value) => {
                    self.u64(1);
                    self.str(value);
                }
                AttributeValue::EnumSet(values) => {
                    self.u64(2);
                    self.u64(values.len() as u64);
                    for value in values {
                        self.str(value);
                    }
                }
                AttributeValue::Integer(value) => {
                    self.u64(3);
                    self.i64(*value);
                }
                AttributeValue::Bool(value) => {
                    self.u64(4);
                    self.bool(*value);
                }
                AttributeValue::Text(value) => {
                    self.u64(5);
                    self.str(value);
                }
            }
        }
    }

    fn op(&mut self, op: &WriteOp) {
        match op {
            WriteOp::UpsertProduct(input) => {
                self.u64(1);
                self.str(&input.external_id);
                self.u64(match input.status {
                    Status::Draft => 1,
                    Status::Active => 2,
                    Status::Archived => 3,
                });
                self.str(&input.title);
                self.str(&input.description);
                self.attributes(&input.attributes);
                self.u64(input.variants.len() as u64);
                for variant in &input.variants {
                    self.str(&variant.external_id);
                    self.attributes(&variant.attributes);
                    self.bool(variant.price.is_some());
                    if let Some(price) = &variant.price {
                        self.u64(price.amount_minor);
                        self.str(&price.currency);
                    }
                }
            }
            WriteOp::DeleteProduct { product } => {
                self.u64(2);
                self.str(product);
            }
            WriteOp::SetPrice { sku, price } => {
                self.u64(3);
                self.str(sku);
                self.u64(price.amount_minor);
                self.str(&price.currency);
            }
            WriteOp::AdjustStock {
                sku,
                delta,
                allow_negative,
            } => {
                self.u64(4);
                self.str(sku);
                self.i64(*delta);
                self.bool(*allow_negative);
            }
            WriteOp::SetAvailability { sku, available } => {
                self.u64(5);
                self.str(sku);
                self.bool(*available);
            }
            WriteOp::PutCategory(input) => {
                self.u64(6);
                self.str(&input.external_id);
                self.str(&input.name);
                self.str(&input.slug);
                self.opt_str(input.parent.as_deref());
                self.u64(input.rank);
            }
            WriteOp::MoveCategory { category, parent } => {
                self.u64(7);
                self.str(category);
                self.opt_str(parent.as_deref());
            }
            WriteOp::DeleteCategory { category } => {
                self.u64(8);
                self.str(category);
            }
            WriteOp::DefineAttribute { name, kind } => {
                self.u64(9);
                self.str(name);
                match kind {
                    AttributeKind::Enum => self.u64(1),
                    AttributeKind::EnumSet => self.u64(2),
                    AttributeKind::Integer { scale } => {
                        self.u64(3);
                        self.u64(u64::from(*scale));
                    }
                    AttributeKind::Bool => self.u64(4),
                    AttributeKind::Text => self.u64(5),
                }
            }
            WriteOp::AddEnumValue { attribute, value } => {
                self.u64(10);
                self.str(attribute);
                self.str(value);
            }
            WriteOp::RenameEnumValue {
                attribute,
                from,
                to,
            } => {
                self.u64(11);
                self.str(attribute);
                self.str(from);
                self.str(to);
            }
            WriteOp::Link(Link::InCategory {
                product,
                category,
                rank,
            }) => {
                self.u64(12);
                self.str(product);
                self.str(category);
                self.u64(*rank);
            }
            WriteOp::Link(Link::RelatedTo {
                product,
                shown,
                position,
            }) => {
                self.u64(13);
                self.str(product);
                self.str(shown);
                self.u64(*position);
            }
            WriteOp::Unlink(Unlink::InCategory { product, category }) => {
                self.u64(14);
                self.str(product);
                self.str(category);
            }
            WriteOp::Unlink(Unlink::RelatedTo { product, shown }) => {
                self.u64(15);
                self.str(product);
                self.str(shown);
            }
        }
    }
}
