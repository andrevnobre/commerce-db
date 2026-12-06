//! A report as text for people and as JSON for comparing runs.

use std::fmt::{self, Write as _};

use measure::{Histogram, QUANTILES, bytes, short};

use crate::Report;

impl Report {
    /// The latency distributions, each with its name.
    fn distributions(&self) -> [(&'static str, &Histogram); 6] {
        [
            ("load", &self.load),
            ("write", &self.write),
            ("get", &self.get),
            ("get_missing", &self.get_missing),
            ("scan_forward", &self.scan_forward),
            ("scan_reverse", &self.scan_reverse),
        ]
    }

    /// The report as one JSON object: durations in nanoseconds, sizes in
    /// bytes.
    pub fn to_json(&self) -> String {
        let c = &self.config;
        let mut json = String::new();
        let _ = write!(
            json,
            "{{\"subject\":\"{}\",\"platform\":\"{}\",\
             \"config\":{{\"products\":{},\"per_category\":{},\"updates\":{},\"reads\":{},\
             \"scans\":{},\"scan_len\":{},\"seed\":{}}},\
             \"keys\":{},\"live_bytes\":{},\"logical_bytes\":{},\"load_batches\":{},\
             \"load_ns\":{},\"reopen_ns\":{},\"open_heap_bytes\":{},\
             \"disk_written_bytes\":{},\"written_bytes\":{},\"compact_ns\":{},\"compact_written_bytes\":{},\
             \"disk_compacted_bytes\":{},\"reopen_compacted_ns\":{},\
             \"import_ns\":{},\"resync_ns\":{},\"import_chunks\":{},\
             \"write_amplification\":{:.3},\"space_amplification\":{:.3},\
             \"space_amplification_compacted\":{:.3},\"latency\":{{",
            self.subject,
            self.platform,
            c.products,
            c.per_category,
            c.updates,
            c.reads,
            c.scans,
            c.scan_len,
            c.seed,
            self.keys,
            self.live_bytes,
            self.logical_bytes,
            self.load_batches,
            self.load_time.as_nanos(),
            self.reopen.as_nanos(),
            self.open_heap
                .map_or_else(|| "null".to_owned(), |heap| heap.to_string()),
            self.disk_written,
            self.written
                .map_or_else(|| "null".to_owned(), |written| written.to_string()),
            self.compact_time.as_nanos(),
            self.compact_written,
            self.disk_compacted,
            self.reopen_compacted.as_nanos(),
            self.import.0.as_nanos(),
            self.import.1.as_nanos(),
            self.import.2,
            self.write_amplification(),
            self.space_amplification(),
            self.space_amplification_compacted(),
        );
        for (i, (name, histogram)) in self.distributions().into_iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            let _ = write!(
                json,
                "\"{name}\":{{\"count\":{},\"max_ns\":{}",
                histogram.count(),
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
        json.push_str("}}");
        json
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let c = &self.config;
        writeln!(f, "storage: {} on {}", self.subject, self.platform)?;
        writeln!(
            f,
            "data: {} products ({} per category), seed {}: {} live keys, {} live, {} written",
            c.products,
            c.per_category,
            c.seed,
            self.keys,
            bytes(self.live_bytes),
            bytes(self.logical_bytes)
        )?;
        writeln!(
            f,
            "load: {} batches in {} ({:.0} batches/s)",
            self.load_batches,
            short(self.load_time),
            self.load_batches as f64 / self.load_time.as_secs_f64().max(1e-9)
        )?;
        writeln!(f, "latency (warm reads, closed loop):")?;
        write!(f, "{:<14}{:>8}", "", "count")?;
        for (label, _) in QUANTILES {
            write!(f, "{label:>10}")?;
        }
        writeln!(f, "{:>10}", "max")?;
        for (name, histogram) in self.distributions() {
            write!(f, "{name:<14}{:>8}", histogram.count())?;
            for (_, quantile) in QUANTILES {
                write!(f, "{:>10}", short(histogram.quantile(quantile)))?;
            }
            writeln!(f, "{:>10}", short(histogram.max()))?;
        }
        write!(f, "open: reopen {}", short(self.reopen))?;
        match (self.open_heap, self.heap_per_million_keys()) {
            (Some(heap), Some(per_million)) => writeln!(
                f,
                ", heap held {} ({} per million keys)",
                bytes(heap),
                bytes(per_million)
            )?,
            _ => writeln!(f, ", heap not measured")?,
        }
        writeln!(
            f,
            "disk: {} after writes (space amp {:.2}), compaction {} wrote {}, \
             {} after (space amp {:.2}), reopen after {}",
            bytes(self.disk_written),
            self.space_amplification(),
            short(self.compact_time),
            bytes(self.compact_written),
            bytes(self.disk_compacted),
            self.space_amplification_compacted(),
            short(self.reopen_compacted)
        )?;
        let (first, resync, chunks) = self.import;
        let products = self.config.products as f64;
        writeln!(
            f,
            "import: {} products in {chunks} chunks of {} operations, {} ({:.0} products/s); \
             an unchanged re-sync {} ({:.0} products/s)",
            self.config.products,
            crate::IMPORT_CHUNK,
            short(first),
            products / first.as_secs_f64(),
            short(resync),
            products / resync.as_secs_f64(),
        )?;
        match self.written {
            Some(written) => write!(
                f,
                "write amplification {:.2} ({} written, counted by the storage)",
                self.write_amplification(),
                bytes(written)
            ),
            None => write!(
                f,
                "write amplification at least {:.2}",
                self.write_amplification()
            ),
        }
    }
}
