//! A tree back into text, in one canonical layout: keywords upper-case,
//! one clause per line. Parsing what it prints gives the same tree.
//! Unsupported constructs are left out: a shape holding one is refused
//! before anything would print it.

use std::fmt::{self, Display, Formatter, Write};

use crate::ast::{Body, Condition, Fields, Key, Order, Path, Shape, Size, Value, Values};

impl Display for Shape {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "DEFINE SHAPE {} (", self.name.text)?;
        for (i, param) in self.params.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            f.write_str(&param.text)?;
        }
        f.write_str(")\n")?;
        if let Some(description) = &self.description {
            f.write_str("  DESCRIPTION ")?;
            quoted(f, description)?;
            f.write_char('\n')?;
        }
        f.write_str("AS\n")?;
        match &self.body {
            Body::Select(select) => {
                f.write_str("  SELECT ")?;
                match &select.fields {
                    Fields::All(_) => f.write_char('*')?,
                    Fields::List(paths) => {
                        for (i, path) in paths.iter().enumerate() {
                            if i > 0 {
                                f.write_str(", ")?;
                            }
                            path.fmt(f)?;
                        }
                    }
                }
                write!(f, "\n  FROM {}", select.from.text)?;
                for (i, condition) in select.conditions.iter().enumerate() {
                    f.write_str(if i == 0 { "\n  WHERE " } else { "\n    AND " })?;
                    condition.fmt(f)?;
                }
                order(f, &select.order)?;
                size(f, select.size.as_ref())?;
            }
            Body::Traverse(traverse) => {
                write!(
                    f,
                    "  TRAVERSE {} FROM {}",
                    traverse.edge.text, traverse.from
                )?;
                order(f, &traverse.order)?;
                size(f, traverse.size.as_ref())?;
            }
        }
        f.write_char(';')
    }
}

fn order(f: &mut Formatter<'_>, keys: &[Order]) -> fmt::Result {
    for (i, key) in keys.iter().enumerate() {
        f.write_str(if i == 0 { "\n  ORDER BY " } else { ", " })?;
        match &key.key {
            Key::Field(path) => path.fmt(f)?,
            Key::Word(name) => f.write_str(&name.text)?,
        }
        if key.descending {
            f.write_str(" DESC")?;
        } else if key.explicit {
            f.write_str(" ASC")?;
        }
    }
    Ok(())
}

fn size(f: &mut Formatter<'_>, size: Option<&Size>) -> fmt::Result {
    match size {
        None => Ok(()),
        Some(Size::Limit(limit)) => write!(f, "\n  LIMIT {limit}"),
        Some(Size::Page { page, size }) => write!(f, "\n  PAGE {page} SIZE {size}"),
    }
}

impl Display for Condition {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Condition::InCategory {
                entity,
                tree,
                category,
                ..
            } => {
                let tree = if *tree { " TREE" } else { "" };
                write!(f, "{} IN CATEGORY{tree} {category}", entity.text)
            }
            Condition::MatchesText { entity, text, .. } => {
                write!(f, "{} MATCHES TEXT {text}", entity.text)
            }
            Condition::Matches {
                entity, filters, ..
            } => write!(f, "{} MATCHES {filters}", entity.text),
            Condition::Equals { field, value, .. } => write!(f, "{field} = {value}"),
            Condition::In { field, values, .. } => {
                write!(f, "{field} IN ")?;
                match values {
                    Values::Param(name) => write!(f, "${}", name.text),
                    Values::List(values) => {
                        f.write_char('(')?;
                        for (i, value) in values.iter().enumerate() {
                            if i > 0 {
                                f.write_str(", ")?;
                            }
                            value.fmt(f)?;
                        }
                        f.write_char(')')
                    }
                }
            }
            Condition::Between {
                field, low, high, ..
            } => write!(f, "{field} BETWEEN {low} AND {high}"),
            Condition::Purchasable(_) => f.write_str("PURCHASABLE"),
        }
    }
}

impl Display for Path {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        for (i, part) in self.parts.iter().enumerate() {
            if i > 0 {
                f.write_char('.')?;
            }
            f.write_str(&part.text)?;
        }
        if let Some(key) = &self.key {
            write!(f, "[{key}]")?;
        }
        Ok(())
    }
}

impl Display for Value {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Value::Param(name) => write!(f, "${}", name.text),
            Value::Str(text, _) => quoted(f, text),
            Value::Number(number, _) => f.write_str(number),
            Value::Bool(true, _) => f.write_str("TRUE"),
            Value::Bool(false, _) => f.write_str("FALSE"),
        }
    }
}

fn quoted(f: &mut Formatter<'_>, text: &str) -> fmt::Result {
    f.write_char('\'')?;
    f.write_str(&text.replace('\'', "''"))?;
    f.write_char('\'')
}
