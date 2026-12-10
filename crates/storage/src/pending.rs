//! A write in line for the log, waited for later: [`Storage::submit`].
//!
//! [`Storage::submit`]: crate::Storage::submit

use std::any::Any;
use std::sync::Arc;

use crate::{Result, SeqNo};

/// A write handed to the storage, durable once [`Pending::wait`] returns
/// `Ok`. Made by [`Storage::submit`](crate::Storage::submit).
///
/// Dropped without a wait, it still waits: a write in line is never
/// abandoned half-way, and a storage that commits writes in groups may
/// need its caller to lead one.
#[must_use = "a submitted write is durable only once waited for"]
pub struct Pending {
    inner: Inner,
}

enum Inner {
    /// Already committed, or failed, when it was submitted.
    Done(Option<Result<SeqNo>>),
    /// In line; `None` once waited for.
    Queued(Option<Box<dyn Queued>>),
}

/// A write in line, as a storage that queues writes keeps it.
pub(crate) trait Queued: Send {
    /// Blocks until the write is durable, or failed.
    fn wait(self: Box<Self>) -> Result<SeqNo>;
    /// What a later write names to be logged only if this one is.
    fn link(&self) -> Link;
}

/// A write in line, as a later write names it: the later write is logged
/// only if this one is (see [`Storage::submit`](crate::Storage::submit)).
#[derive(Clone)]
pub struct Link(pub(crate) Arc<dyn Any + Send + Sync>);

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Link")
    }
}

impl Pending {
    /// A write that is already over: committed, or failed.
    pub fn done(result: Result<SeqNo>) -> Pending {
        Pending {
            inner: Inner::Done(Some(result)),
        }
    }

    pub(crate) fn queued(queued: Box<dyn Queued>) -> Pending {
        Pending {
            inner: Inner::Queued(Some(queued)),
        }
    }

    /// Whether the write is still in line: not yet durable, nor failed.
    pub fn in_line(&self) -> bool {
        matches!(self.inner, Inner::Queued(Some(_)))
    }

    /// What a later write names to depend on this one, while it is in line.
    pub fn link(&self) -> Option<Link> {
        match &self.inner {
            Inner::Queued(Some(queued)) => Some(queued.link()),
            _ => None,
        }
    }

    /// Blocks until the write is durable — `Ok` with its sequence number —
    /// or failed.
    pub fn wait(mut self) -> Result<SeqNo> {
        self.take()
    }

    fn take(&mut self) -> Result<SeqNo> {
        match &mut self.inner {
            Inner::Done(result) => result.take().expect("a pending write is waited for once"),
            Inner::Queued(queued) => queued
                .take()
                .expect("a pending write is waited for once")
                .wait(),
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Inner::Queued(Some(_)) = self.inner {
            let _ = self.take();
        }
    }
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.inner {
            Inner::Done(result) => f.debug_tuple("Pending::Done").field(result).finish(),
            Inner::Queued(queued) => f
                .debug_tuple("Pending::Queued")
                .field(&queued.is_some())
                .finish(),
        }
    }
}
