//! A report as text for people and as JSON for comparing runs.

use std::fmt::{self, Write as _};
use std::time::Duration;

use crate::{Histogram, Report, Surface};

/// The quantiles every distribution is reported at.
const QUANTILES: [(&str, f64); 5] = [
    ("p50", 0.5),
    ("p90", 0.9),
    ("p99", 0.99),
    ("p99.9", 0.999),
    ("p99.99", 0.9999),
];

/// A duration in the unit that keeps it readable.
fn short(duration: Duration) -> String {
    let nanos = duration.as_nanos();
    if nanos < 1_000 {
        format!("{nanos}ns")
    } else if nanos < 1_000_000 {
        format!("{:.1}µs", nanos as f64 / 1e3)
    } else if nanos < 1_000_000_000 {
        format!("{:.2}ms", nanos as f64 / 1e6)
    } else {
        format!("{:.2}s", nanos as f64 / 1e9)
    }
}

impl Report {
    /// The distributions, each with its name: acknowledgement, then each
    /// surface.
    fn distributions(&self) -> impl Iterator<Item = (&'static str, &Histogram)> {
        std::iter::once(("ack", &self.ack)).chain(
            Surface::ALL
                .iter()
                .map(|surface| (surface.name(), &self.visible[surface.index()])),
        )
    }

    /// The report as one JSON object, durations in nanoseconds.
    pub fn to_json(&self) -> String {
        let c = &self.config;
        let e = &self.engine;
        let mut json = String::new();
        let _ = write!(
            json,
            "{{\"config\":{{\"products\":{},\"per_category\":{},\"writes\":{},\"rate\":{},\
             \"readers\":{},\"skew\":{},\"seed\":{},\"answers_per_tenant\":{}}},",
            c.products,
            c.per_category,
            c.writes,
            c.rate,
            c.readers,
            c.skew,
            c.seed,
            c.budget.answers_per_tenant
        );
        let _ = write!(
            json,
            "\"elapsed_ns\":{},\"reads\":{},\"violations\":{},",
            self.elapsed.as_nanos(),
            self.reads,
            self.violations
        );
        json.push_str("\"latency\":{");
        for (i, (name, histogram)) in self.distributions().enumerate() {
            if i > 0 {
                json.push(',');
            }
            let _ = write!(
                json,
                "\"{name}\":{{\"count\":{},\"mean_ns\":{},\"max_ns\":{}",
                histogram.count(),
                histogram.mean().as_nanos(),
                histogram.max().as_nanos()
            );
            for (label, quantile) in QUANTILES {
                let _ = write!(
                    json,
                    ",\"{}_ns\":{}",
                    label.replace('.', "_"),
                    histogram.quantile(quantile).as_nanos()
                );
            }
            json.push('}');
        }
        json.push_str("},\"unseen\":{");
        for (i, surface) in Surface::ALL.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            let _ = write!(
                json,
                "\"{}\":{}",
                surface.name(),
                self.unseen[surface.index()]
            );
        }
        let _ = write!(
            json,
            "}},\"engine\":{{\"hits\":{},\"misses\":{},\"coalesced\":{},\"stored\":{},\
             \"stale\":{},\"evicted\":{},\"invalidated\":{},\"closures\":{},\
             \"largest_closure\":{},\"closure_ns\":{},\"cleared\":{}}}}}",
            e.hits,
            e.misses,
            e.coalesced,
            e.stored,
            e.stale,
            e.evicted,
            e.invalidated,
            e.closures,
            e.largest_closure,
            e.closure_time.as_nanos(),
            e.cleared
        );
        json
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let c = &self.config;
        writeln!(
            f,
            "{} products ({} per category), {} price changes at {}/s, {} readers, skew {}, seed {}",
            c.products, c.per_category, c.writes, c.rate, c.readers, c.skew, c.seed
        )?;
        writeln!(
            f,
            "from when each write was due (open loop), over {}:",
            short(self.elapsed)
        )?;
        write!(f, "{:<10}{:>8}", "", "count")?;
        for (label, _) in QUANTILES {
            write!(f, "{label:>10}")?;
        }
        writeln!(f, "{:>10}", "max")?;
        for (name, histogram) in self.distributions() {
            let label = if name == "ack" {
                "ack".to_owned()
            } else {
                format!("→ {name}")
            };
            write!(f, "{label:<10}{:>8}", histogram.count())?;
            for (_, quantile) in QUANTILES {
                write!(f, "{:>10}", short(histogram.quantile(quantile)))?;
            }
            writeln!(f, "{:>10}", short(histogram.max()))?;
        }
        let unseen: u64 = self.unseen.iter().sum();
        writeln!(
            f,
            "reads {}, stale reads after an ack {}, writes never seen {}",
            self.reads, self.violations, unseen
        )?;
        let e = &self.engine;
        let hit_rate = if e.hits + e.misses == 0 {
            0.0
        } else {
            e.hits as f64 / (e.hits + e.misses) as f64 * 100.0
        };
        let mean_closure = if e.closures == 0 {
            Duration::ZERO
        } else {
            e.closure_time / u32::try_from(e.closures).unwrap_or(u32::MAX)
        };
        write!(
            f,
            "engine: {:.1}% hits ({} hits, {} misses, {} coalesced), {} closures \
             (mean {}, largest {} answers), {} answers dropped, {} stale not kept",
            hit_rate,
            e.hits,
            e.misses,
            e.coalesced,
            e.closures,
            short(mean_closure),
            e.largest_closure,
            e.invalidated,
            e.stale
        )
    }
}
