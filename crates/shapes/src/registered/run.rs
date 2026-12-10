//! Running a registered shape: a call binds a [`Definition`]'s parameters
//! to values, and its plan is run against one snapshot.
//!
//! The engine keeps a walk's answers as it keeps the built-in shapes',
//! through two shapes of this module: [`Walk`] (kept) and [`Search`]
//! (computed per call). Each step of a walk records the tags of what it
//! read, as the hand-written shapes do; an index plan is a
//! [`Reader::search`], which the write path keeps fresh.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use catalog::{
    AttributeKind, AttributeValue, Price, Product, Reader, SearchQuery, Tag, TenantId, Variant,
    Version,
};
use storage::{Snapshot, Storage};

use super::{
    Arg, Definition, Field, Filter, Filters, MAX_ROWS, ParamKind, Plan, Size, Sort, Values,
};
use crate::view::{self, card};
use crate::{Answer, Deps, Engine, Error, Explanation, Result, Shape, Weigh, answer_from};

/// A value passed for a parameter.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Input {
    /// For a text parameter.
    Text(String),
    /// For an integer parameter.
    Integer(i64),
    /// For a bool parameter.
    Bool(bool),
    /// For a list-of-text parameter.
    TextList(Vec<String>),
    /// For a filters parameter: what a shopper ticked.
    Filters(Vec<catalog::Filter>),
}

impl Input {
    /// The parameter type it fits.
    pub fn kind(&self) -> ParamKind {
        match self {
            Input::Text(_) => ParamKind::Text,
            Input::Integer(_) => ParamKind::Integer,
            Input::Bool(_) => ParamKind::Bool,
            Input::TextList(_) => ParamKind::TextList,
            Input::Filters(_) => ParamKind::Filters,
        }
    }
}

/// A call of a registered shape: which shape, at which version, with
/// which values. Kept answers are found by it: two calls are the same when
/// they name the same shape, at the same version, with the same text and
/// the same values.
#[derive(Debug, Clone)]
pub struct Call {
    definition: Arc<Definition>,
    version: u64,
    /// Shared, so that the engine's key for a kept answer copies a
    /// pointer, not the values.
    args: Arc<[Input]>,
}

impl Call {
    /// A call of `definition`, registered as `version`, with `args` in
    /// the order of its parameters. Fails with [`Error::Invalid`] naming
    /// the parameter when a value is missing or of the wrong type.
    pub fn new(definition: Arc<Definition>, version: u64, args: Vec<Input>) -> Result<Call> {
        let params = &definition.params;
        if args.len() != params.len() {
            return Err(Error::Invalid(format!(
                "{} takes {} parameters ({}), got {}",
                definition.name,
                params.len(),
                params
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                args.len()
            )));
        }
        for (param, arg) in params.iter().zip(&args) {
            if arg.kind() != param.kind {
                return Err(Error::Invalid(format!(
                    "parameter {}: expected {}, got {}",
                    param.name,
                    param.kind,
                    arg.kind()
                )));
            }
        }
        Ok(Call {
            definition,
            version,
            args: args.into(),
        })
    }

    /// The shape called.
    pub fn definition(&self) -> &Arc<Definition> {
        &self.definition
    }

    /// The version of the shape called.
    pub fn version(&self) -> u64 {
        self.version
    }
}

impl PartialEq for Call {
    /// Name and version should name one definition, but answers must not
    /// depend on it: two different definitions never share answers, so
    /// the text is compared too — only when everything else is equal.
    fn eq(&self, other: &Call) -> bool {
        self.version == other.version
            && self.definition.name == other.definition.name
            && self.args == other.args
            && (Arc::ptr_eq(&self.definition, &other.definition)
                || self.definition.text == other.definition.text)
    }
}

impl Eq for Call {}

impl Hash for Call {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.definition.name.hash(state);
        self.version.hash(state);
        self.args.hash(state);
    }
}

/// One value of an answer row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cell {
    /// The product has no value for it: an attribute it doesn't carry, a
    /// price it doesn't have.
    Absent,
    /// Text: an id, a title, an enum value.
    Text(String),
    /// Several texts: an enum set's values.
    TextList(Vec<String>),
    /// An integer attribute's value: `units` / 10^`scale`.
    Decimal {
        /// The scaled value.
        units: i64,
        /// Its decimal places.
        scale: u32,
    },
    /// True or false.
    Bool(bool),
    /// A price.
    Money(Price),
}

/// A registered shape's answer: rows of cells, in the definition's
/// column order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rows {
    /// The rows, in order.
    pub rows: Vec<Vec<Cell>>,
    /// Whether a later page has rows; always false for `LIMIT`.
    pub has_next: bool,
}

/// The kept registered shapes: walks.
pub(crate) struct Walk;

/// The registered shapes computed per call: index plans.
pub(crate) struct Search;

impl Shape for Walk {
    const NAME: &'static str = "registered";
    type Params = Call;
    /// `None` when what it starts from — the product or the category —
    /// does not exist or, for a product, is not shown.
    type Output = Option<Rows>;

    fn evaluate<Sn: Snapshot>(
        reader: &Reader<Sn>,
        call: &Call,
        deps: &mut Deps,
    ) -> Result<Self::Output> {
        run(reader, call, deps)
    }
}

impl Shape for Search {
    const NAME: &'static str = "registered";
    type Params = Call;
    /// `None` when its category does not exist.
    type Output = Option<Rows>;
    const KEPT: bool = false;

    fn evaluate<Sn: Snapshot>(
        reader: &Reader<Sn>,
        call: &Call,
        deps: &mut Deps,
    ) -> Result<Self::Output> {
        run(reader, call, deps)
    }
}

impl<S: Storage> Engine<S> {
    /// Answers a registered shape for `tenant`: a walk from its kept
    /// answer, or computed and kept; an index plan computed. `at_least`
    /// as for [`Engine::answer`].
    pub fn call(
        &self,
        tenant: TenantId,
        call: &Call,
        at_least: Option<Version>,
    ) -> Result<Answer<Arc<Option<Rows>>>> {
        if call.definition.kept() {
            self.answer::<Walk>(tenant, call, at_least)
        } else {
            self.answer::<Search>(tenant, call, at_least)
        }
    }

    /// What a registered shape's answer is made from, as
    /// [`Engine::explain`].
    pub fn explain_call(&self, tenant: TenantId, call: &Call) -> Result<Explanation> {
        if call.definition.kept() {
            self.explain::<Walk>(tenant, call)
        } else {
            self.explain::<Search>(tenant, call)
        }
    }
}

/// Answers a registered shape from a fresh snapshot, without keeping it:
/// what a kept answer must equal.
pub fn call_fresh<S: Storage>(
    catalog: &catalog::Catalog<S>,
    tenant: TenantId,
    call: &Call,
    at_least: Option<Version>,
) -> Result<Answer<Option<Rows>>> {
    answer_from::<Walk, _>(&catalog.read(tenant)?, call, at_least)
}

/// Runs `call`'s plan, recording what it read in `deps`.
fn run<Sn: Snapshot>(reader: &Reader<Sn>, call: &Call, deps: &mut Deps) -> Result<Option<Rows>> {
    let bound = Bound { call };
    let definition = &call.definition;
    // Registering the shape again, or dropping it, drops its answers.
    deps.add(Tag::Shape(definition.name.clone()));
    let columns = &definition.columns;
    // A walk depends on a product's card when every column is on it;
    // otherwise on the whole product.
    let whole = !columns.iter().all(|c| c.field.on_card());
    match &definition.plan {
        Plan::Product { id } => {
            let id = bound.text(id);
            deps.add(if whole {
                Tag::Product(id.to_owned())
            } else {
                Tag::ProductCard(id.to_owned())
            });
            attribute_tags(definition, &[], deps);
            match reader.product(id)? {
                Some(product) if view::visible(&product) => Ok(Some(Rows {
                    rows: vec![row(columns, &product)],
                    has_next: false,
                })),
                _ => Ok(None),
            }
        }
        Plan::Category {
            category,
            filters,
            size,
        } => {
            let category = bound.text(category);
            let (skip, take, paged) = bound.size(size)?;
            let filters = bound.filters(filters)?;
            deps.add(Tag::Category(category.to_owned()));
            if reader.category(category)?.is_none() {
                return Ok(None);
            }
            check_filters(reader, &filters.list)?;
            attribute_tags(definition, &filters.list, deps);
            // A filter reads attributes, which are on the whole product.
            let whole = whole || !filters.list.is_empty();
            deps.add(Tag::CategoryMembers(category.to_owned()));
            let mut seen = 0;
            let mut rows = Vec::with_capacity(take);
            let mut has_next = false;
            let mut after = None;
            'walk: loop {
                let batch = reader.category_members(category, after, 128)?;
                for member in batch.members {
                    // Every product walked past counts: hiding one, or one
                    // stopping to pass, shifts the pages after it.
                    deps.add(if whole {
                        Tag::Product(member.product.clone())
                    } else {
                        Tag::ProductCard(member.product.clone())
                    });
                    let Some(product) = reader.product(&member.product)? else {
                        continue;
                    };
                    if !view::visible(&product) || !passes(&product, &filters) {
                        continue;
                    }
                    if seen >= skip + take {
                        has_next = paged;
                        break 'walk;
                    }
                    if !paged && rows.len() == take {
                        break 'walk;
                    }
                    if seen >= skip {
                        rows.push(row(columns, &product));
                    }
                    seen += 1;
                }
                match batch.next {
                    Some(next) => after = Some(next),
                    None => break,
                }
            }
            Ok(Some(Rows { rows, has_next }))
        }
        Plan::Related { product, size } => {
            let product = bound.text(product);
            let (skip, take, paged) = bound.size(size)?;
            // Whether the block is shown is the product's status, on its
            // card; what it shows is the related list and the cards.
            deps.add(Tag::ProductCard(product.to_owned()));
            deps.add(Tag::Related(product.to_owned()));
            let product = match reader.product(product)? {
                Some(product) if view::visible(&product) => product,
                _ => return Ok(None),
            };
            let mut seen = 0;
            let mut rows = Vec::new();
            let mut has_next = false;
            for shown in &product.related {
                if !paged && rows.len() == take {
                    break;
                }
                deps.add(Tag::ProductCard(shown.clone()));
                let Some(shown) = reader.product(shown)? else {
                    continue;
                };
                if !view::visible(&shown) {
                    continue;
                }
                if seen >= skip + take {
                    has_next = paged;
                    break;
                }
                if seen >= skip {
                    rows.push(row(columns, &shown));
                }
                seen += 1;
            }
            Ok(Some(Rows { rows, has_next }))
        }
        Plan::Index {
            text,
            category,
            filters,
            sort,
            size,
        } => {
            let (page, rows_per_page) = bound.page(size)?;
            let filters = bound.filters(filters)?;
            let query = SearchQuery {
                text: text.as_ref().map_or("", |t| bound.text(t)).to_owned(),
                category: category.as_ref().map(|c| bound.text(c).to_owned()),
                filters: filters.list,
                facets: Vec::new(),
                only_purchasable: filters.purchasable,
                sort: match sort {
                    Sort::Rank => catalog::Sort::CategoryRank,
                    Sort::Newest => catalog::Sort::Newest,
                    Sort::Relevance => catalog::Sort::Relevance,
                    Sort::Price {
                        currency,
                        descending: false,
                    } => catalog::Sort::PriceLowest {
                        currency: bound.text(currency).to_owned(),
                    },
                    Sort::Price {
                        currency,
                        descending: true,
                    } => catalog::Sort::PriceHighest {
                        currency: bound.text(currency).to_owned(),
                    },
                },
                page,
                size: rows_per_page,
            };
            let found = reader.search(&query).map_err(|error| match error {
                catalog::Error::Invalid(message) => Error::Invalid(message),
                error => Error::Catalog(error),
            })?;
            let Some(found) = found else {
                return Ok(None);
            };
            let mut rows = Vec::with_capacity(found.products.len());
            for id in &found.products {
                if let Some(product) = reader.product(id)? {
                    rows.push(row(columns, &product));
                }
            }
            let shown = (u64::from(page) + 1) * u64::from(rows_per_page);
            Ok(Some(Rows {
                rows,
                has_next: matches!(size, Size::Page { .. }) && found.total > shown,
            }))
        }
    }
}

/// Renaming an enum value changes what a filter on it matches and the
/// name a column shows: a walk depends on the definitions of the
/// attributes it filters on or shows.
fn attribute_tags(definition: &Definition, filters: &[catalog::Filter], deps: &mut Deps) {
    for column in &definition.columns {
        if let Field::Attribute { name, .. } = &column.field {
            deps.add(Tag::Attribute(name.clone()));
        }
    }
    for filter in filters {
        if let catalog::Filter::Values { attribute, .. }
        | catalog::Filter::Integer { attribute, .. } = filter
        {
            deps.add(Tag::Attribute(attribute.clone()));
        }
    }
}

/// A call's values, read by the plan.
struct Bound<'a> {
    call: &'a Call,
}

/// Filters bound to values.
struct BoundFilters {
    list: Vec<catalog::Filter>,
    purchasable: bool,
}

impl Bound<'_> {
    fn input(&self, index: usize) -> &Input {
        &self.call.args[index]
    }

    fn text<'s>(&'s self, arg: &'s Arg) -> &'s str {
        match arg {
            Arg::Text(text) => text,
            Arg::Param(index) => match self.input(*index) {
                Input::Text(text) => text,
                _ => unreachable!("checked by Call::new"),
            },
            _ => unreachable!("the checker types every text argument"),
        }
    }

    fn integer(&self, arg: &Arg) -> i64 {
        match arg {
            Arg::Integer(n) => *n,
            Arg::Param(index) => match self.input(*index) {
                Input::Integer(n) => *n,
                _ => unreachable!("checked by Call::new"),
            },
            _ => unreachable!("the checker types every integer argument"),
        }
    }

    fn bool(&self, arg: &Arg) -> bool {
        match arg {
            Arg::Bool(b) => *b,
            Arg::Param(index) => match self.input(*index) {
                Input::Bool(b) => *b,
                _ => unreachable!("checked by Call::new"),
            },
            _ => unreachable!("the checker types every bool argument"),
        }
    }

    /// Rows to skip and to take, and whether the answer says if a later
    /// page has rows: only for `PAGE`. `LIMIT n` is the first `n`, and
    /// looks no further — one product past them would be one more thing
    /// the answer depends on.
    fn size(&self, size: &Size) -> Result<(usize, usize, bool)> {
        let (page, rows) = self.page(size)?;
        let paged = matches!(size, Size::Page { .. });
        Ok((page as usize * rows as usize, rows as usize, paged))
    }

    /// The page, from 0, and rows per page; `LIMIT n` is page 0 of `n`.
    fn page(&self, size: &Size) -> Result<(u32, u32)> {
        let rows = |n: i64, what: &str| -> Result<u32> {
            match u32::try_from(n) {
                Ok(n) if (1..=MAX_ROWS).contains(&n) => Ok(n),
                _ => Err(Error::Invalid(format!(
                    "{what} must be 1 to {MAX_ROWS}, got {n}"
                ))),
            }
        };
        match size {
            Size::Limit(limit) => Ok((0, rows(self.integer(limit), "the limit")?)),
            Size::Page { page, size } => {
                let page = self.integer(page);
                let page = u32::try_from(page).map_err(|_| {
                    Error::Invalid(format!("the page must be 0 or more, got {page}"))
                })?;
                Ok((page, rows(self.integer(size), "the page size")?))
            }
        }
    }

    fn filters(&self, filters: &Filters) -> Result<BoundFilters> {
        let mut list = Vec::new();
        for filter in &filters.fixed {
            list.push(match filter {
                Filter::Values { attribute, values } => catalog::Filter::Values {
                    attribute: attribute.clone(),
                    values: match values {
                        Values::List(args) => args
                            .iter()
                            .map(|arg| match arg {
                                Arg::Bool(_) => self.bool(arg).to_string(),
                                Arg::Param(index)
                                    if matches!(self.input(*index), Input::Bool(_)) =>
                                {
                                    self.bool(arg).to_string()
                                }
                                _ => self.text(arg).to_owned(),
                            })
                            .collect(),
                        Values::Param(index) => match self.input(*index) {
                            Input::TextList(values) => values.clone(),
                            _ => unreachable!("checked by Call::new"),
                        },
                    },
                },
                Filter::Integer {
                    attribute,
                    min,
                    max,
                } => catalog::Filter::Integer {
                    attribute: attribute.clone(),
                    min: Some(self.integer(min)),
                    max: Some(self.integer(max)),
                },
                Filter::Price { currency, min, max } => {
                    let amount = |arg: &Arg| -> Result<u64> {
                        let n = self.integer(arg);
                        u64::try_from(n).map_err(|_| {
                            Error::Invalid(format!(
                                "a price bound is 0 or more minor units, got {n}"
                            ))
                        })
                    };
                    catalog::Filter::Price {
                        currency: self.text(currency).to_owned(),
                        min: Some(amount(min)?),
                        max: Some(amount(max)?),
                    }
                }
            });
        }
        if let Some(index) = filters.param {
            match self.input(index) {
                Input::Filters(given) => list.extend(given.iter().cloned()),
                _ => unreachable!("checked by Call::new"),
            }
        }
        Ok(BoundFilters {
            list,
            purchasable: filters.purchasable,
        })
    }
}

/// Checks filters as a search would, so that a walk and a search refuse
/// the same ones: at most one per attribute and one for price, known
/// attributes of the right type, declared values, valid currencies.
fn check_filters<Sn: Snapshot>(reader: &Reader<Sn>, filters: &[catalog::Filter]) -> Result<()> {
    let mut seen = std::collections::BTreeSet::new();
    for filter in filters {
        let dimension = match filter {
            catalog::Filter::Values { attribute, values } => {
                if values.is_empty() {
                    return Err(Error::Invalid(format!(
                        "the filter on {attribute:?} has no values"
                    )));
                }
                let def = defined(reader, attribute)?;
                let declared: Vec<String> = match def.kind {
                    AttributeKind::Bool => vec!["false".into(), "true".into()],
                    AttributeKind::Enum | AttributeKind::EnumSet => def.values.clone(),
                    _ => {
                        return Err(Error::Invalid(format!(
                            "attribute {attribute:?} is not an enum, enum set or bool"
                        )));
                    }
                };
                if let Some(value) = values.iter().find(|v| !declared.contains(v)) {
                    return Err(Error::Invalid(format!(
                        "{value:?} is not a value of attribute {attribute:?}"
                    )));
                }
                Some(attribute.as_str())
            }
            catalog::Filter::Integer { attribute, .. } => {
                let def = defined(reader, attribute)?;
                if !matches!(def.kind, AttributeKind::Integer { .. }) {
                    return Err(Error::Invalid(format!(
                        "attribute {attribute:?} is not an integer"
                    )));
                }
                Some(attribute.as_str())
            }
            catalog::Filter::Price { currency, .. } => {
                if !(currency.len() == 3 && currency.bytes().all(|b| b.is_ascii_uppercase())) {
                    return Err(Error::Invalid(format!(
                        "currency {currency:?} is not an ISO 4217 code"
                    )));
                }
                None
            }
        };
        if !seen.insert(dimension) {
            return Err(Error::Invalid(format!(
                "two filters on the same {}",
                if dimension.is_some() {
                    "attribute"
                } else {
                    "price"
                }
            )));
        }
    }
    Ok(())
}

fn defined<Sn: Snapshot>(reader: &Reader<Sn>, name: &str) -> Result<catalog::AttributeDef> {
    reader
        .attribute(name)?
        .ok_or_else(|| Error::Invalid(format!("attribute {name:?} is not defined")))
}

/// Whether one of the product's variants passes every filter — and can
/// be bought, if asked — as a search decides it. A product with no
/// filter to pass passes, variants or not.
fn passes(product: &Product, filters: &BoundFilters) -> bool {
    if filters.list.is_empty() && !filters.purchasable {
        return true;
    }
    product.variants.iter().any(|variant| {
        (!filters.purchasable || view::purchasable(variant))
            && filters
                .list
                .iter()
                .all(|filter| variant_passes(product, variant, filter))
    })
}

fn variant_passes(product: &Product, variant: &Variant, filter: &catalog::Filter) -> bool {
    let value = |attribute: &str| {
        variant
            .attributes
            .get(attribute)
            .or_else(|| product.attributes.get(attribute))
    };
    match filter {
        catalog::Filter::Values { attribute, values } => match value(attribute) {
            Some(AttributeValue::Enum(v)) => values.contains(v),
            Some(AttributeValue::EnumSet(set)) => set.iter().any(|v| values.contains(v)),
            Some(AttributeValue::Bool(b)) => values.contains(&b.to_string()),
            _ => false,
        },
        catalog::Filter::Integer {
            attribute,
            min,
            max,
        } => match value(attribute) {
            Some(AttributeValue::Integer(n)) => {
                min.is_none_or(|min| *n >= min) && max.is_none_or(|max| *n <= max)
            }
            _ => false,
        },
        catalog::Filter::Price { currency, min, max } => match &variant.price {
            Some(price) if price.currency == *currency => {
                min.is_none_or(|min| price.amount_minor >= min)
                    && max.is_none_or(|max| price.amount_minor <= max)
            }
            _ => false,
        },
    }
}

/// A product as a row of `columns`.
pub(super) fn row(columns: &[super::Column], product: &Product) -> Vec<Cell> {
    let card = card(&product.summary());
    columns
        .iter()
        .map(|column| match &column.field {
            Field::Id => Cell::Text(product.external_id.clone()),
            Field::Title => Cell::Text(product.title.clone()),
            Field::Description => Cell::Text(product.description.clone()),
            Field::Price => card.price_from.clone().map_or(Cell::Absent, Cell::Money),
            Field::Purchasable => Cell::Bool(card.purchasable),
            Field::Attribute { name, kind } => match product.attributes.get(name) {
                None => Cell::Absent,
                Some(AttributeValue::Enum(v) | AttributeValue::Text(v)) => Cell::Text(v.clone()),
                Some(AttributeValue::EnumSet(set)) => Cell::TextList(set.iter().cloned().collect()),
                Some(AttributeValue::Bool(b)) => Cell::Bool(*b),
                Some(AttributeValue::Integer(units)) => Cell::Decimal {
                    units: *units,
                    scale: match kind {
                        AttributeKind::Integer { scale } => *scale,
                        _ => 0,
                    },
                },
            },
        })
        .collect()
}

impl Weigh for Cell {
    fn heap(&self) -> usize {
        match self {
            Cell::Text(text) => text.heap(),
            Cell::TextList(list) => list.heap(),
            Cell::Money(price) => price.heap(),
            Cell::Absent | Cell::Decimal { .. } | Cell::Bool(_) => 0,
        }
    }
}

impl Weigh for Rows {
    fn heap(&self) -> usize {
        self.rows.heap()
    }
}
