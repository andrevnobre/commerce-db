//! The shape language: the text a provider registers a shape with,
//! parsed into a syntax tree (`docs/design.md` §7, *The registration
//! DSL*; §14, *The shape language*).
//!
//! ```text
//! DEFINE SHAPE sale_reds (category, country, limit)
//!   DESCRIPTION 'Red wines on sale, cheapest first'
//! AS
//!   SELECT product.id, product.title, product.price
//!   FROM product
//!   WHERE product IN CATEGORY TREE $category
//!     AND product.colour = 'red'
//!     AND product.country = $country
//!   ORDER BY product.price['EUR']
//!   LIMIT $limit;
//! ```
//!
//! This crate knows only form. Whether `colour` is an attribute of the
//! tenant, or whether a construct can be kept fresh, is decided by the
//! checker, which reads the tree [`parse`] returns. Common SQL the
//! language does not have — joins, `OR`, aggregates, subqueries — is
//! parsed into [`Unsupported`] nodes rather than stopping the parser, so
//! that the refusal can explain itself.
//!
//! A tree prints back as text in one canonical layout ([`Shape`]'s
//! `Display`), and parsing that text gives the same tree.

mod ast;
mod error;
mod lexer;
mod parser;
mod print;

pub use ast::{
    Body, Condition, Construct, Fields, Key, Name, Order, Path, Select, Shape, Size, Span,
    Traverse, Unsupported, Value, Values,
};
pub use error::{Error, Position};
pub use parser::parse;

/// The longest shape text parsed, in bytes.
pub const MAX_LEN: usize = 16 * 1024;

/// How deep conditions may nest in parentheses.
pub const MAX_DEPTH: usize = 16;

#[cfg(test)]
mod tests;

/// Whether `word` starts a clause, where a name can't stand (for tests).
#[cfg(test)]
fn parser_clause_word(word: &str) -> bool {
    parser::is_clause(word)
}
