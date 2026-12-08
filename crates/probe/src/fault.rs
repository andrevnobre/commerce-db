//! Runs with a failure: a part of the system is killed while the probe
//! runs, then started again. The probe then counts what a shopper meets
//! during it: reads that fail (down), reads that show an older price
//! (stale), writes that fail and are sent again, and how long until every
//! write made during the failure shows everywhere.
//!
//! The kill and the start are shell commands, so the probe knows nothing
//! about what it stops: `docker kill` a container, `kill -9` a process.

use std::process::Command;
use std::time::{Duration, Instant};

use crate::{Histogram, SURFACES};

/// How long a call may take, in a run with a failure, before it counts as
/// failed. Far above any normal read or write (p99 under 10 ms on both
/// systems), so it only catches outages; without it, a call stuck on a
/// dead connection would hold a looker exactly when it matters.
pub const DEADLINE: Duration = Duration::from_secs(1);

/// How long a writer or reader waits after a failed call before the next.
pub(crate) const RETRY: Duration = Duration::from_millis(100);

/// A part of the system killed during a run, and started again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    /// When to kill it, after the first write is due.
    pub at: Duration,
    /// How long it stays down before the start command runs. Zero starts
    /// it at once: a restart.
    pub outage: Duration,
    /// The shell command that kills it.
    pub kill: String,
    /// The shell command that starts it again.
    pub start: String,
}

impl Fault {
    /// Runs `command` with `sh -c`; an error if it does not succeed.
    pub(crate) fn run(command: &str) -> Result<(), String> {
        let status = Command::new("sh")
            .arg("-c")
            .arg(command)
            .status()
            .map_err(|e| format!("{command}: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{command}: {status}"))
        }
    }
}

/// One second of a run with a failure: what happened in it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Second {
    /// Reads that answered.
    pub reads: u64,
    /// Reads that failed or timed out.
    pub failed: u64,
    /// Answered reads that showed a price older than an acknowledged one.
    pub stale: u64,
    /// Writes acknowledged.
    pub acked: u64,
    /// Write attempts that failed, each sent again.
    pub failed_writes: u64,
}

/// What a run with a failure measured, beside the usual report.
#[derive(Debug, Clone)]
pub struct Faulted {
    /// What was killed, and when.
    pub fault: Fault,
    /// When the kill command ran, after the first write was due.
    pub killed: Duration,
    /// When the start command returned, after the kill.
    pub started: Duration,
    /// Per surface: reads that failed.
    pub failed_reads: [u64; SURFACES],
    /// Per surface: the first and the last failed read, after the kill.
    pub read_failures: [Option<(Duration, Duration)>; SURFACES],
    /// Write attempts that failed.
    pub failed_writes: u64,
    /// The first and the last failed write attempt, after the kill.
    pub write_failures: Option<(Duration, Duration)>,
    /// The window of the failure, after the kill: until the start, or the
    /// last failed call, whichever is later.
    pub window: Duration,
    /// Writes due in the window.
    pub writes: u64,
    /// From each write due in the window to its acknowledgement.
    pub ack: Histogram,
    /// Per surface: from each write due in the window to the first read
    /// showing it.
    pub visible: [Histogram; SURFACES],
    /// Answered reads in the window that showed an older price.
    pub stale: u64,
    /// Answered reads in the window.
    pub reads: u64,
    /// From the kill until every write due in the window shows on every
    /// surface; `None` if one never did.
    pub recovered: Option<Duration>,
    /// Second by second, from when the readers started.
    pub timeline: Vec<Second>,
}

/// Since `origin`, in nanoseconds, plus one so that 0 means "not yet".
pub(crate) fn stamp(origin: Instant, at: Instant) -> u64 {
    u64::try_from(at.saturating_duration_since(origin).as_nanos())
        .unwrap_or(u64::MAX - 1)
        .saturating_add(1)
}

/// The instant a [`stamp`] stands for, if set.
pub(crate) fn unstamp(origin: Instant, stamp: u64) -> Option<Instant> {
    stamp
        .checked_sub(1)
        .map(|n| origin + Duration::from_nanos(n))
}
