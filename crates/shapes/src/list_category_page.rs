//! `list_category_page`: one page of a category listing.

use catalog::Reader;
use storage::Snapshot;

use crate::view::{self, CategoryRef, ProductCard};
use crate::{Error, Result, Shape};

/// Largest page a listing serves.
pub const MAX_PAGE_SIZE: u32 = 100;

/// Members read from the category per step while walking to a page.
const BATCH: usize = 128;

/// One page of the products directly in a category, by rank.
///
/// Pages count only the products a storefront shows, so every page but the
/// last is full and page numbers do not shift with hidden products.
/// Products in subcategories are not included: membership is direct
/// (`docs/design.md` §14, *The catalog data model*).
///
/// Pages are numbered rather than continued from a cursor: the parameters
/// stay bounded, so each page can later be kept materialized (#11). The
/// price is walking past the earlier pages' members on every call, which
/// materialization takes off the read path.
pub struct ListCategoryPage;

/// The parameters of [`ListCategoryPage`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PageParams {
    /// The category's external id.
    pub category: String,
    /// The page, from 0.
    pub page: u32,
    /// Products per page, 1 to [`MAX_PAGE_SIZE`].
    pub size: u32,
}

/// A page of a category listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryPage {
    /// The category's breadcrumb, root first, ending with the category.
    pub breadcrumb: Vec<CategoryRef>,
    /// The page's products.
    pub products: Vec<ProductCard>,
    /// Whether a later page has products.
    pub has_next: bool,
}

impl Shape for ListCategoryPage {
    const NAME: &'static str = "list_category_page";
    type Params = PageParams;
    /// `None` when the category does not exist.
    type Output = Option<CategoryPage>;

    fn evaluate<Sn: Snapshot>(reader: &Reader<Sn>, params: &PageParams) -> Result<Self::Output> {
        if params.size == 0 || params.size > MAX_PAGE_SIZE {
            return Err(Error::Invalid(format!(
                "page size must be 1 to {MAX_PAGE_SIZE}, got {}",
                params.size
            )));
        }
        if reader.category(&params.category)?.is_none() {
            return Ok(None);
        }
        let size = params.size as usize;
        let skip = params.page as usize * size;

        let mut seen = 0; // visible products walked past or taken
        let mut products = Vec::with_capacity(size);
        let mut has_next = false;
        let mut after = None;
        'walk: loop {
            let batch = reader.category_members(&params.category, after, BATCH)?;
            for member in batch.members {
                let Some(product) = reader.product(&member.product)? else {
                    continue;
                };
                if !view::visible(&product) {
                    continue;
                }
                if seen >= skip + size {
                    has_next = true;
                    break 'walk;
                }
                if seen >= skip {
                    products.push(view::card(&product));
                }
                seen += 1;
            }
            match batch.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }

        let breadcrumb = reader
            .breadcrumb(&params.category)?
            .into_iter()
            .map(CategoryRef::from)
            .collect();
        Ok(Some(CategoryPage {
            breadcrumb,
            products,
            has_next,
        }))
    }
}
