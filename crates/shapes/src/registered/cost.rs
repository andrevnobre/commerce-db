//! What registering a shape would cost the tenant, estimated from its
//! catalog now (`docs/design.md` §14, *What a shape would cost*).
//!
//! Three numbers. Answers and fan-out are upper bounds rather than
//! averages: a provider deciding whether to register a shape wants to know
//! how bad it can get. Bytes are an estimate, not a bound.
//!
//! - **answers**: how many different answers can be kept — every
//!   combination of the values that change the answer. The tenant's
//!   memory budget caps what is actually kept; this says how far past it
//!   the shape can reach. Unbounded when a value has no useful bound, such
//!   as the filters a shopper ticks.
//! - **bytes per answer**: a full answer's rows × the average weight of a
//!   row, measured on a sample of the tenant's own products. An answer of
//!   longer titles than the sample's weighs more; on the benchmark catalog
//!   the largest answer was within 25% of it.
//! - **fan-out**: how many kept answers one write to one product can drop.
//!   A shape over every page of every category a product is in, with a
//!   size parameter, can drop thousands on one price change.
//!
//! Index plans keep nothing, so they cost memory and closures nothing;
//! what they cost is work per call, and `products_read` says how much.

use std::fmt;
use std::mem::size_of;

use catalog::{AttributeKind, Census, TenantId};
use storage::Storage;

use super::run::{Cell, row};
use super::{Arg, Definition, Filter, MAX_ROWS, ParamKind, Plan, Size, Values};
use crate::{Engine, Result, Weigh};

/// Products sampled to weigh a row.
const SAMPLE: usize = 32;

/// Past this many kept answers dropped by one product write, the
/// estimate warns.
pub const FAN_OUT_WARNING: u64 = 1_000;

/// At most this many, or no useful bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bound {
    /// At most this many.
    AtMost(u64),
    /// No useful bound, and why.
    Unbounded(String),
}

impl Bound {
    fn times(self, other: Bound) -> Bound {
        match (self, other) {
            (Bound::AtMost(a), Bound::AtMost(b)) => Bound::AtMost(a.saturating_mul(b)),
            (Bound::Unbounded(why), _) | (_, Bound::Unbounded(why)) => Bound::Unbounded(why),
        }
    }
}

impl fmt::Display for Bound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Bound::AtMost(n) => write!(f, "at most {n}"),
            Bound::Unbounded(why) => write!(f, "no bound: {why}"),
        }
    }
}

/// What a shape would cost, from the tenant's catalog now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cost {
    /// Whether its answers are kept; otherwise computed on every call.
    pub kept: bool,
    /// What a kept answer depends on: a write to any of it drops the
    /// answer.
    pub depends_on: Vec<String>,
    /// The structures an answer is read from. None is built for it.
    pub reads: Vec<String>,
    /// How many different answers can be kept.
    pub answers: Bound,
    /// About how many bytes one full answer takes, from a sample of the
    /// tenant's products: an estimate, not a bound.
    pub bytes_per_answer: u64,
    /// How many kept answers one write to one product can drop.
    pub fan_out: Bound,
    /// The most products one answer reads.
    pub products_read: u64,
    /// What a provider should look at twice.
    pub warnings: Vec<String>,
    /// The sizes the estimate was made from.
    pub census: Census,
}

impl<S: Storage> Engine<S> {
    /// What registering `definition` would cost `tenant`, from its catalog
    /// now. Reads only index records and a sample of products.
    pub fn estimate_shape(&self, tenant: TenantId, definition: &Definition) -> Result<Cost> {
        let reader = self.catalog().read(tenant)?;
        let census = reader.census()?;
        let sample = reader.sample_products(SAMPLE)?;
        let row_bytes = if sample.is_empty() {
            0
        } else {
            let total: usize = sample
                .iter()
                .map(|product| row_weight(&row(&definition.columns, product)))
                .sum();
            (total / sample.len()) as u64
        };
        let schema = |name: &str| reader.attribute(name);
        let values = Spread {
            definition,
            census: &census,
            schema: &schema,
        };
        let whole = !definition.columns.iter().all(|c| c.field.on_card());
        let card = |whole: bool| {
            if whole {
                "the whole product"
            } else {
                "the product's card"
            }
        };
        let mut attributes: Vec<String> = definition.attributes.iter().cloned().collect();
        attributes.sort();
        let mut depends_on = Vec::new();
        let mut reads = Vec::new();
        let (answers, rows, fan_out, products_read) = match &definition.plan {
            Plan::Product { id } => {
                depends_on.push(format!("{} it reads", card(whole)));
                reads.push("one product".to_owned());
                (values.of(id, Kind::Product)?, 1, Bound::AtMost(1), 1)
            }
            Plan::Category {
                category,
                filters,
                size,
            } => {
                let filtered = !filters.fixed.is_empty() || filters.param.is_some();
                depends_on.push("the category".to_owned());
                depends_on.push("the category's member list".to_owned());
                depends_on.push(format!(
                    "{} of every member walked past, shown or not",
                    card(whole || filtered)
                ));
                reads.push("the category's member list, in rank order".to_owned());
                reads.push("each member walked past".to_owned());
                let (sizes, pages, rows) = values.sizes(size, census.largest_category)?;
                let others = values.filters(filters)?;
                let per_category = sizes.times(pages).times(others);
                let answers = values
                    .of(category, Kind::Category)?
                    .times(per_category.clone());
                // A product is in a few categories; in each, every page
                // that walked past it depends on it.
                let fan_out =
                    Bound::AtMost(census.most_categories_per_product.max(1)).times(per_category);
                let read = match size {
                    Size::Limit(_) => rows.min(census.largest_category),
                    Size::Page { .. } => census.largest_category,
                };
                (answers, rows, fan_out, read.max(1))
            }
            Plan::Related { product, size } => {
                depends_on.push("the product's card and related block".to_owned());
                depends_on.push("the card of every product shown".to_owned());
                reads.push("one product's related block".to_owned());
                reads.push("each product shown".to_owned());
                let (sizes, pages, rows) = values.sizes(size, census.longest_related_block)?;
                let per_product = sizes.times(pages);
                let answers = values
                    .of(product, Kind::Product)?
                    .times(per_product.clone());
                // Its own blocks, and every block that shows it.
                let fan_out =
                    Bound::AtMost(census.most_blocks_showing_a_product + 1).times(per_product);
                let read = census.longest_related_block.min(rows + 1);
                (answers, rows, fan_out, read + 1)
            }
            Plan::Index {
                text,
                category,
                filters,
                size,
                ..
            } => {
                if category.is_some() {
                    reads.push("the category tree".to_owned());
                }
                if text.is_some() {
                    reads.push("the term index".to_owned());
                }
                if !filters.fixed.is_empty() || filters.param.is_some() || filters.purchasable {
                    reads.push("the attribute index".to_owned());
                }
                reads.push("the visibility lists, and the order's".to_owned());
                reads.push("each product answered".to_owned());
                let rows = match size {
                    Size::Limit(n) | Size::Page { size: n, .. } => match n {
                        Arg::Integer(n) => *n as u64,
                        _ => u64::from(MAX_ROWS),
                    },
                };
                (Bound::AtMost(0), rows, Bound::AtMost(0), rows)
            }
        };
        if definition.kept() {
            if !attributes.is_empty() {
                depends_on.push(format!("the definitions of {}", attributes.join(", ")));
            }
            depends_on.push(format!("the shape {} itself", definition.name));
        }
        let bytes_per_answer = if definition.kept() || rows > 0 {
            (size_of::<super::Rows>() as u64)
                .saturating_add(rows.saturating_mul(row_bytes + size_of::<Vec<Cell>>() as u64))
        } else {
            0
        };
        let mut warnings = Vec::new();
        if let Bound::AtMost(n) = &fan_out
            && *n > FAN_OUT_WARNING
        {
            warnings.push(format!(
                "one write to a product can drop up to {n} kept answers: consider \
                 PAGE with a fixed SIZE, or fewer parameters"
            ));
        }
        if let Bound::Unbounded(why) = &answers {
            warnings.push(format!(
                "the answers it may keep have no bound ({why}): the tenant's answer \
                 budget is what limits them"
            ));
        }
        Ok(Cost {
            kept: definition.kept(),
            depends_on,
            reads,
            answers,
            bytes_per_answer,
            fan_out,
            products_read,
            warnings,
            census,
        })
    }
}

fn row_weight(row: &[Cell]) -> usize {
    row.iter().map(Weigh::heap).sum::<usize>() + std::mem::size_of_val(row)
}

/// What a value of a plan can be.
#[derive(Clone, Copy)]
enum Kind {
    Product,
    Category,
}

/// How many different values each argument of a plan can take.
struct Spread<'a> {
    definition: &'a Definition,
    census: &'a Census,
    schema: &'a dyn Fn(&str) -> catalog::Result<Option<catalog::AttributeDef>>,
}

impl Spread<'_> {
    /// Values an id argument can take: one if written, every product or
    /// category if a parameter.
    fn of(&self, arg: &Arg, kind: Kind) -> Result<Bound> {
        Ok(match arg {
            Arg::Param(_) => Bound::AtMost(match kind {
                Kind::Product => self.census.products,
                Kind::Category => self.census.categories,
            }),
            _ => Bound::AtMost(1),
        })
    }

    /// For a size: how many sizes, how many pages, and the most rows.
    /// `items` is the most a page can walk: a category's members, a block.
    fn sizes(&self, size: &Size, items: u64) -> Result<(Bound, Bound, u64)> {
        let rows = |arg: &Arg| match arg {
            Arg::Integer(n) => (Bound::AtMost(1), *n as u64),
            _ => (Bound::AtMost(u64::from(MAX_ROWS)), u64::from(MAX_ROWS)),
        };
        Ok(match size {
            Size::Limit(limit) => {
                let (sizes, rows) = rows(limit);
                (sizes, Bound::AtMost(1), rows)
            }
            Size::Page { page, size } => {
                let (sizes, rows) = rows(size);
                // The smallest page size gives the most pages.
                let smallest = match size {
                    Arg::Integer(n) => (*n as u64).max(1),
                    _ => 1,
                };
                let pages = match page {
                    Arg::Param(_) => Bound::AtMost(items.div_ceil(smallest).max(1)),
                    _ => Bound::AtMost(1),
                };
                (sizes, pages, rows)
            }
        })
    }

    /// Values the filters' parameters can take.
    fn filters(&self, filters: &super::Filters) -> Result<Bound> {
        let mut bound = Bound::AtMost(1);
        if filters.param.is_some() {
            bound = bound.times(Bound::Unbounded("the shopper's filters".into()));
        }
        for filter in &filters.fixed {
            bound = bound.times(match filter {
                Filter::Values { attribute, values } => match values {
                    Values::Param(_) => Bound::Unbounded(format!("the list of {attribute} values")),
                    Values::List(args) => {
                        let mut b = Bound::AtMost(1);
                        for arg in args {
                            if let Arg::Param(index) = arg {
                                b = b.times(self.param_values(*index, attribute)?);
                            }
                        }
                        b
                    }
                },
                Filter::Integer {
                    attribute,
                    min,
                    max,
                } => {
                    if matches!(min, Arg::Param(_)) || matches!(max, Arg::Param(_)) {
                        Bound::Unbounded(format!("the range of {attribute}"))
                    } else {
                        Bound::AtMost(1)
                    }
                }
                Filter::Price { currency, min, max } => {
                    if [currency, min, max]
                        .iter()
                        .any(|a| matches!(a, Arg::Param(_)))
                    {
                        Bound::Unbounded("the price range".into())
                    } else {
                        Bound::AtMost(1)
                    }
                }
            });
        }
        Ok(bound)
    }

    /// Values an enum or bool parameter can take: the attribute's.
    fn param_values(&self, index: usize, attribute: &str) -> Result<Bound> {
        if self.definition.params[index].kind == ParamKind::Bool {
            return Ok(Bound::AtMost(2));
        }
        Ok(match (self.schema)(attribute)? {
            Some(def) if matches!(def.kind, AttributeKind::Enum | AttributeKind::EnumSet) => {
                Bound::AtMost(def.values.len() as u64)
            }
            _ => Bound::Unbounded(format!("the values of {attribute}")),
        })
    }
}
