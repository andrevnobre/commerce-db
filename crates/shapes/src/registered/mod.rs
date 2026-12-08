//! Shapes registered through the shape language (`docs/design.md` §7,
//! §14 *Registered shapes*).
//!
//! A provider's `DEFINE SHAPE` text is parsed by the `define` crate, then
//! checked here against the tenant's attribute schema and the rules of
//! what can be kept fresh ([`check`]). What comes out is a [`Definition`]:
//! the shape's parameters with their types, the columns of its answer,
//! and a [`Plan`] built only from reads the catalog already does — so no
//! registration ever builds an index.
//!
//! Plans are of two kinds. A **walk** reads one product, one category's
//! direct members in rank order, or one product's related block, and
//! records the tags of what it read, as the hand-written shapes do: its
//! answers are kept and dropped by the closure. An **index** plan is a
//! search — a category with its subcategories, the words a shopper typed,
//! or the whole catalog, ordered and paged by the indexes — and, like
//! `search_products`, is computed on every call.

mod check;
mod cost;
mod refusals;
mod registry;
mod run;

use std::collections::BTreeSet;
use std::fmt;

use catalog::AttributeKind;
use define::{Position, Span};

pub use check::check;
pub use cost::{Bound, Cost, FAN_OUT_WARNING};
pub use registry::Registered;
pub(crate) use registry::Registry;
pub use run::{Call, Cell, Input, Rows, call_fresh};

/// Most rows a registered shape answers with.
pub const MAX_ROWS: u32 = 100;

/// A checked shape: everything needed to run it, describe it and cost it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    /// What clients call it by.
    pub name: String,
    /// What it is for, in the provider's words.
    pub description: Option<String>,
    /// Its parameters, in declared order.
    pub params: Vec<Param>,
    /// What each row of its answer holds, in order.
    pub columns: Vec<Column>,
    /// How it is answered.
    pub plan: Plan,
    /// The tenant's attributes it reads, in fields or conditions.
    pub attributes: BTreeSet<String>,
    /// The enum values it writes, as (attribute, value): the schema may
    /// not rename one while the shape is registered.
    pub values: BTreeSet<(String, String)>,
    /// The shape in canonical form.
    pub text: String,
}

impl Definition {
    /// Whether its answers are kept and dropped by the closure, rather
    /// than computed on every call.
    pub fn kept(&self) -> bool {
        !matches!(self.plan, Plan::Index { .. })
    }
}

/// A parameter and its type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    /// Its name, without `$`.
    pub name: String,
    /// Its type, from where it is used.
    pub kind: ParamKind,
}

/// The type of a parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParamKind {
    /// Text: an id, an enum value, words to search, a currency.
    Text,
    /// A whole number: a size, a page, minor units of a price, or an
    /// integer attribute's scaled value.
    Integer,
    /// True or false.
    Bool,
    /// Several texts: enum values for `IN`.
    TextList,
    /// Filters a shopper ticked, as `facet_counts` takes them.
    Filters,
}

impl fmt::Display for ParamKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ParamKind::Text => "text",
            ParamKind::Integer => "integer",
            ParamKind::Bool => "bool",
            ParamKind::TextList => "list of text",
            ParamKind::Filters => "filters",
        })
    }
}

/// One column of a registered shape's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    /// Its name: the field's, without `product.`.
    pub name: String,
    /// What it holds.
    pub field: Field,
}

/// A product field a shape can answer with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Field {
    /// The external id.
    Id,
    /// The title.
    Title,
    /// The description.
    Description,
    /// The price a card shows: the lowest the product can be bought at.
    Price,
    /// Whether any variant can be bought now.
    Purchasable,
    /// A product-level attribute's value.
    Attribute {
        /// Its name.
        name: String,
        /// Its type.
        kind: AttributeKind,
    },
}

impl Field {
    /// Whether a product card holds it, so that its tag is enough: the
    /// others are on the whole product.
    pub fn on_card(&self) -> bool {
        matches!(
            self,
            Field::Id | Field::Title | Field::Price | Field::Purchasable
        )
    }
}

/// How a registered shape is answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// One product by id: `WHERE product.id = $id`. Kept.
    Product {
        /// The product's external id.
        id: Arg,
    },
    /// A category's direct members in rank order, narrowed by filters:
    /// `IN CATEGORY $c`. Kept.
    Category {
        /// The category's external id.
        category: Arg,
        /// What a product must pass.
        filters: Filters,
        /// How many.
        size: Size,
    },
    /// A product's related block, in the merchant's order:
    /// `TRAVERSE RELATED_TO FROM $p`. Kept.
    Related {
        /// The product's external id.
        product: Arg,
        /// How many.
        size: Size,
    },
    /// A search: a category tree, words, or the whole catalog, ordered and
    /// paged by the indexes. Computed per call.
    Index {
        /// Words a shopper typed.
        text: Option<Arg>,
        /// A category, with its subcategories.
        category: Option<Arg>,
        /// What a product must pass.
        filters: Filters,
        /// The order.
        sort: Sort,
        /// How many.
        size: Size,
    },
}

/// A value a plan reads: written in the shape, or passed in a call.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Arg {
    /// The parameter at this position.
    Param(usize),
    /// Text written in the shape.
    Text(String),
    /// A whole number written in the shape, already scaled.
    Integer(i64),
    /// A bool written in the shape.
    Bool(bool),
}

/// What a product must pass. A product passes when one of its variants
/// passes every filter, as for `facet_counts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filters {
    /// Written in the shape.
    pub fixed: Vec<Filter>,
    /// The parameter holding the shopper's filters, if any.
    pub param: Option<usize>,
    /// Only products with a variant that can be bought now.
    pub purchasable: bool,
}

/// One filter written in a shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filter {
    /// An enum, enum set or bool attribute has one of these values.
    Values {
        /// The attribute.
        attribute: String,
        /// The values.
        values: Values,
    },
    /// An integer attribute is in a range, both ends included.
    Integer {
        /// The attribute.
        attribute: String,
        /// The lowest, scaled.
        min: Arg,
        /// The highest, scaled.
        max: Arg,
    },
    /// The price in a currency is in a range, in minor units.
    Price {
        /// The ISO 4217 code.
        currency: Arg,
        /// The lowest.
        min: Arg,
        /// The highest.
        max: Arg,
    },
}

/// The values of a [`Filter::Values`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Values {
    /// Written in the shape, or one parameter each.
    List(Vec<Arg>),
    /// A list parameter.
    Param(usize),
}

/// The order of an index plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sort {
    /// The category's own order, then its subcategories'.
    Rank,
    /// The newest first.
    Newest,
    /// By how well the words match.
    Relevance,
    /// By price in a currency.
    Price {
        /// The ISO 4217 code.
        currency: Arg,
        /// Highest first.
        descending: bool,
    },
}

/// How many rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Size {
    /// The first `n`. The answer doesn't say whether there are more.
    Limit(Arg),
    /// Page `page`, from 0, of `size` rows.
    Page {
        /// The page.
        page: Arg,
        /// Rows per page.
        size: Arg,
    },
}

/// Why a shape was refused: what, where, why, and what to do instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// What is wrong.
    pub message: String,
    /// The text it is about.
    pub span: Span,
    /// Why it can't be, when that isn't obvious.
    pub why: Option<String>,
    /// What to write instead.
    pub instead: Option<String>,
}

impl Problem {
    pub(crate) fn new(message: impl Into<String>, span: Span) -> Problem {
        Problem {
            message: message.into(),
            span,
            why: None,
            instead: None,
        }
    }

    pub(crate) fn why(mut self, why: impl Into<String>) -> Problem {
        self.why = Some(why.into());
        self
    }

    pub(crate) fn instead(mut self, instead: impl Into<String>) -> Problem {
        self.instead = Some(instead.into());
        self
    }

    /// Where it starts in `text`.
    pub fn position(&self, text: &str) -> Position {
        Position::of(text, self.span.start)
    }

    /// The problem shown against `text`: message, place, the text
    /// underlined, then why and what instead.
    pub fn render(&self, text: &str) -> String {
        let mut shown = define::Error::new(self.message.clone(), self.span).render(text);
        if let Some(why) = &self.why {
            shown.push_str("\n  ");
            shown.push_str(why);
        }
        if let Some(instead) = &self.instead {
            shown.push_str("\n  Instead: ");
            shown.push_str(instead);
        }
        shown
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        if let Some(why) = &self.why {
            write!(f, ". {why}")?;
        }
        if let Some(instead) = &self.instead {
            write!(f, " Instead: {instead}")?;
        }
        Ok(())
    }
}

/// Why a shape's text was not accepted: every problem found, in text
/// order. A parse error stops at the first; the checker reports all.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", .problems.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
pub struct Refused {
    /// The problems.
    pub problems: Vec<Problem>,
}

impl Refused {
    /// Every problem shown against `text`.
    pub fn render(&self, text: &str) -> String {
        self.problems
            .iter()
            .map(|problem| problem.render(text))
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

#[cfg(test)]
mod tests;
