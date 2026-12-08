//! The catalog file: one JSON object per line, the same file loaded into
//! both systems the comparison measures.
//!
//! Lines come in order: every attribute, then every category (a parent
//! before its children), then every product with its variants, stock,
//! categories and related products. A product holds everything a loader
//! needs, so a loader never looks back.
//!
//! Attribute values are plain JSON, read with the attribute's type:
//! an enum is a string, an enum set an array of strings, an integer the
//! scaled integer (a weight of 1.50 with scale 2 is `150`), a bool a bool,
//! a text a string. Prices are in the currency's minor unit.

use std::collections::BTreeMap;
use std::io::{BufRead, Write};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Error, Result};

/// One line of the file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Line {
    /// An attribute's declaration.
    Attribute(Attribute),
    /// A category.
    Category(Category),
    /// A product.
    Product(Product),
}

/// An attribute's declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attribute {
    /// Its name.
    pub name: String,
    /// Its type.
    #[serde(rename = "type")]
    pub kind: Kind,
    /// For integers, the decimal places.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<u32>,
    /// For enums and enum sets, the declared values in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
}

/// An attribute's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// One value from a list.
    Enum,
    /// Any number of values from a list.
    EnumSet,
    /// A scaled integer.
    Integer,
    /// True or false.
    Bool,
    /// Free text.
    Text,
}

/// A category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    /// Its id.
    pub id: String,
    /// Its display name.
    pub name: String,
    /// Its URL segment.
    pub slug: String,
    /// Its parent's id; `None` for a root.
    pub parent: Option<String>,
    /// Its order among its siblings.
    pub rank: u64,
}

/// A product with everything that hangs from it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Product {
    /// Its id.
    pub id: String,
    /// `draft`, `active` or `archived`.
    pub status: String,
    /// Its title.
    pub title: String,
    /// Its description.
    pub description: String,
    /// Attribute values by name.
    pub attributes: BTreeMap<String, Value>,
    /// Its variants.
    pub variants: Vec<Variant>,
    /// The categories it is directly in.
    pub categories: Vec<Placement>,
    /// The products its related block shows.
    pub related: Vec<Related>,
}

/// A variant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Variant {
    /// Its SKU.
    pub sku: String,
    /// Attribute values that override the product's.
    pub attributes: BTreeMap<String, Value>,
    /// Its price in the minor unit.
    pub price_minor: u64,
    /// The price's ISO 4217 currency.
    pub currency: String,
    /// Units in stock.
    pub stock: i64,
}

/// A product's place in a category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    /// The category's id.
    pub category: String,
    /// The product's rank in it.
    pub rank: u64,
}

/// A product shown in a related block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Related {
    /// The product shown.
    pub product: String,
    /// Its place in the block.
    pub position: u64,
}

/// Writes `lines`, one JSON object per line.
pub fn write(lines: &[Line], out: impl Write) -> Result<()> {
    let mut out = std::io::BufWriter::new(out);
    for line in lines {
        serde_json::to_writer(&mut out, line)?;
        out.write_all(b"\n")?;
    }
    out.flush()?;
    Ok(())
}

/// Reads every line, checking the order the module describes.
pub fn read(input: impl BufRead) -> Result<Vec<Line>> {
    let mut lines = Vec::new();
    let mut stage = 0;
    for (n, text) in input.lines().enumerate() {
        let text = text?;
        if text.trim().is_empty() {
            continue;
        }
        let line: Line =
            serde_json::from_str(&text).map_err(|e| Error::File(format!("line {}: {e}", n + 1)))?;
        let this = match line {
            Line::Attribute(_) => 0,
            Line::Category(_) => 1,
            Line::Product(_) => 2,
        };
        if this < stage {
            return Err(Error::File(format!(
                "line {}: attributes, categories and products must come in that order",
                n + 1
            )));
        }
        stage = this;
        lines.push(line);
    }
    Ok(lines)
}
