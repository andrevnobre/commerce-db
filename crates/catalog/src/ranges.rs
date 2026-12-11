//! Range filters over numbers: a variant's price in one currency, and its
//! integer attributes.
//!
//! Three structures, all kept by the attribute index (`src/index.rs`):
//!
//! - one key per document and field with the value in it,
//!   `(t, Ranges, field, value, document)`, so that every document with a
//!   value between two bounds is one range scan;
//! - one posting list per **band** of values, `(t, Postings, field, 0,
//!   band, block)`, the bands cut at every number of two significant
//!   digits: 1, 2, …, 9, 10, 11, …, 99, 100, 110, …, 990, 1000, 1100, …;
//! - one posting list per **wide band** of the 1-2-5 series (1, 2, 5, 10,
//!   20, 50, …), `(t, Postings, field, 1, band, block)`: each the union of
//!   the bands it spans, so a range over the whole shop reads a dozen
//!   lists, not hundreds.
//!
//! A query takes the bands that lie wholly inside its bounds as sets, wide
//! ones where they fit, and scans the ordered keys only in the bands at
//! its two ends, so it is exact and never scans more than two bands,
//! however wide it is. A write moves a document's value key whenever the
//! value changes, and its band lists only when the value crosses an edge.
//!
//! Shops cut their price filters at round numbers (R$ 50, 150, 200, 400),
//! and every such number is a band edge, so their filters and facet bands
//! are read as sets alone. Until #139 the bands were the 1-2-5 series (1,
//! 2, 5, 10, 20, 50, …), where R$ 200–400 fell inside one band and each
//! facet count scanned that band for the whole shop.
//!
//! The decisions are in `docs/design.md` §14, *Range filters*.

use std::collections::BTreeMap;

use postings::{Container, Postings};
use storage::Snapshot;

use crate::catalog::View;
use crate::index::PostingKey;
use crate::{Error, Result, layout};

/// A number a range filter reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Field {
    /// A variant's price in `currency`, in its minor unit. Unpriced variants
    /// have none, and a price is only ever compared with prices in the same
    /// currency.
    Price {
        /// The ISO 4217 code.
        currency: Currency,
    },
    /// A scaled integer attribute: the value as stored, so 1.50 with scale
    /// 2 is 150.
    Integer {
        /// The attribute's id.
        attribute: u64,
    },
}

impl Field {
    /// The lowest and highest value the field can hold.
    pub(crate) fn domain(self) -> (i128, i128) {
        match self {
            Field::Price { .. } => (0, u64::MAX.into()),
            Field::Integer { .. } => (i64::MIN.into(), i64::MAX.into()),
        }
    }
}

/// An ISO 4217 currency code: three ASCII capital letters.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Currency([u8; 3]);

impl std::fmt::Debug for Currency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Currency {
    /// The code, if `code` is three ASCII capital letters.
    pub(crate) fn new(code: &str) -> Option<Currency> {
        let bytes: [u8; 3] = code.as_bytes().try_into().ok()?;
        bytes
            .iter()
            .all(u8::is_ascii_uppercase)
            .then_some(Currency(bytes))
    }

    pub(crate) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("ASCII by construction")
    }
}

/// The band a value is in: 0 for zero; for a positive value, how many of the
/// boundaries 1, 2, …, 9, 10, 11, …, 99, 100, 110, … (the numbers of two
/// significant digits) are at or below it; for a negative value, minus the
/// band of its magnitude. Bands are in value order.
pub(crate) fn band(value: i128) -> i64 {
    let magnitude = magnitude_band(value.unsigned_abs());
    if value < 0 { -magnitude } else { magnitude }
}

/// The lowest and highest value in `band`, inclusive.
pub(crate) fn band_bounds(band: i64) -> (i128, i128) {
    let k = band.unsigned_abs();
    if k == 0 {
        return (0, 0);
    }
    let (low, high) = (boundary(k), boundary(k + 1) - 1);
    if band < 0 {
        (-(high as i128), -(low as i128))
    } else {
        (low as i128, high as i128)
    }
}

/// Bands below 10: one per digit, 1 to 9.
const SINGLE_DIGITS: u64 = 9;
/// Bands in each decade from 10 up: the leads 10 to 99.
const PER_DECADE: u64 = 90;

fn magnitude_band(magnitude: u128) -> i64 {
    let Some(decade) = magnitude.checked_ilog10() else {
        return 0;
    };
    if decade == 0 {
        return magnitude as i64;
    }
    // The first two digits: 10 to 99.
    let lead = (magnitude / 10u128.pow(decade - 1)) as u64;
    (SINGLE_DIGITS + u64::from(decade - 1) * PER_DECADE + (lead - 9)) as i64
}

/// The `k`-th boundary of the series, from 1: 1, 2, …, 9, 10, 11, …, 99,
/// 100, 110, ….
fn boundary(k: u64) -> u128 {
    if k <= SINGLE_DIGITS {
        return k.into();
    }
    let after = k - SINGLE_DIGITS - 1;
    let (decade, lead) = (after / PER_DECADE, 10 + after % PER_DECADE);
    u128::from(lead) * 10u128.pow(decade as u32)
}

/// The wide band a value is in, of the 1-2-5 series (1, 2, 5, 10, 20, 50,
/// …): numbered like [`band`], and each one a run of whole bands, since
/// every number of that series has two significant digits at most.
pub(crate) fn wide_band(value: i128) -> i64 {
    let magnitude = match value.unsigned_abs().checked_ilog10() {
        None => 0,
        Some(decade) => {
            let lead = value.unsigned_abs() / 10u128.pow(decade);
            let step = match lead {
                1 => 1,
                2..=4 => 2,
                _ => 3,
            };
            i64::from(3 * decade) + step
        }
    };
    if value < 0 { -magnitude } else { magnitude }
}

/// The lowest and highest value in wide band `band`, inclusive.
pub(crate) fn wide_bounds(band: i64) -> (i128, i128) {
    let boundary = |k: u64| {
        let (decade, step) = ((k - 1) / 3, (k - 1) % 3);
        [1u128, 2, 5][step as usize] * 10u128.pow(decade as u32)
    };
    let k = band.unsigned_abs();
    if k == 0 {
        return (0, 0);
    }
    let (low, high) = (boundary(k), boundary(k + 1) - 1);
    if band < 0 {
        (-(high as i128), -(low as i128))
    } else {
        (low as i128, high as i128)
    }
}

impl<Sn: Snapshot> View<Sn> {
    /// The documents whose `field` is between `min` and `max`, both
    /// inclusive; a missing bound is open. Empty when `min` is above `max`.
    pub(crate) fn range(
        &self,
        field: Field,
        min: Option<i128>,
        max: Option<i128>,
    ) -> Result<Postings> {
        let (lowest, highest) = field.domain();
        let low = min.unwrap_or(lowest).max(lowest);
        let high = max.unwrap_or(highest).min(highest);
        if low > high {
            return Ok(Postings::new());
        }
        let (first, last) = (band(low), band(high));
        if first == last {
            let (band_low, band_high) = band_bounds(first);
            return if band_low.max(lowest) == low && band_high.min(highest) == high {
                self.bands(field, first, last)
            } else {
                self.values(field, low, high)
            };
        }
        // An end band the bounds cover whole is read as a set too.
        let (first_low, first_high) = band_bounds(first);
        let (last_low, last_high) = band_bounds(last);
        let whole_first = first_low.max(lowest) == low;
        let whole_last = last_high.min(highest) == high;
        let mut documents = self.bands(
            field,
            if whole_first { first } else { first + 1 },
            if whole_last { last } else { last - 1 },
        )?;
        if !whole_first {
            documents = documents.union(&self.values(field, low, first_high)?);
        }
        if !whole_last {
            documents = documents.union(&self.values(field, last_low, high)?);
        }
        Ok(documents)
    }

    /// Visits the documents of `among` that have a value in `field`, with
    /// the value, in value order — ascending, or descending if
    /// `descending` — until `visit` returns `false`.
    ///
    /// Only the bands that hold one of `among` are scanned, so a page of
    /// results sorted by price reads the price order only as far as the
    /// page needs.
    pub(crate) fn walk_values(
        &self,
        field: Field,
        among: &Postings,
        descending: bool,
        mut visit: impl FnMut(i128, u64) -> Result<bool>,
    ) -> Result<()> {
        let tenant = self.tenant();
        let mut bands: BTreeMap<i64, Postings> = BTreeMap::new();
        for (key, value) in self.scan(&layout::posting_bands(
            tenant,
            field,
            false,
            i64::MIN,
            i64::MAX,
        ))? {
            let (list, block) = layout::decode_posting(tenant, &key)?;
            let PostingKey::Band { band, .. } = list else {
                return Err(Error::Corruption(format!("key {key:02X?}: not a band")));
            };
            let container = Container::decode(&value)
                .map_err(|error| Error::Corruption(format!("posting block {key:02X?}: {error}")))?;
            let documents = Postings::from_blocks([(block, container)]);
            let union = bands.entry(band).or_default();
            *union = union.union(&documents);
        }
        let order: Vec<(i64, Postings)> = if descending {
            bands.into_iter().rev().collect()
        } else {
            bands.into_iter().collect()
        };
        let reader = layout::RangeDocuments::new(tenant, field);
        let (lowest, highest) = field.domain();
        for (band, documents) in order {
            if documents.intersection_len(among) == 0 {
                continue;
            }
            let (low, high) = band_bounds(band);
            let mut keys = self.scan(&layout::range_values(
                tenant,
                field,
                low.max(lowest),
                high.min(highest),
            ))?;
            if descending {
                keys.reverse();
            }
            for (key, _) in keys {
                let (value, document) = reader.entry(&key)?;
                if among.contains(document) && !visit(value, document)? {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// The union of the band lists from `first` to `last`, inclusive; empty
    /// if `first` is above `last`. The wide bands that lie wholly inside
    /// are read in their place, so a range over the whole shop reads a few
    /// dozen lists, not hundreds.
    fn bands(&self, field: Field, first: i64, last: i64) -> Result<Postings> {
        if first > last {
            return Ok(Postings::new());
        }
        let (low, high) = (band_bounds(first).0, band_bounds(last).1);
        let mut wide_first = wide_band(low);
        if wide_bounds(wide_first).0 != low {
            wide_first += 1;
        }
        let mut wide_last = wide_band(high);
        if wide_bounds(wide_last).1 != high {
            wide_last -= 1;
        }
        let mut lists = Vec::new();
        if wide_first > wide_last {
            lists.push((false, first, last));
        } else {
            let (inner_low, inner_high) = (wide_bounds(wide_first).0, wide_bounds(wide_last).1);
            lists.push((false, first, band(inner_low) - 1));
            lists.push((true, wide_first, wide_last));
            lists.push((false, band(inner_high) + 1, last));
        }
        // A wide range spans many lists: unite each block's containers in
        // one pass, not two at a time.
        let tenant = self.tenant();
        let mut blocks: BTreeMap<u64, Vec<Container>> = BTreeMap::new();
        for (wide, first, last) in lists {
            if first > last {
                continue;
            }
            for (key, value) in
                self.scan(&layout::posting_bands(tenant, field, wide, first, last))?
            {
                let (_, block) = layout::decode_posting(tenant, &key)?;
                let container = Container::decode(&value).map_err(|error| {
                    Error::Corruption(format!("posting block {key:02X?}: {error}"))
                })?;
                blocks.entry(block).or_default().push(container);
            }
        }
        Ok(Postings::from_blocks(blocks.into_iter().map(
            |(block, containers)| (block, Container::union_all(&containers)),
        )))
    }

    /// The documents with a value from `low` to `high`, inclusive, from the
    /// ordered keys.
    fn values(&self, field: Field, low: i128, high: i128) -> Result<Postings> {
        let tenant = self.tenant();
        let documents = layout::RangeDocuments::new(tenant, field);
        self.scan(&layout::range_values(tenant, field, low, high))?
            .iter()
            .map(|(key, _)| documents.document(key))
            .collect()
    }
}

/// The two band lists a document with `value` in `field` is in: its band
/// and its wide band.
pub(crate) fn band_lists(field: Field, value: i128) -> [PostingKey; 2] {
    [
        PostingKey::Band {
            field,
            band: band(value),
        },
        PostingKey::Wide {
            field,
            band: wide_band(value),
        },
    ]
}
