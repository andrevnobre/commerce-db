//! Categories, their tree, and which products are in them.

use std::ops::Bound;

use keys::TenantId;
use storage::{KeyRange, Snapshot, Storage};

use crate::attributes::dangling;
use crate::catalog::{Reader, Tx, View, check_name};
use crate::layout::{self, ProductKey};
use crate::model::{
    Category, CategoryInput, MAX_CATEGORY_DEPTH, Member, MemberCursor, MembersPage,
};
use crate::record::RecordType;
use crate::{Catalog, Error, Result, stored};

impl<S: Storage> Catalog<S> {
    /// Creates a category, or updates its name, slug and rank.
    ///
    /// The parent is fixed at creation: an update that names another parent
    /// fails, and [`Catalog::move_category`] moves it instead, because a
    /// move rewrites the whole subtree.
    pub fn put_category(&self, tenant: TenantId, input: &CategoryInput) -> Result<()> {
        self.write(tenant, |tx| put_category(tx, input))
    }

    /// Moves a category, with its subtree, under `parent`, or to the roots
    /// for `None`. Keeps its rank. Fails if `parent` is the category or one
    /// of its descendants, or if the subtree would grow deeper than
    /// [`MAX_CATEGORY_DEPTH`].
    pub fn move_category(
        &self,
        tenant: TenantId,
        external_id: &str,
        parent: Option<&str>,
    ) -> Result<()> {
        self.write(tenant, |tx| move_category(tx, external_id, parent))
    }

    /// Deletes a category that has no children, removing its products from
    /// it. The products themselves stay.
    pub fn delete_category(&self, tenant: TenantId, external_id: &str) -> Result<()> {
        self.write(tenant, |tx| delete_category(tx, external_id))
    }

    /// The category with this external id.
    pub fn category(&self, tenant: TenantId, external_id: &str) -> Result<Option<Category>> {
        self.read(tenant)?.category(external_id)
    }

    /// The category and its ancestors, from the root down.
    pub fn breadcrumb(&self, tenant: TenantId, external_id: &str) -> Result<Vec<Category>> {
        self.read(tenant)?.breadcrumb(external_id)
    }

    /// The children of `parent`, or the roots for `None`, by rank.
    pub fn children(&self, tenant: TenantId, parent: Option<&str>) -> Result<Vec<Category>> {
        self.read(tenant)?.children(parent)
    }

    /// The category and all of its descendants, each parent before its
    /// children. Siblings come in the order they were created, not by rank:
    /// this is the subtree as a set, for rollups, not a menu.
    pub fn subtree(&self, tenant: TenantId, external_id: &str) -> Result<Vec<Category>> {
        self.read(tenant)?.subtree(external_id)
    }

    /// Puts a product directly in a category at `rank`, or moves it to
    /// `rank` if it is already there.
    pub fn link_category(
        &self,
        tenant: TenantId,
        product: &str,
        category: &str,
        rank: u64,
    ) -> Result<()> {
        self.write(tenant, |tx| link_category(tx, product, category, rank))
    }

    /// Takes a product out of a category. Returns whether it was in it.
    pub fn unlink_category(&self, tenant: TenantId, product: &str, category: &str) -> Result<bool> {
        self.write(tenant, |tx| unlink_category(tx, product, category))
    }

    /// Up to `limit` of the products directly in a category, by rank, from
    /// just after `after`, or from the start for `None`.
    pub fn category_members(
        &self,
        tenant: TenantId,
        category: &str,
        after: Option<MemberCursor>,
        limit: usize,
    ) -> Result<MembersPage> {
        self.read(tenant)?.category_members(category, after, limit)
    }
}

impl<Sn: Snapshot> Reader<Sn> {
    /// The category with this external id.
    pub fn category(&self, external_id: &str) -> Result<Option<Category>> {
        let view = &self.view;
        match view.category_id(external_id)? {
            Some(id) => Ok(Some(view.category(id)?)),
            None => Ok(None),
        }
    }

    /// The category and its ancestors, from the root down.
    pub fn breadcrumb(&self, external_id: &str) -> Result<Vec<Category>> {
        let view = &self.view;
        let (_, category) = view.require_category(external_id)?;
        category.path.iter().map(|&id| view.category(id)).collect()
    }

    /// The children of `parent`, or the roots for `None`, by rank.
    pub fn children(&self, parent: Option<&str>) -> Result<Vec<Category>> {
        let view = &self.view;
        let tenant = view.tenant();
        let parent = match parent {
            Some(parent) => view.require_category(parent)?.0,
            None => 0,
        };
        view.scan(&layout::category_children(tenant, parent))?
            .into_iter()
            .map(|(key, _)| view.category(layout::decode_category_child(tenant, &key)?))
            .collect()
    }

    /// The category and all of its descendants, each parent before its
    /// children. Siblings come in the order they were created, not by rank:
    /// this is the subtree as a set, for rollups, not a menu.
    pub fn subtree(&self, external_id: &str) -> Result<Vec<Category>> {
        let view = &self.view;
        let tenant = view.tenant();
        let (_, category) = view.require_category(external_id)?;
        view.scan(&layout::category_subtree(tenant, &category.path))?
            .into_iter()
            .map(|(key, _)| {
                let path = layout::decode_category_tree(tenant, &key)?;
                view.category(*path.last().expect("tree paths are not empty"))
            })
            .collect()
    }

    /// Up to `limit` of the products directly in a category, by rank, from
    /// just after `after`, or from the start for `None`.
    pub fn category_members(
        &self,
        category: &str,
        after: Option<MemberCursor>,
        limit: usize,
    ) -> Result<MembersPage> {
        let view = &self.view;
        let tenant = view.tenant();
        let (category, _) = view.require_category(category)?;
        let all = layout::category_members(tenant, category);
        let range = match after {
            Some(cursor) => KeyRange::new(
                Bound::Excluded(
                    layout::category_member(tenant, category, cursor.rank, cursor.product).into(),
                ),
                all.end().clone(),
            ),
            None => all,
        };
        let mut members = Vec::new();
        let mut last = None;
        for (key, _) in view.scan_limit(&range, limit)? {
            let (rank, product) = layout::decode_category_member(tenant, &key)?;
            members.push(Member {
                product: view.header(product)?.external_id,
                rank,
            });
            last = Some(MemberCursor { rank, product });
        }
        let next = match last {
            Some(cursor) if members.len() == limit => Some(cursor),
            _ => None,
        };
        Ok(MembersPage { members, next })
    }
}

pub(crate) fn put_category<Sn: Snapshot>(tx: &mut Tx<'_, Sn>, input: &CategoryInput) -> Result<()> {
    let tenant = tx.view.tenant();
    check_name("category id", &input.external_id)?;
    let parent = match &input.parent {
        Some(parent) => Some(tx.view.require_category(parent)?),
        None => None,
    };
    let parent_id = parent.as_ref().map_or(0, |(id, _)| *id);

    if let Some(id) = tx.view.category_id(&input.external_id)? {
        let mut category = tx.view.category_record(id)?;
        if category.parent != parent_id {
            return Err(Error::Invalid(format!(
                "category {:?} has another parent; move_category moves it",
                input.external_id
            )));
        }
        if category.rank != input.rank {
            tx.delete(layout::category_child(tenant, parent_id, category.rank, id))?;
            tx.put_empty(layout::category_child(tenant, parent_id, input.rank, id))?;
        }
        category.name.clone_from(&input.name);
        category.slug.clone_from(&input.slug);
        category.rank = input.rank;
        return tx.put(layout::category(tenant, id), &category);
    }

    let id = tx.allocate(RecordType::Category)?;
    let mut path = parent.map_or_else(Vec::new, |(_, parent)| parent.path);
    path.push(id);
    check_depth(&input.external_id, path.len())?;
    tx.put_empty(layout::category_tree(tenant, &path))?;
    tx.put_empty(layout::category_child(tenant, parent_id, input.rank, id))?;
    tx.put(
        layout::category_by_external_id(tenant, &input.external_id),
        &stored::IdRef { id },
    )?;
    tx.put(
        layout::category(tenant, id),
        &stored::Category {
            external_id: input.external_id.clone(),
            name: input.name.clone(),
            slug: input.slug.clone(),
            parent: parent_id,
            rank: input.rank,
            path,
        },
    )
}

pub(crate) fn move_category<Sn: Snapshot>(
    tx: &mut Tx<'_, Sn>,
    external_id: &str,
    parent: Option<&str>,
) -> Result<()> {
    let tenant = tx.view.tenant();
    let (id, category) = tx.view.require_category(external_id)?;
    let (parent_id, base) = match parent {
        Some(parent) => {
            let (parent_id, parent) = tx.view.require_category(parent)?;
            if parent.path.contains(&id) {
                return Err(Error::Invalid(format!(
                    "category {external_id:?} cannot move under itself or its descendant"
                )));
            }
            (parent_id, parent.path)
        }
        None => (0, Vec::new()),
    };
    if parent_id == category.parent {
        return Ok(());
    }

    // Every path in the subtree starts with the old path; replace
    // that start, which ends with `id`, by `base` followed by `id`.
    let old = category.path.len() - 1;
    let subtree = tx
        .view
        .scan(&layout::category_subtree(tenant, &category.path))?
        .into_iter()
        .map(|(key, _)| layout::decode_category_tree(tenant, &key))
        .collect::<Result<Vec<_>>>()?;
    let deepest = subtree.iter().map(Vec::len).max().unwrap_or(0);
    check_depth(external_id, deepest - old + base.len())?;
    for path in subtree {
        let moved: Vec<u64> = base.iter().chain(&path[old..]).copied().collect();
        let member = *path.last().expect("tree paths are not empty");
        let mut record = tx.view.category_record(member)?;
        if member == id {
            record.parent = parent_id;
        }
        record.path.clone_from(&moved);
        tx.delete(layout::category_tree(tenant, &path))?;
        tx.put_empty(layout::category_tree(tenant, &moved))?;
        tx.put(layout::category(tenant, member), &record)?;
    }
    tx.delete(layout::category_child(
        tenant,
        category.parent,
        category.rank,
        id,
    ))?;
    tx.put_empty(layout::category_child(tenant, parent_id, category.rank, id))
}

pub(crate) fn delete_category<Sn: Snapshot>(tx: &mut Tx<'_, Sn>, external_id: &str) -> Result<()> {
    let tenant = tx.view.tenant();
    let (id, category) = tx.view.require_category(external_id)?;
    if !tx.view.is_empty(&layout::category_children(tenant, id))? {
        return Err(Error::Invalid(format!(
            "category {external_id:?} has children"
        )));
    }
    for (key, _) in tx.view.scan(&layout::category_members(tenant, id))? {
        let (_, product) = layout::decode_category_member(tenant, &key)?;
        tx.delete(ProductKey::Category(id).encode(tenant, product))?;
        tx.delete(key.to_vec())?;
    }
    tx.delete(layout::category_tree(tenant, &category.path))?;
    tx.delete(layout::category_child(
        tenant,
        category.parent,
        category.rank,
        id,
    ))?;
    tx.delete(layout::category_by_external_id(tenant, external_id))?;
    tx.delete(layout::category(tenant, id))
}

pub(crate) fn link_category<Sn: Snapshot>(
    tx: &mut Tx<'_, Sn>,
    product: &str,
    category: &str,
    rank: u64,
) -> Result<()> {
    let tenant = tx.view.tenant();
    let product = tx.view.require_product(product)?;
    let (category, _) = tx.view.require_category(category)?;
    let forward = ProductKey::Category(category).encode(tenant, product);
    if let Some(old) = tx.view.get::<stored::Membership>(&forward)? {
        tx.delete(layout::category_member(tenant, category, old.rank, product))?;
    }
    tx.put(forward, &stored::Membership { rank })?;
    tx.put_empty(layout::category_member(tenant, category, rank, product))
}

pub(crate) fn unlink_category<Sn: Snapshot>(
    tx: &mut Tx<'_, Sn>,
    product: &str,
    category: &str,
) -> Result<bool> {
    let tenant = tx.view.tenant();
    let product = tx.view.require_product(product)?;
    let (category, _) = tx.view.require_category(category)?;
    let forward = ProductKey::Category(category).encode(tenant, product);
    let Some(old) = tx.view.get::<stored::Membership>(&forward)? else {
        return Ok(false);
    };
    tx.delete(forward)?;
    tx.delete(layout::category_member(tenant, category, old.rank, product))?;
    Ok(true)
}

fn check_depth(external_id: &str, depth: usize) -> Result<()> {
    if depth > MAX_CATEGORY_DEPTH {
        return Err(Error::Invalid(format!(
            "category {external_id:?} would be at depth {depth}, deeper than {MAX_CATEGORY_DEPTH}"
        )));
    }
    Ok(())
}

impl<Sn: Snapshot> View<Sn> {
    pub(crate) fn category_id(&self, external_id: &str) -> Result<Option<u64>> {
        let key = layout::category_by_external_id(self.tenant(), external_id);
        Ok(self.get::<stored::IdRef>(&key)?.map(|found| found.id))
    }

    fn require_category(&self, external_id: &str) -> Result<(u64, stored::Category)> {
        let id = self
            .category_id(external_id)?
            .ok_or_else(|| Error::NotFound(format!("category {external_id:?}")))?;
        Ok((id, self.category_record(id)?))
    }

    pub(crate) fn category_record(&self, id: u64) -> Result<stored::Category> {
        self.get(&layout::category(self.tenant(), id))?
            .ok_or_else(|| dangling("category id", &id.to_string()))
    }

    fn category(&self, id: u64) -> Result<Category> {
        let category = self.category_record(id)?;
        let parent = match category.parent {
            0 => None,
            parent => Some(self.category_record(parent)?.external_id),
        };
        Ok(Category {
            depth: category.path.len(),
            external_id: category.external_id,
            name: category.name,
            slug: category.slug,
            parent,
            rank: category.rank,
        })
    }
}
