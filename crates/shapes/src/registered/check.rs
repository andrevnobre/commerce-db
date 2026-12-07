//! A parsed shape checked against a tenant's attribute schema and the
//! rules of what can be kept fresh, into a [`Definition`].
//!
//! Every problem found is reported, not only the first: they are mostly
//! independent, and a provider fixing a shape wants the whole list.

use std::collections::{BTreeSet, HashMap};

use catalog::{AttributeDef, AttributeKind};
use define::{Body, Condition, Fields, Key, Name, Order, Path, Span, Value};

use super::refusals::refuse;
use super::{
    Arg, Column, Definition, Field, Filter, Filters, MAX_ROWS, Param, ParamKind, Plan, Problem,
    Refused, Size, Sort, Values,
};
use crate::{BUILT_IN, Error, Result};

/// Longest description, in characters.
pub const MAX_DESCRIPTION: usize = 1024;

/// Most parameters a shape declares.
pub const MAX_PARAMS: usize = 16;

/// Checks `text` against the tenant schema `schema` answers from: the
/// attribute of a name, if the tenant has it. Fails with
/// [`Error::Refused`] listing every problem, or [`Error::Catalog`] if the
/// schema could not be read.
pub fn check(
    text: &str,
    schema: &dyn Fn(&str) -> catalog::Result<Option<AttributeDef>>,
) -> Result<Definition> {
    let shape = define::parse(text).map_err(|error| {
        Error::Refused(Refused {
            problems: vec![Problem::new(error.message, error.span)],
        })
    })?;
    let mut checker = Checker {
        schema,
        attributes: HashMap::new(),
        params: shape
            .params
            .iter()
            .map(|name| (name.clone(), None))
            .collect(),
        problems: shape.unsupported().iter().map(refuse).collect(),
        used: BTreeSet::new(),
        values: BTreeSet::new(),
    };
    checker.header(&shape)?;
    let (plan, columns) = match &shape.body {
        Body::Select(select) => checker.select(select, shape.span)?,
        Body::Traverse(traverse) => checker.traverse(traverse, shape.span)?,
    };
    let mut params = Vec::new();
    for (name, kind) in &checker.params {
        match kind {
            Some(kind) => params.push(Param {
                name: name.text.clone(),
                kind: *kind,
            }),
            None => checker.problems.push(
                Problem::new(format!("parameter {} is never used", name.text), name.span)
                    .why("Its type comes from where it is used.")
                    .instead("use it, or leave it out of the parentheses."),
            ),
        }
    }
    if !checker.problems.is_empty() {
        let mut problems = checker.problems;
        problems.sort_by_key(|problem| problem.span.start);
        return Err(Error::Refused(Refused { problems }));
    }
    Ok(Definition {
        name: shape.name.text.clone(),
        description: shape.description.clone(),
        params,
        columns,
        plan: plan.expect("a plan when there is no problem"),
        attributes: checker.used,
        values: checker.values,
        text: shape.to_string(),
    })
}

struct Checker<'a> {
    schema: &'a dyn Fn(&str) -> catalog::Result<Option<AttributeDef>>,
    /// Attributes looked up so far.
    attributes: HashMap<String, Option<AttributeDef>>,
    /// Each declared parameter, with its type once a use gave it one.
    params: Vec<(Name, Option<ParamKind>)>,
    problems: Vec<Problem>,
    /// The attributes the shape reads.
    used: BTreeSet<String>,
    /// The enum values it writes.
    values: BTreeSet<(String, String)>,
}

/// The fields a card holds, which `*` and `TRAVERSE` answer with.
fn card() -> Vec<Column> {
    [
        ("id", Field::Id),
        ("title", Field::Title),
        ("price", Field::Price),
        ("purchasable", Field::Purchasable),
    ]
    .into_iter()
    .map(|(name, field)| Column {
        name: name.to_owned(),
        field,
    })
    .collect()
}

const FIELDS: &str =
    "id, title, description, price, purchasable, or one of the tenant's attributes";

impl Checker<'_> {
    fn problem(&mut self, problem: Problem) {
        self.problems.push(problem);
    }

    fn header(&mut self, shape: &define::Shape) -> Result<()> {
        let name = &shape.name;
        if BUILT_IN.contains(&name.text.as_str()) {
            self.problem(
                Problem::new(format!("{} is a built-in shape", name.text), name.span)
                    .instead("give the shape a name of its own."),
            );
        }
        if !is_snake_case(&name.text) {
            self.problem(
                Problem::new(
                    format!("a shape's name is lower case, digits and _: {}", name.text),
                    name.span,
                )
                .instead(format!("{}.", name.text.to_lowercase())),
            );
        }
        if shape.params.len() > MAX_PARAMS {
            self.problem(
                Problem::new(
                    format!("a shape has at most {MAX_PARAMS} parameters"),
                    shape.params[MAX_PARAMS].span,
                )
                .instead("pass the shopper's filters as one parameter: product MATCHES $filters."),
            );
        }
        if let Some(description) = &shape.description
            && description.chars().count() > MAX_DESCRIPTION
        {
            self.problem(
                Problem::new(
                    format!("a description is at most {MAX_DESCRIPTION} characters"),
                    shape.name.span,
                )
                .instead("say what the shape is for in a sentence or two."),
            );
        }
        Ok(())
    }

    // ---- bodies ----

    fn select(
        &mut self,
        select: &define::Select,
        whole: Span,
    ) -> Result<(Option<Plan>, Vec<Column>)> {
        if select.from.text != "product" {
            self.problem(
                Problem::new(
                    format!("shapes read products, not {}", select.from.text),
                    select.from.span,
                )
                .why("A product is what every answer row is.")
                .instead(
                    "FROM product, reaching categories through IN CATEGORY and related \
                     products through TRAVERSE RELATED_TO.",
                ),
            );
        }
        let columns = self.fields(&select.fields)?;

        // Where products come from.
        let mut by_id: Option<(Arg, Span)> = None;
        let mut category: Option<(Arg, bool, Span)> = None;
        let mut text: Option<(Arg, Span)> = None;
        let mut filters = Filters::default();
        let mut filtered: Vec<(String, Span)> = Vec::new();
        let mut matches_span: Option<Span> = None;
        for condition in &select.conditions {
            match condition {
                Condition::InCategory {
                    entity,
                    tree,
                    category: value,
                    span,
                } => {
                    self.entity(entity);
                    let arg = self.arg(value, ParamKind::Text);
                    if category.is_some() {
                        self.problem(
                            Problem::new("a shape reads one category", *span)
                                .instead("register a shape for each, or use IN CATEGORY TREE for a category with its subcategories."),
                        );
                    } else if let Some(arg) = arg {
                        category = Some((arg, *tree, *span));
                    }
                }
                Condition::MatchesText {
                    entity,
                    text: value,
                    span,
                } => {
                    self.entity(entity);
                    let arg = self.arg(value, ParamKind::Text);
                    if text.is_some() {
                        self.problem(
                            Problem::new("a shape matches text once", *span)
                                .instead("put every word in one parameter."),
                        );
                    } else if let Some(arg) = arg {
                        text = Some((arg, *span));
                    }
                }
                Condition::Matches {
                    entity,
                    filters: value,
                    span,
                } => {
                    self.entity(entity);
                    if matches_span.is_some() {
                        self.problem(
                            Problem::new("a shape takes the shopper's filters once", *span)
                                .instead("one $parameter holds them all."),
                        );
                    }
                    matches_span = Some(*span);
                    match value {
                        Value::Param(_) => {
                            if let Some(Arg::Param(index)) = self.arg(value, ParamKind::Filters) {
                                filters.param = Some(index);
                            }
                        }
                        _ => self.problem(
                            Problem::new(
                                "MATCHES takes the shopper's filters as a $parameter",
                                value.span(),
                            )
                            .instead("product.colour = 'red' for a filter written in the shape."),
                        ),
                    }
                }
                Condition::Purchasable(_) => filters.purchasable = true,
                Condition::Equals { field, value, span }
                    if self.field_name(field) == Some("id") =>
                {
                    if let Some(arg) = self.arg(value, ParamKind::Text) {
                        by_id = Some((arg, *span));
                    }
                }
                condition => {
                    if let Some((filter, attribute)) = self.filter(condition)? {
                        let span = condition.span();
                        if filtered.iter().any(|(a, _)| *a == attribute) {
                            self.problem(
                                Problem::new(
                                    format!("{attribute} has a condition already"),
                                    span,
                                )
                                .why("A product passes when one variant passes every condition, one per attribute.")
                                .instead("one condition per attribute: IN for several values, BETWEEN for a range."),
                            );
                        } else {
                            filtered.push((attribute, span));
                            filters.fixed.push(filter);
                        }
                    }
                }
            }
        }

        let plan = if let Some((id, span)) = by_id {
            let others = select.conditions.len() > 1;
            if others {
                self.problem(
                    Problem::new(
                        "a shape by id reads one product, with no other condition",
                        span,
                    )
                    .instead(
                        "leave the other conditions out, or read the product's category instead.",
                    ),
                );
            }
            if let Some(order) = select.order.first() {
                self.problem(
                    Problem::new("one product needs no ORDER BY", order.span)
                        .instead("leave it out."),
                );
            }
            if select.size.is_some() {
                self.problem(
                    Problem::new("one product needs no LIMIT", whole).instead("leave it out."),
                );
            }
            Some(Plan::Product { id })
        } else if let Some((category, false, _)) = category.clone() {
            if let Some((_, text_span)) = &text {
                self.problem(
                    Problem::new(
                        "text is matched over a category with its subcategories",
                        *text_span,
                    )
                    .why(
                        "The term index covers a category tree, not one category's direct members.",
                    )
                    .instead("product IN CATEGORY TREE $category."),
                );
            }
            for order in &select.order {
                if !matches!(&order.key, Key::Word(word) if word.text == "rank") || order.descending
                {
                    self.problem(
                        Problem::new("a category's direct members are listed in rank order", order.span)
                            .why("Any other order would read every member on every change to any of them.")
                            .instead(
                                "IN CATEGORY TREE, which the indexes order by price, newest or \
                                 rank; or leave ORDER BY out.",
                            ),
                    );
                }
            }
            if select.order.len() > 1 {
                self.problem(
                    Problem::new("one ORDER BY key", select.order[1].span)
                        .instead("ORDER BY rank, or leave it out."),
                );
            }
            let size = self.size(select.size.as_ref(), whole);
            size.map(|size| Plan::Category {
                category,
                filters: filters.clone(),
                size,
            })
        } else {
            let sort = self.sort(&select.order, category.is_some(), text.is_some());
            let size = self.size(select.size.as_ref(), whole);
            match (sort, size) {
                (Some(sort), Some(size)) => Some(Plan::Index {
                    text: text.map(|(arg, _)| arg),
                    category: category.map(|(arg, _, _)| arg),
                    filters: filters.clone(),
                    sort,
                    size,
                }),
                _ => None,
            }
        };
        Ok((plan, columns))
    }

    fn traverse(
        &mut self,
        traverse: &define::Traverse,
        whole: Span,
    ) -> Result<(Option<Plan>, Vec<Column>)> {
        if traverse.edge.text != "RELATED_TO" {
            self.problem(
                Problem::new(
                    format!("the catalog has no {} edge", traverse.edge.text),
                    traverse.edge.span,
                )
                .why("Edges are the relationships the catalog keeps: today, a product's related block.")
                .instead("TRAVERSE RELATED_TO FROM $product."),
            );
        }
        let product = self.arg(&traverse.from, ParamKind::Text);
        if let Some(order) = traverse.order.first() {
            self.problem(
                Problem::new("a related block is in the merchant's order", order.span)
                    .why("The edge keeps its products in the order the merchant set; the catalog keeps no weight on it.")
                    .instead("leave ORDER BY out."),
            );
        }
        let size = self.size(traverse.size.as_ref(), whole);
        let plan = match (product, size) {
            (Some(product), Some(size)) => Some(Plan::Related { product, size }),
            _ => None,
        };
        Ok((plan, card()))
    }

    // ---- pieces ----

    fn fields(&mut self, fields: &Fields) -> Result<Vec<Column>> {
        let paths = match fields {
            Fields::All(_) => return Ok(card()),
            Fields::List(paths) => paths,
        };
        let mut columns: Vec<Column> = Vec::new();
        for path in paths {
            let Some(name) = self.field_name(path).map(str::to_owned) else {
                continue;
            };
            if path.key.is_some() {
                self.problem(
                    Problem::new("a field in SELECT takes no [key]", path.span)
                        .instead("product.price, the price a card shows."),
                );
                continue;
            }
            let field = match name.as_str() {
                "id" => Field::Id,
                "title" => Field::Title,
                "description" => Field::Description,
                "price" => Field::Price,
                "purchasable" => Field::Purchasable,
                _ => match self.attribute(&name, path.span)? {
                    Some(def) => Field::Attribute {
                        name: def.name.clone(),
                        kind: def.kind,
                    },
                    None => continue,
                },
            };
            if columns.iter().any(|column| column.name == name) {
                self.problem(
                    Problem::new(format!("{name} is selected twice"), path.span)
                        .instead("select it once."),
                );
                continue;
            }
            columns.push(Column { name, field });
        }
        Ok(columns)
    }

    /// The field a path names: `product.x` gives `x`. Reports a path that
    /// is not one.
    fn field_name<'p>(&mut self, path: &'p Path) -> Option<&'p str> {
        let entity = &path.parts[0];
        if entity.text != "product" {
            self.problem(
                Problem::new(format!("unknown entity {}", entity.text), entity.span).instead(
                    format!(
                        "product.{}",
                        path.parts.last().map_or("id", |p| p.text.as_str())
                    ),
                ),
            );
            return None;
        }
        match path.parts.len() {
            1 => {
                self.problem(
                    Problem::new("name a field of the product", path.span)
                        .instead(format!("product.title; the fields are {FIELDS}.")),
                );
                None
            }
            2 => Some(path.parts[1].text.as_str()),
            _ => {
                self.problem(
                    Problem::new("a product's fields have no fields of their own", path.span)
                        .instead(format!("product.{}.", path.parts[1].text)),
                );
                None
            }
        }
    }

    fn entity(&mut self, entity: &Name) {
        if entity.text != "product" {
            self.problem(
                Problem::new(format!("unknown entity {}", entity.text), entity.span)
                    .instead("product."),
            );
        }
    }

    /// The tenant's attribute `name`, recorded as used; reported if the
    /// tenant has none.
    fn attribute(&mut self, name: &str, span: Span) -> Result<Option<AttributeDef>> {
        if !self.attributes.contains_key(name) {
            let def = (self.schema)(name)?;
            self.attributes.insert(name.to_owned(), def);
        }
        let def = self.attributes[name].clone();
        match &def {
            Some(def) => {
                self.used.insert(def.name.clone());
            }
            None => self.problem(
                Problem::new(
                    format!("the product has no field or attribute {name}"),
                    span,
                )
                .why("Attributes are the tenant's own, declared before any product carries them.")
                .instead(format!("one of {FIELDS}, or declare the attribute first.")),
            ),
        }
        Ok(def)
    }

    /// A condition on a field, as a filter, with the attribute it is on
    /// (`price` for prices).
    fn filter(&mut self, condition: &Condition) -> Result<Option<(Filter, String)>> {
        let (field, span) = match condition {
            Condition::Equals { field, span, .. }
            | Condition::In { field, span, .. }
            | Condition::Between { field, span, .. } => (field, *span),
            _ => unreachable!("sources and flags are read by the caller"),
        };
        let Some(name) = self.field_name(field).map(str::to_owned) else {
            return Ok(None);
        };
        match name.as_str() {
            "price" => return Ok(self.price(condition, field).map(|f| (f, name))),
            "title" | "description" => {
                self.problem(
                    Problem::new(format!("the {name} is matched as text, not compared"), span)
                        .instead("product MATCHES TEXT $words."),
                );
                return Ok(None);
            }
            "purchasable" => {
                self.problem(
                    Problem::new("purchasable is a condition of its own", span)
                        .instead("PURCHASABLE."),
                );
                return Ok(None);
            }
            "id" => {
                self.problem(
                    Problem::new("a product is read by one id", span)
                        .instead("product.id = $id, alone."),
                );
                return Ok(None);
            }
            _ => {}
        }
        if field.key.is_some() {
            self.problem(
                Problem::new("only a price takes a [currency]", field.span)
                    .instead(format!("product.{name}.")),
            );
            return Ok(None);
        }
        let Some(def) = self.attribute(&name, field.span)? else {
            return Ok(None);
        };
        let filter = match (condition, def.kind) {
            (_, AttributeKind::Text) => {
                self.problem(
                    Problem::new(format!("{name} is a text attribute"), span)
                        .why("Text attributes are searched, not indexed by value.")
                        .instead("product MATCHES TEXT $words."),
                );
                None
            }
            (Condition::Equals { value, .. }, AttributeKind::Enum | AttributeKind::EnumSet) => {
                self.enum_value(value, &def).map(|arg| Filter::Values {
                    attribute: name.clone(),
                    values: Values::List(vec![arg]),
                })
            }
            (Condition::Equals { value, .. }, AttributeKind::Bool) => {
                self.arg(value, ParamKind::Bool).map(|arg| Filter::Values {
                    attribute: name.clone(),
                    values: Values::List(vec![arg]),
                })
            }
            (Condition::Equals { value, .. }, AttributeKind::Integer { scale }) => {
                self.integer(value, scale).map(|arg| Filter::Integer {
                    attribute: name.clone(),
                    min: arg.clone(),
                    max: arg,
                })
            }
            (
                Condition::In { values, .. },
                AttributeKind::Enum | AttributeKind::EnumSet | AttributeKind::Bool,
            ) => {
                let bool = def.kind == AttributeKind::Bool;
                let values = match values {
                    define::Values::Param(param) => {
                        if bool {
                            self.problem(
                                Problem::new("a bool is one value", param.span)
                                    .instead(format!("product.{name} = ${}", param.text)),
                            );
                            None
                        } else {
                            match self.arg(&Value::Param(param.clone()), ParamKind::TextList) {
                                Some(Arg::Param(index)) => Some(Values::Param(index)),
                                _ => None,
                            }
                        }
                    }
                    define::Values::List(list) => {
                        let args: Vec<Option<Arg>> = list
                            .iter()
                            .map(|value| {
                                if bool {
                                    self.arg(value, ParamKind::Bool)
                                } else {
                                    self.enum_value(value, &def)
                                }
                            })
                            .collect();
                        args.into_iter()
                            .collect::<Option<Vec<_>>>()
                            .map(Values::List)
                    }
                };
                values.map(|values| Filter::Values {
                    attribute: name.clone(),
                    values,
                })
            }
            (Condition::In { .. }, AttributeKind::Integer { .. }) => {
                self.problem(
                    Problem::new(format!("{name} is a number: give it a range"), span)
                        .instead(format!("product.{name} BETWEEN $min AND $max.")),
                );
                None
            }
            (Condition::Between { low, high, .. }, AttributeKind::Integer { scale }) => {
                let min = self.integer(low, scale);
                let max = self.integer(high, scale);
                match (min, max) {
                    (Some(min), Some(max)) => Some(Filter::Integer {
                        attribute: name.clone(),
                        min,
                        max,
                    }),
                    _ => None,
                }
            }
            (Condition::Between { .. }, _) => {
                self.problem(
                    Problem::new(format!("{name} has values, not a range"), span)
                        .instead(format!("product.{name} IN ('a', 'b').")),
                );
                None
            }
            _ => unreachable!("every condition on a field is covered"),
        };
        Ok(filter.map(|filter| (filter, name)))
    }

    fn price(&mut self, condition: &Condition, field: &Path) -> Option<Filter> {
        let Some(currency) = &field.key else {
            self.problem(
                Problem::new("a price is in a currency", field.span)
                    .why("Products may be priced in several; a range in one says nothing of another.")
                    .instead("product.price['EUR'] BETWEEN $min AND $max, in minor units (1990 for 19.90)."),
            );
            return None;
        };
        let currency = self.currency(currency);
        match condition {
            Condition::Between { low, high, .. } => {
                let min = self.minor_units(low);
                let max = self.minor_units(high);
                Some(Filter::Price {
                    currency: currency?,
                    min: min?,
                    max: max?,
                })
            }
            _ => {
                self.problem(
                    Problem::new("a price is compared as a range", condition.span())
                        .instead("product.price['EUR'] BETWEEN $min AND $max, in minor units."),
                );
                None
            }
        }
    }

    fn sort(&mut self, order: &[Order], category: bool, text: bool) -> Option<Sort> {
        if order.len() > 1 {
            self.problem(
                Problem::new("one ORDER BY key", order[1].span)
                    .why("Every order already ends with the newest product, so pages never shift on ties.")
                    .instead("keep the first key."),
            );
        }
        let Some(first) = order.first() else {
            return Some(if text {
                Sort::Relevance
            } else if category {
                Sort::Rank
            } else {
                Sort::Newest
            });
        };
        let one_way = |checker: &mut Self, word: &str| {
            if first.descending {
                checker.problem(
                    Problem::new(format!("{word} has one direction"), first.span)
                        .instead(format!("ORDER BY {word}.")),
                );
            }
        };
        match &first.key {
            Key::Word(word) => match word.text.as_str() {
                "rank" if category => {
                    one_way(self, "rank");
                    Some(Sort::Rank)
                }
                "rank" => {
                    self.problem(
                        Problem::new("rank is a category's order", word.span)
                            .instead("add product IN CATEGORY TREE $category, or ORDER BY newest."),
                    );
                    None
                }
                "newest" => {
                    one_way(self, "newest");
                    Some(Sort::Newest)
                }
                "relevance" if text => {
                    one_way(self, "relevance");
                    Some(Sort::Relevance)
                }
                "relevance" => {
                    self.problem(
                        Problem::new("relevance needs words to match", word.span)
                            .instead("add product MATCHES TEXT $words, or ORDER BY newest."),
                    );
                    None
                }
                other => {
                    self.problem(
                        Problem::new(format!("unknown order {other}"), word.span)
                            .instead("rank, newest, relevance or product.price['EUR']."),
                    );
                    None
                }
            },
            Key::Field(path) => {
                let name = self.field_name(path)?.to_owned();
                if name != "price" {
                    self.problem(
                        Problem::new(format!("the indexes don't order by {name}"), path.span)
                            .why("Ordering by an attribute needs a sort index for it, which the engine doesn't build yet.")
                            .instead("rank, newest, relevance or product.price['EUR']."),
                    );
                    return None;
                }
                let Some(currency) = &path.key else {
                    self.problem(
                        Problem::new("a price is ordered in a currency", path.span)
                            .instead("ORDER BY product.price['EUR']."),
                    );
                    return None;
                };
                let currency = self.currency(currency)?;
                Some(Sort::Price {
                    currency,
                    descending: first.descending,
                })
            }
        }
    }

    fn size(&mut self, size: Option<&define::Size>, whole: Span) -> Option<Size> {
        let Some(size) = size else {
            self.problem(
                Problem::new(
                    "a shape's answer must be bounded",
                    Span::new(whole.end, whole.end),
                )
                .why("Kept answers are bounded in memory, and so is the work of one call.")
                .instead(format!(
                    "LIMIT $limit or PAGE $page SIZE 24, at most {MAX_ROWS} rows."
                )),
            );
            return None;
        };
        match size {
            define::Size::Limit(limit) => self.rows(limit).map(Size::Limit),
            define::Size::Page { page, size } => {
                let page_span = page.span();
                let page = self.arg(page, ParamKind::Integer);
                let rows = self.rows(size);
                match (page, rows) {
                    (Some(Arg::Integer(n)), _) if n < 0 => {
                        self.problem(
                            Problem::new("pages count from 0", page_span)
                                .instead("PAGE 0 for the first."),
                        );
                        None
                    }
                    (Some(page), Some(size)) => Some(Size::Page { page, size }),
                    _ => None,
                }
            }
        }
    }

    /// A row count, 1 to [`MAX_ROWS`] when written in the shape.
    fn rows(&mut self, value: &Value) -> Option<Arg> {
        let arg = self.arg(value, ParamKind::Integer)?;
        if let Arg::Integer(n) = arg
            && !(1..=i64::from(MAX_ROWS)).contains(&n)
        {
            self.problem(
                Problem::new(
                    format!("a shape answers 1 to {MAX_ROWS} rows, not {n}"),
                    value.span(),
                )
                .why("Kept answers are bounded in memory, and so is the work of one call.")
                .instead(format!("at most {MAX_ROWS}, with PAGE $page for more.")),
            );
            return None;
        }
        Some(arg)
    }

    // ---- values ----

    /// `value` as an argument of type `kind`: a parameter takes the type,
    /// a literal must have it.
    fn arg(&mut self, value: &Value, kind: ParamKind) -> Option<Arg> {
        match value {
            Value::Param(name) => {
                let index = self.params.iter().position(|(p, _)| p.text == name.text)?;
                match self.params[index].1 {
                    None => self.params[index].1 = Some(kind),
                    Some(had) if had == kind => {}
                    Some(had) => {
                        self.problem(
                            Problem::new(
                                format!(
                                    "${} is used as {kind} here, and as {had} before",
                                    name.text
                                ),
                                name.span,
                            )
                            .why("A parameter has one type.")
                            .instead("declare a parameter for each use."),
                        );
                        return None;
                    }
                }
                Some(Arg::Param(index))
            }
            Value::Str(text, span) => match kind {
                ParamKind::Text => Some(Arg::Text(text.clone())),
                _ => self.wrong(kind, *span),
            },
            Value::Number(number, span) => match kind {
                ParamKind::Integer => match number.parse::<i64>() {
                    Ok(n) => Some(Arg::Integer(n)),
                    Err(_) => {
                        self.problem(
                            Problem::new(format!("{number} is not a whole number"), *span)
                                .instead("a whole number, such as 24."),
                        );
                        None
                    }
                },
                ParamKind::Text => {
                    self.problem(
                        Problem::new("text goes in single quotes", *span)
                            .instead(format!("'{number}'.")),
                    );
                    None
                }
                _ => self.wrong(kind, *span),
            },
            Value::Bool(b, span) => match kind {
                ParamKind::Bool => Some(Arg::Bool(*b)),
                _ => self.wrong(kind, *span),
            },
        }
    }

    fn wrong(&mut self, kind: ParamKind, span: Span) -> Option<Arg> {
        let instead = match kind {
            ParamKind::Text => "text in single quotes, such as 'red'",
            ParamKind::Integer => "a whole number, such as 24",
            ParamKind::Bool => "TRUE or FALSE",
            ParamKind::TextList => "a $parameter, or values in parentheses",
            ParamKind::Filters => "a $parameter",
        };
        self.problem(
            Problem::new(format!("expected {kind} here"), span).instead(format!("{instead}.")),
        );
        None
    }

    /// An enum value: a text parameter, or a literal the attribute declares.
    fn enum_value(&mut self, value: &Value, def: &AttributeDef) -> Option<Arg> {
        let arg = self.arg(value, ParamKind::Text)?;
        if let Arg::Text(text) = &arg
            && !def.values.iter().any(|v| v == text)
        {
            let values = if def.values.is_empty() {
                "it has none yet".to_owned()
            } else {
                format!("its values are {}", def.values.join(", "))
            };
            self.problem(
                Problem::new(
                    format!("'{text}' is not a value of {}", def.name),
                    value.span(),
                )
                .instead(format!("{values}.")),
            );
            return None;
        }
        if let Arg::Text(text) = &arg {
            self.values.insert((def.name.clone(), text.clone()));
        }
        Some(arg)
    }

    /// An integer attribute's value: a parameter in scaled units, or a
    /// literal with at most `scale` decimals, scaled.
    fn integer(&mut self, value: &Value, scale: u32) -> Option<Arg> {
        if let Value::Number(number, span) = value {
            return match scaled(number, scale) {
                Some(n) => Some(Arg::Integer(n)),
                None => {
                    self.problem(
                        Problem::new(
                            format!(
                                "{number} doesn't fit this attribute: at most {scale} decimals"
                            ),
                            *span,
                        )
                        .instead(format!("round it to {scale} decimals.")),
                    );
                    None
                }
            };
        }
        self.arg(value, ParamKind::Integer)
    }

    /// A price bound in minor units.
    fn minor_units(&mut self, value: &Value) -> Option<Arg> {
        if let Value::Number(number, span) = value
            && (number.contains('.') || number.starts_with('-'))
        {
            self.problem(
                Problem::new("prices are whole minor units", *span).instead("1990 for 19.90."),
            );
            return None;
        }
        self.arg(value, ParamKind::Integer)
    }

    fn currency(&mut self, value: &Value) -> Option<Arg> {
        let arg = self.arg(value, ParamKind::Text)?;
        if let Arg::Text(code) = &arg
            && !(code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase()))
        {
            self.problem(
                Problem::new(format!("'{code}' is not a currency code"), value.span())
                    .instead("three upper-case letters, such as 'EUR'."),
            );
            return None;
        }
        Some(arg)
    }
}

/// `number` times 10^`scale`, if it has at most `scale` decimals and fits.
fn scaled(number: &str, scale: u32) -> Option<i64> {
    let (negative, digits) = match number.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, number),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if fraction.len() > scale as usize {
        return None;
    }
    let mut value: i64 = whole.parse().ok()?;
    for _ in 0..scale {
        value = value.checked_mul(10)?;
    }
    let padded = format!("{fraction:0<width$}", width = scale as usize);
    if !padded.is_empty() {
        value = value.checked_add(padded.parse::<i64>().ok()?)?;
    }
    Some(if negative { -value } else { value })
}

fn is_snake_case(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}

#[cfg(test)]
pub(super) fn scaled_for_tests(number: &str, scale: u32) -> Option<i64> {
    scaled(number, scale)
}
