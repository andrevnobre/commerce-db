//! A report as text for people and as JSON for comparing runs.

use std::fmt::{self, Write as _};
use std::time::Duration;

use measure::{QUANTILES, short};

use crate::{Faulted, Histogram, NeighboursReport, Report, Side, Surface};

/// A histogram as a JSON object, durations in nanoseconds.
fn histogram_json(json: &mut String, histogram: &Histogram) {
    let _ = write!(
        json,
        "{{\"count\":{},\"mean_ns\":{},\"max_ns\":{}",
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

/// A span of failures as JSON: `[first_ns, last_ns]`, or `null`.
fn span_json(span: Option<(Duration, Duration)>) -> String {
    span.map_or("null".into(), |(a, b)| {
        format!("[{},{}]", a.as_nanos(), b.as_nanos())
    })
}

impl Faulted {
    fn to_json(&self) -> String {
        let mut json = String::new();
        let _ = write!(
            json,
            "{{\"kill\":{:?},\"start\":{:?},\"at_ns\":{},\"outage_ns\":{},             \"killed_ns\":{},\"started_ns\":{},\"window_ns\":{},\"writes\":{},             \"failed_writes\":{},\"write_failures_ns\":{},\"reads\":{},\"stale\":{},             \"recovered_ns\":{},",
            self.fault.kill,
            self.fault.start,
            self.fault.at.as_nanos(),
            self.fault.outage.as_nanos(),
            self.killed.as_nanos(),
            self.started.as_nanos(),
            self.window.as_nanos(),
            self.writes,
            self.failed_writes,
            span_json(self.write_failures),
            self.reads,
            self.stale,
            self.recovered
                .map_or("null".into(), |r| r.as_nanos().to_string()),
        );
        json.push_str("\"surfaces\":{");
        for (i, surface) in Surface::ALL.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            let s = surface.index();
            let _ = write!(
                json,
                "\"{}\":{{\"failed_reads\":{},\"read_failures_ns\":{},\"visible\":",
                surface.name(),
                self.failed_reads[s],
                span_json(self.read_failures[s])
            );
            histogram_json(&mut json, &self.visible[s]);
            json.push('}');
        }
        json.push_str("},\"ack\":");
        histogram_json(&mut json, &self.ack);
        json.push_str(",\"timeline\":[");
        let used = self
            .timeline
            .iter()
            .rposition(|second| {
                second.reads + second.failed + second.acked + second.failed_writes > 0
            })
            .map_or(0, |last| last + 1);
        for (i, second) in self.timeline[..used].iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            let _ = write!(
                json,
                "[{},{},{},{},{}]",
                second.reads, second.failed, second.stale, second.acked, second.failed_writes
            );
        }
        json.push_str("]}");
        json
    }
}

impl fmt::Display for Faulted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "fault: `{}` {} after the first write, `{}` {} later",
            self.fault.kill,
            short(self.killed),
            self.fault.start,
            short(self.started)
        )?;
        writeln!(
            f,
            "failure window {} after the kill: {} writes due in it",
            short(self.window),
            self.writes
        )?;
        let span = |span: Option<(Duration, Duration)>| {
            span.map_or(String::new(), |(a, b)| {
                format!(" (from {} to {} after the kill)", short(a), short(b))
            })
        };
        writeln!(
            f,
            "failed write attempts {}{}",
            self.failed_writes,
            span(self.write_failures)
        )?;
        for surface in Surface::ALL {
            let s = surface.index();
            let visible = &self.visible[s];
            writeln!(
                f,
                "{:<8} failed reads {}{}; writes in the window visible p50 {} max {}",
                surface.name(),
                self.failed_reads[s],
                span(self.read_failures[s]),
                short(visible.quantile(0.5)),
                short(visible.max())
            )?;
        }
        writeln!(
            f,
            "in the window: ack p50 {} max {}; {} reads, {} stale",
            short(self.ack.quantile(0.5)),
            short(self.ack.max()),
            self.reads,
            self.stale
        )?;
        match self.recovered {
            Some(r) => writeln!(
                f,
                "recovered {} after the kill: every write in the window visible everywhere",
                short(r)
            ),
            None => writeln!(f, "not recovered: a write in the window was never seen"),
        }
    }
}

impl Report {
    /// The distributions, each with its name: acknowledgement, reads, then
    /// write to visible on each surface.
    pub(crate) fn distributions(&self) -> impl Iterator<Item = (&'static str, &Histogram)> {
        [
            ("ack", &self.ack),
            ("read", &self.read),
            ("late", &self.late),
        ]
        .into_iter()
        .chain(
            Surface::ALL
                .iter()
                .map(|surface| (surface.name(), &self.visible[surface.index()])),
        )
    }

    /// The report as one JSON object, durations in nanoseconds.
    pub fn to_json(&self) -> String {
        let c = &self.config;
        let mut json = String::new();
        let _ = write!(
            json,
            "{{\"target\":{:?},\"config\":{{\"products\":{},\"per_category\":{},\"writes\":{},\
             \"rate\":{},\"readers\":{},\"skew\":{},\"seed\":{},\"answers_per_tenant\":{},\
             \"cap_ns\":{},\"look_first_ns\":{},\"look_share\":{},\"lookers\":{},\"writers\":{},\"warmup_ns\":{}}},",
            self.target,
            c.products,
            c.per_category,
            c.writes,
            c.rate,
            c.readers,
            c.skew,
            c.seed,
            c.budget.answers_per_tenant,
            c.cap.as_nanos(),
            c.look.first.as_nanos(),
            c.look.share,
            c.lookers,
            c.writers,
            c.warmup.as_nanos()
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
            let _ = write!(json, "\"{name}\":");
            histogram_json(&mut json, histogram);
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
        json.push('}');
        if let Some(fault) = &self.fault {
            let _ = write!(json, ",\"fault\":{}", fault.to_json());
        }
        let Some(e) = &self.engine else {
            json.push_str(",\"engine\":null}");
            return json;
        };
        let _ = write!(
            json,
            ",\"engine\":{{\"hits\":{},\"misses\":{},\"coalesced\":{},\"stored\":{},\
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
            "{}: {} products ({} per category), {} price changes at {}/s, {} readers, skew {}, \
             seed {}",
            self.target, c.products, c.per_category, c.writes, c.rate, c.readers, c.skew, c.seed
        )?;
        if c.look.first.is_zero() && c.look.share == 0.0 {
            writeln!(
                f,
                "looking again as soon as a look ends, {} looker(s) per surface, cap {}",
                c.lookers,
                short(c.cap)
            )?;
        } else {
            writeln!(
                f,
                "looking again after {} or {:.0}% of a write's age, whichever is longer \
                 (precision), {} looker(s) per surface, cap {}",
                short(c.look.first),
                c.look.share * 100.0,
                c.lookers,
                short(c.cap)
            )?;
        }
        if c.writers > 1 {
            writeln!(
                f,
                "{} writers, each product always through the same one",
                c.writers
            )?;
        }
        if !c.warmup.is_zero() {
            writeln!(f, "readers warmed the caches for {} first", short(c.warmup))?;
        }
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
            let label = if name == "ack" || name == "read" || name == "late" {
                name.to_owned()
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
        if let Some((products, chunks, took)) = self.import {
            writeln!(
                f,
                "beside it, an import of {products} products in {chunks} chunks took {} ({:.0} products/s)",
                short(took),
                products as f64 / took.as_secs_f64()
            )?;
        }
        if let Some(fault) = &self.fault {
            write!(f, "{fault}")?;
        }
        let Some(e) = &self.engine else {
            return Ok(());
        };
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

impl NeighboursReport {
    /// The two runs, each surface's distributions side by side, as one
    /// JSON object, durations in nanoseconds.
    pub fn to_json(&self) -> String {
        let side = |side: &Side| {
            let p = &side.pressure;
            let mut json = format!(
                "{{\"small\":{},\"big\":{},\"load_ns\":{},\"heap_per_tenant\":{},",
                side.small.to_json(),
                side.big.as_ref().map_or("null".to_owned(), Report::to_json),
                side.load.as_nanos(),
                side.heap_per_tenant
                    .map_or("null".to_owned(), |bytes| format!("{bytes:.0}"))
            );
            let _ = write!(
                json,
                "\"small_kept\":{},\"small_kept_bytes\":{},\"answer_bytes\":{},\
                 \"answer_bytes_cap\":{},\"capped\":{},",
                side.small_kept.0,
                side.small_kept.1,
                side.answer_bytes.0,
                side.answer_bytes.1,
                side.small.engine.map_or(0, |e| e.capped)
            );
            let _ = write!(
                json,
                "\"pressure\":{{\"cache_hits\":{},\"cache_misses\":{},\"max_level0\":{},\
                 \"max_memtables\":{},\"delayed\":{},\"stopped\":{},\"busy\":{},\
                 \"held_ns\":{},\"logged\":{}}}}}",
                p.cache_hits,
                p.cache_misses,
                p.max_level0,
                p.max_memtables,
                p.delayed,
                p.stopped,
                p.busy,
                p.held.as_nanos(),
                p.logged
            );
            json
        };
        let c = &self.config;
        format!(
            "{{\"tenants\":{},\"probed\":{},\"seconds\":{},\"split\":{},\"alone\":{},\"beside\":{}}}",
            c.tenants,
            c.probed,
            c.seconds,
            c.split,
            side(&self.alone),
            side(&self.beside)
        )
    }
}

impl fmt::Display for NeighboursReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let c = &self.config;
        writeln!(
            f,
            "{} small tenants of {} products, {} probed at {} price changes/s each \
             and {} reader, for {}s",
            c.tenants, c.small.products, c.probed, c.small.rate, c.small.readers, c.seconds
        )?;
        writeln!(
            f,
            "beside: a big tenant of {} products importing {} more, {} price changes/s, \
             {} readers{}",
            c.big.products,
            c.big.import,
            c.big.rate,
            c.big.readers,
            if c.split {
                ", on a storage of its own"
            } else {
                ""
            }
        )?;
        writeln!(
            f,
            "small tenants, from when each write was due (open loop):"
        )?;
        writeln!(
            f,
            "{:<10}{:>8}{:>12}{:>10}{:>10}{:>12}{:>10}{:>10}{:>8}",
            "", "count", "alone p50", "p99", "max", "beside p50", "p99", "max", "p99 ×"
        )?;
        for ((name, alone), (_, beside)) in self
            .alone
            .small
            .distributions()
            .zip(self.beside.small.distributions())
        {
            let label = if name == "ack" || name == "read" || name == "late" {
                name.to_owned()
            } else {
                format!("→ {name}")
            };
            let ratio = beside.quantile(0.99).as_secs_f64()
                / alone.quantile(0.99).as_secs_f64().max(f64::MIN_POSITIVE);
            writeln!(
                f,
                "{label:<10}{:>8}{:>12}{:>10}{:>10}{:>12}{:>10}{:>10}{:>8.1}",
                beside.count(),
                short(alone.quantile(0.5)),
                short(alone.quantile(0.99)),
                short(alone.max()),
                short(beside.quantile(0.5)),
                short(beside.quantile(0.99)),
                short(beside.max()),
                ratio
            )?;
        }
        for (name, side) in [("alone", &self.alone), ("beside", &self.beside)] {
            let p = &side.pressure;
            let unseen: u64 = side.small.unseen.iter().sum();
            writeln!(
                f,
                "{name}: load {}, small reads {}, stale {}, unseen {}; cache {:.1}% hits \
                 ({} misses), L0 ≤ {}, memtables ≤ {}, writes delayed {} stopped {} busy {} \
                 (held {}), log {:.1} MiB",
                short(side.load),
                side.small.reads,
                side.small.violations,
                unseen,
                p.hit_rate(),
                p.cache_misses,
                p.max_level0,
                p.max_memtables,
                p.delayed,
                p.stopped,
                p.busy,
                short(p.held),
                p.logged as f64 / (1024.0 * 1024.0)
            )?;
            if let Some(bytes) = side.heap_per_tenant {
                writeln!(f, "{name}: heap per small tenant {:.1} KiB", bytes / 1024.0)?;
            }
            writeln!(
                f,
                "{name}: probed small tenants keep {} answers ({:.1} KiB); all answers {:.1} MiB \
                 of a {:.1} MiB cap, {} pushed out by the cap",
                side.small_kept.0,
                side.small_kept.1 as f64 / 1024.0,
                side.answer_bytes.0 as f64 / (1024.0 * 1024.0),
                side.answer_bytes.1 as f64 / (1024.0 * 1024.0),
                side.small.engine.map_or(0, |e| e.capped)
            )?;
        }
        if let Some(big) = &self.beside.big {
            write!(
                f,
                "big tenant: {} reads (read p99 {}), ack p99 {}, stale {}",
                big.reads,
                short(big.read.quantile(0.99)),
                short(big.ack.quantile(0.99)),
                big.violations
            )?;
            if let Some((products, _, took)) = big.import {
                write!(
                    f,
                    ", import of {products} products took {} ({:.0} products/s)",
                    short(took),
                    products as f64 / took.as_secs_f64()
                )?;
            }
        }
        Ok(())
    }
}
