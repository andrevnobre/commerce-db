//! The syntax tree of a shape: what the text says, before anything checks
//! what it means. Every node keeps the span it came from, for errors.

use std::fmt;

/// Where a node came from in the text, in bytes from its start.
///
/// Spans never take part in equality: two trees are equal when they say
/// the same thing, wherever it was written. That is what lets a tree be
/// printed and parsed back, and compared.
#[derive(Clone, Copy, Default)]
pub struct Span {
    /// The first byte.
    pub start: usize,
    /// One past the last byte.
    pub end: usize,
}

impl Span {
    /// The bytes from `start` to `end`.
    pub fn new(start: usize, end: usize) -> Span {
        Span { start, end }
    }

    /// From the start of `self` to the end of `other`.
    pub fn to(self, other: Span) -> Span {
        Span::new(self.start, other.end.max(self.start))
    }
}

impl PartialEq for Span {
    fn eq(&self, _: &Span) -> bool {
        true
    }
}

impl Eq for Span {}

impl fmt::Debug for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", self.start, self.end)
    }
}

/// A name, as written: names are case-sensitive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Name {
    /// The name.
    pub text: String,
    /// Where.
    pub span: Span,
}

/// A whole `DEFINE SHAPE` statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shape {
    /// What clients call it by.
    pub name: Name,
    /// Its parameters, in order. Their types follow from where they are
    /// used, which the checker works out.
    pub params: Vec<Name>,
    /// What it is for, in the provider's words.
    pub description: Option<String>,
    /// What it reads.
    pub body: Body,
    /// The whole statement.
    pub span: Span,
}

/// What a shape reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    /// `SELECT … FROM …`.
    Select(Select),
    /// `TRAVERSE edge FROM value`.
    Traverse(Traverse),
}

/// `SELECT fields FROM entity [WHERE …] [ORDER BY …] [LIMIT … | PAGE …]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Select {
    /// What each answer row holds.
    pub fields: Fields,
    /// The entity after `FROM`.
    pub from: Name,
    /// `WHERE` conditions, joined by `AND`.
    pub conditions: Vec<Condition>,
    /// `ORDER BY` keys, in order.
    pub order: Vec<Order>,
    /// `LIMIT` or `PAGE … SIZE`.
    pub size: Option<Size>,
    /// SQL the language does not have, met in this statement, in order.
    pub unsupported: Vec<Unsupported>,
}

/// `TRAVERSE edge FROM value [ORDER BY …] [LIMIT … | PAGE …]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Traverse {
    /// The edge, such as `RELATED_TO`.
    pub edge: Name,
    /// The product to start from.
    pub from: Value,
    /// `ORDER BY` keys.
    pub order: Vec<Order>,
    /// `LIMIT` or `PAGE … SIZE`.
    pub size: Option<Size>,
    /// SQL the language does not have, met in this statement.
    pub unsupported: Vec<Unsupported>,
}

/// What `SELECT` asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fields {
    /// `*`: the whole card.
    All(Span),
    /// Named fields, in order.
    List(Vec<Path>),
}

/// A field: `product.title`, `product.price['EUR']`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    /// The names between the dots: `product`, `title`.
    pub parts: Vec<Name>,
    /// A key in brackets after it, such as a currency.
    pub key: Option<Value>,
    /// Where.
    pub span: Span,
}

/// One condition of `WHERE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    /// `entity IN CATEGORY [TREE] value`.
    InCategory {
        /// The entity, normally `product`.
        entity: Name,
        /// Whether subcategories count.
        tree: bool,
        /// The category.
        category: Value,
        /// Where.
        span: Span,
    },
    /// `entity MATCHES TEXT value`: words a shopper typed.
    MatchesText {
        /// The entity.
        entity: Name,
        /// The text.
        text: Value,
        /// Where.
        span: Span,
    },
    /// `entity MATCHES value`: filters a shopper ticked.
    Matches {
        /// The entity.
        entity: Name,
        /// The filters.
        filters: Value,
        /// Where.
        span: Span,
    },
    /// `field = value`.
    Equals {
        /// The field.
        field: Path,
        /// The value.
        value: Value,
        /// Where.
        span: Span,
    },
    /// `field IN (value, …)` or `field IN $list`.
    In {
        /// The field.
        field: Path,
        /// The values.
        values: Values,
        /// Where.
        span: Span,
    },
    /// `field BETWEEN low AND high`, both included.
    Between {
        /// The field.
        field: Path,
        /// The lowest.
        low: Value,
        /// The highest.
        high: Value,
        /// Where.
        span: Span,
    },
    /// `PURCHASABLE`: only what can be bought now.
    Purchasable(Span),
}

impl Condition {
    /// Where the condition is.
    pub fn span(&self) -> Span {
        match self {
            Condition::InCategory { span, .. }
            | Condition::MatchesText { span, .. }
            | Condition::Matches { span, .. }
            | Condition::Equals { span, .. }
            | Condition::In { span, .. }
            | Condition::Between { span, .. }
            | Condition::Purchasable(span) => *span,
        }
    }
}

/// The values of `IN`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Values {
    /// `(a, b, c)`.
    List(Vec<Value>),
    /// `$list`.
    Param(Name),
}

/// One `ORDER BY` key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    /// What to order by.
    pub key: Key,
    /// `DESC` if written; ascending otherwise.
    pub descending: bool,
    /// Whether `ASC` or `DESC` was written.
    pub explicit: bool,
    /// Where.
    pub span: Span,
}

/// What `ORDER BY` names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    /// A field, such as `product.price['EUR']`.
    Field(Path),
    /// A built-in order, such as `rank`, `newest` or `relevance`.
    Word(Name),
}

/// How many rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Size {
    /// `LIMIT n`.
    Limit(Value),
    /// `PAGE p SIZE n`.
    Page {
        /// The page, from 0.
        page: Value,
        /// Rows per page.
        size: Value,
    },
}

/// A value in the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// `$name`.
    Param(Name),
    /// `'text'`.
    Str(String, Span),
    /// A number as written, with its sign: `24`, `-3`, `12.50`.
    Number(String, Span),
    /// `TRUE` or `FALSE`.
    Bool(bool, Span),
}

impl Value {
    /// Where the value is.
    pub fn span(&self) -> Span {
        match self {
            Value::Param(name) => name.span,
            Value::Str(_, span) | Value::Number(_, span) | Value::Bool(_, span) => *span,
        }
    }
}

/// SQL met in a shape that the language does not have. Parsed only so
/// that the checker can name it and say what to use instead, rather than
/// the parser stopping at it as at a typo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsupported {
    /// What it is.
    pub what: Construct,
    /// The text, as written: printed back as is.
    pub text: String,
    /// Where.
    pub span: Span,
}

/// The SQL constructs the language refuses, by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Construct {
    /// `JOIN`, of any kind.
    Join,
    /// `OR` between conditions.
    Or,
    /// `NOT`.
    Not,
    /// `GROUP BY`.
    GroupBy,
    /// `HAVING`.
    Having,
    /// A function call in a field or condition, such as `COUNT(…)`.
    Function(String),
    /// `(SELECT …)`.
    Subquery,
    /// `DISTINCT`.
    Distinct,
    /// `UNION`, `INTERSECT`, `EXCEPT`.
    SetOperation(String),
    /// `OFFSET`.
    Offset,
    /// A comparison other than `=`: `<`, `>`, `<=`, `>=`, `<>`.
    Comparison(String),
    /// `LIKE` or `ILIKE`.
    Like,
    /// `IS NULL`, `IS NOT NULL`.
    IsNull,
    /// Arithmetic: `+`, `-`, `*`, `/`.
    Arithmetic,
    /// `AS` to rename a field.
    Alias,
}

impl fmt::Display for Construct {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Construct::Join => f.write_str("JOIN"),
            Construct::Or => f.write_str("OR"),
            Construct::Not => f.write_str("NOT"),
            Construct::GroupBy => f.write_str("GROUP BY"),
            Construct::Having => f.write_str("HAVING"),
            Construct::Function(name) => write!(f, "{name}(…)"),
            Construct::Subquery => f.write_str("a subquery"),
            Construct::Distinct => f.write_str("DISTINCT"),
            Construct::SetOperation(word) => f.write_str(word),
            Construct::Offset => f.write_str("OFFSET"),
            Construct::Comparison(op) => write!(f, "the comparison {op}"),
            Construct::Like => f.write_str("LIKE"),
            Construct::IsNull => f.write_str("IS NULL"),
            Construct::Arithmetic => f.write_str("arithmetic"),
            Construct::Alias => f.write_str("AS"),
        }
    }
}

impl Shape {
    /// Every unsupported construct in the shape, in text order.
    pub fn unsupported(&self) -> &[Unsupported] {
        match &self.body {
            Body::Select(select) => &select.unsupported,
            Body::Traverse(traverse) => &traverse.unsupported,
        }
    }
}
