//! What each part of a system takes from the machine (#125): memory,
//! CPU and disk, per container, measured the same way for every part.
//!
//! Both systems run in containers for this, the engine included, so that
//! one set of counters measures all of them:
//!
//! - **memory**: `docker stats`, once a second: the container's memory
//!   less the page cache it could give back (cgroup usage minus inactive
//!   file pages). A heap reserved up front counts, as it should: the
//!   machine cannot give it to anyone else.
//! - **CPU**: the container's `cpu.stat` (`usage_usec`), read before and
//!   after, so the CPU time is exact, not summed from samples.
//! - **disk**: `du` over each part's data directory, after.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::{Error, Result};

/// A container to measure, and where it keeps its data, if anywhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// The container's name.
    pub container: String,
    /// Its data directory inside the container.
    pub data: Option<String>,
}

impl Part {
    /// `name` or `name:/data/dir`.
    pub fn parse(spec: &str) -> Part {
        match spec.split_once(':') {
            Some((container, data)) => Part {
                container: container.to_owned(),
                data: Some(data.to_owned()),
            },
            None => Part {
                container: spec.to_owned(),
                data: None,
            },
        }
    }
}

/// What one part took.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Taken {
    /// Memory samples, in bytes, once a second.
    pub memory: Vec<u64>,
    /// CPU time used over the window, in seconds.
    pub cpu: f64,
    /// Bytes in its data directory at the end, if it has one.
    pub disk: Option<u64>,
}

impl Taken {
    /// The largest sample.
    pub fn peak(&self) -> u64 {
        self.memory.iter().copied().max().unwrap_or(0)
    }

    /// The mean of the samples.
    pub fn mean(&self) -> u64 {
        if self.memory.is_empty() {
            return 0;
        }
        self.memory.iter().sum::<u64>() / self.memory.len() as u64
    }
}

/// A window's measurements.
#[derive(Debug, Clone)]
pub struct Report {
    /// What the window was, such as `engine, under load`.
    pub label: String,
    /// How long it lasted.
    pub elapsed: Duration,
    /// Each part, by container name.
    pub parts: BTreeMap<String, Taken>,
}

/// Bytes in `docker stats`'s notation: `1.2GiB`, `512MiB`, `900kB`.
pub fn bytes(text: &str) -> Option<u64> {
    let text = text.trim();
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: f64 = number.parse().ok()?;
    let scale = match unit.trim() {
        "B" | "" => 1.0,
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "TiB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((number * scale).round() as u64)
}

/// The container and its memory in bytes, from one line of `docker stats
/// --format '{{json .}}'`, which comes wrapped in terminal escapes.
pub fn sample(line: &str) -> Option<(String, u64)> {
    let start = line.find('{')?;
    let end = line.rfind('}')?;
    let value: Value = serde_json::from_str(line.get(start..=end)?).ok()?;
    let name = value["Name"].as_str()?.to_owned();
    let used = value["MemUsage"].as_str()?.split('/').next()?;
    Some((name, bytes(used)?))
}

/// The container's CPU time so far, in microseconds, from its cgroup.
fn cpu_usec(container: &str) -> Result<u64> {
    let stat = docker(&["exec", container, "cat", "/sys/fs/cgroup/cpu.stat"])?;
    stat.lines()
        .find_map(|line| line.strip_prefix("usage_usec "))
        .and_then(|n| n.trim().parse().ok())
        .ok_or_else(|| Error::Other(format!("{container}: no usage_usec in cpu.stat")))
}

/// Bytes under `dir` in `container`.
fn disk(container: &str, dir: &str) -> Result<u64> {
    let out = docker(&["exec", container, "du", "-sk", dir])?;
    out.split_whitespace()
        .next()
        .and_then(|k| k.parse::<u64>().ok())
        .map(|k| k * 1024)
        .ok_or_else(|| Error::Other(format!("{container}: du said {out:?}")))
}

fn docker(args: &[&str]) -> Result<String> {
    let out = Command::new("docker")
        .args(args)
        .output()
        .map_err(|e| Error::Other(format!("docker: {e}")))?;
    if !out.status.success() {
        return Err(Error::Other(format!(
            "docker {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Measures `parts` while `run` runs (`sh -c`), or for `seconds` if there
/// is no command.
pub fn measure(label: &str, parts: &[Part], run: Option<&str>, seconds: f64) -> Result<Report> {
    let names: Vec<&str> = parts.iter().map(|p| p.container.as_str()).collect();
    let mut before = BTreeMap::new();
    for name in &names {
        before.insert(*name, cpu_usec(name)?);
    }
    let samples: Arc<Mutex<BTreeMap<String, Vec<u64>>>> = Arc::default();
    let mut stats = Command::new("docker")
        .args(["stats", "--format", "{{json .}}"])
        .args(&names)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| Error::Other(format!("docker stats: {e}")))?;
    let stdout = stats
        .stdout
        .take()
        .ok_or_else(|| Error::Other("docker stats: no output".into()))?;
    let reader = {
        let samples = Arc::clone(&samples);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout)
                .lines()
                .map_while(std::io::Result::ok)
            {
                if let Some((name, used)) = sample(&line) {
                    samples
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .entry(name)
                        .or_default()
                        .push(used);
                }
            }
        })
    };
    let started = Instant::now();
    let outcome = match run {
        Some(command) => Command::new("sh")
            .arg("-c")
            .arg(command)
            .status()
            .map_err(|e| Error::Other(format!("{command}: {e}")))
            .and_then(|status| {
                if status.success() {
                    Ok(())
                } else {
                    Err(Error::Other(format!("{command}: {status}")))
                }
            }),
        None => {
            std::thread::sleep(Duration::from_secs_f64(seconds));
            Ok(())
        }
    };
    let elapsed = started.elapsed();
    let _ = stats.kill();
    let _ = stats.wait();
    let _ = reader.join();
    outcome?;
    let samples = std::mem::take(
        &mut *samples
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let mut taken = BTreeMap::new();
    for part in parts {
        let name = &part.container;
        let used = cpu_usec(name)?.saturating_sub(before[name.as_str()]);
        taken.insert(
            name.clone(),
            Taken {
                memory: samples.get(name).cloned().unwrap_or_default(),
                cpu: used as f64 / 1e6,
                disk: part
                    .data
                    .as_deref()
                    .map(|dir| disk(name, dir))
                    .transpose()?,
            },
        );
    }
    Ok(Report {
        label: label.to_owned(),
        elapsed,
        parts: taken,
    })
}

impl Report {
    /// The report as JSON, every memory sample included.
    pub fn to_json(&self) -> Value {
        let parts: serde_json::Map<String, Value> = self
            .parts
            .iter()
            .map(|(name, t)| {
                (
                    name.clone(),
                    json!({
                        "memory_peak": t.peak(), "memory_mean": t.mean(),
                        "cpu_seconds": t.cpu, "disk": t.disk, "memory": t.memory,
                    }),
                )
            })
            .collect();
        json!({ "label": self.label, "seconds": self.elapsed.as_secs_f64(), "parts": parts })
    }
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mib = |b: u64| b as f64 / (1024.0 * 1024.0);
        writeln!(f, "{}, {:.0} s", self.label, self.elapsed.as_secs_f64())?;
        writeln!(
            f,
            "  {:<32} {:>10} {:>10} {:>8} {:>10}",
            "part", "mem mean", "mem peak", "cpu s", "disk"
        )?;
        for (name, t) in &self.parts {
            writeln!(
                f,
                "  {:<32} {:>7.0} MiB {:>6.0} MiB {:>8.1} {:>10}",
                name,
                mib(t.mean()),
                mib(t.peak()),
                t.cpu,
                t.disk.map_or("-".into(), |d| format!("{:.0} MiB", mib(d)))
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_reads_docker_units() {
        assert_eq!(bytes("512MiB"), Some(512 << 20));
        assert_eq!(bytes("1.5GiB"), Some(3 << 29));
        assert_eq!(bytes("900kB"), Some(900_000));
        assert_eq!(bytes("0B"), Some(0));
        assert_eq!(bytes(" 12.25MiB "), Some(12_845_056));
        assert_eq!(bytes("12 parsecs"), None);
    }

    #[test]
    fn a_stats_line_gives_name_and_memory() {
        let line = "\u{1b}[2J\u{1b}[H{\"BlockIO\":\"0B / 0B\",\"Name\":\"commerce-stack-redis-1\",\
                    \"MemUsage\":\"4.5MiB / 7.6GiB\",\"CPUPerc\":\"0.3%\"}\u{1b}[K";
        assert_eq!(
            sample(line),
            Some(("commerce-stack-redis-1".into(), 4_718_592))
        );
        assert_eq!(sample("garbage"), None);
    }

    #[test]
    fn a_part_may_name_its_data() {
        assert_eq!(
            Part::parse("pg:/var/lib/postgresql"),
            Part {
                container: "pg".into(),
                data: Some("/var/lib/postgresql".into())
            }
        );
        assert_eq!(Part::parse("redis").data, None);
    }

    #[test]
    fn peak_and_mean_of_samples() {
        let t = Taken {
            memory: vec![10, 30, 20],
            ..Taken::default()
        };
        assert_eq!((t.peak(), t.mean()), (30, 20));
        assert_eq!(Taken::default().mean(), 0);
    }
}
