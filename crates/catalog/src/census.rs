//! How big a tenant's catalog is, for estimating what a registered shape
//! would cost before it is registered (`docs/design.md` §14, *What a
//! shape would cost*).
//!
//! Counted from the index records alone — one prefix scan each of the
//! products by external id, the category member lists and the related
//! blocks — never from the products themselves. Exact at the snapshot it
//! reads.

use std::collections::HashMap;

use storage::Snapshot;

use crate::catalog::Reader;
use crate::layout;
use crate::record::RecordType;
use crate::{Product, Result};

/// The sizes a shape's cost depends on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Census {
    /// Products, shown or not.
    pub products: u64,
    /// Categories.
    pub categories: u64,
    /// The most products directly in one category.
    pub largest_category: u64,
    /// The most categories one product is directly in.
    pub most_categories_per_product: u64,
    /// The most products one related block shows.
    pub longest_related_block: u64,
    /// The most related blocks that show one product.
    pub most_blocks_showing_a_product: u64,
}

impl<Sn: Snapshot> Reader<Sn> {
    /// How big the tenant's catalog is, at this snapshot.
    pub fn census(&self) -> Result<Census> {
        let view = &self.view;
        let tenant = view.tenant();
        let count = |record: RecordType| -> Result<u64> {
            Ok(view.scan(&layout::all_of(tenant, record))?.len() as u64)
        };
        let mut census = Census {
            products: count(RecordType::ProductByExternalId)?,
            categories: count(RecordType::CategoryByExternalId)?,
            ..Census::default()
        };
        // (t, CategoryMembers, c, rank, p)
        let mut members: HashMap<u64, u64> = HashMap::new();
        let mut memberships: HashMap<u64, u64> = HashMap::new();
        for (key, _) in view.scan(&layout::all_of(tenant, RecordType::CategoryMembers))? {
            let mut reader = layout::reader_after(tenant, RecordType::CategoryMembers, &key)?;
            let (category, _rank, product) = (reader.u64()?, reader.u64()?, reader.u64()?);
            *members.entry(category).or_default() += 1;
            *memberships.entry(product).or_default() += 1;
        }
        census.largest_category = members.values().copied().max().unwrap_or(0);
        census.most_categories_per_product = memberships.values().copied().max().unwrap_or(0);
        // (t, RelatedToRev, shown, shower)
        let mut shown_in: HashMap<u64, u64> = HashMap::new();
        let mut block: HashMap<u64, u64> = HashMap::new();
        for (key, _) in view.scan(&layout::all_of(tenant, RecordType::RelatedToRev))? {
            let mut reader = layout::reader_after(tenant, RecordType::RelatedToRev, &key)?;
            let (shown, shower) = (reader.u64()?, reader.u64()?);
            *shown_in.entry(shown).or_default() += 1;
            *block.entry(shower).or_default() += 1;
        }
        census.longest_related_block = block.values().copied().max().unwrap_or(0);
        census.most_blocks_showing_a_product = shown_in.values().copied().max().unwrap_or(0);
        Ok(census)
    }

    /// Up to `limit` products, in external id order: a sample to weigh
    /// answers by.
    pub fn sample_products(&self, limit: usize) -> Result<Vec<Product>> {
        let view = &self.view;
        let tenant = view.tenant();
        let mut products = Vec::new();
        for (key, _) in view.scan_limit(
            &layout::all_of(tenant, RecordType::ProductByExternalId),
            limit,
        )? {
            let mut reader = layout::reader_after(tenant, RecordType::ProductByExternalId, &key)?;
            if let Some(product) = self.product(&reader.str()?)? {
                products.push(product);
            }
        }
        Ok(products)
    }
}
