//! Counting the heap a step grows by, without slowing anything else.
//!
//! A binary that wants heap numbers installs [`Counting`] as its global
//! allocator. It forwards every call to the system allocator and counts
//! bytes only while a window is open ([`Meter::start`] to [`Meter::stop`]).
//!
//! Counting always — as `stats_alloc` did until #88 — means every
//! allocation of every thread adds to the same counters. Under many
//! threads that one cache line moves between cores on every allocation,
//! and the threads queue for it: the neighbours benchmark measured that
//! queue as the cost of a big tenant (`docs/benchmarks.md`, *The
//! measuring mistake*). Outside a window an allocation only reads a flag
//! nobody writes, which every core keeps a copy of. So open a window only
//! around quiet work, such as loading, never around timed work.

// Implementing an allocator takes `unsafe`, which the workspace denies:
// this impl only forwards to `System`, with the caller's own guarantees.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The system allocator, counting bytes while a [`Meter`] window is open.
#[derive(Debug, Clone, Copy, Default)]
pub struct Counting;

static OPEN: AtomicBool = AtomicBool::new(false);
static ALLOCATED: AtomicU64 = AtomicU64::new(0);
static FREED: AtomicU64 = AtomicU64::new(0);

fn grew(bytes: usize) {
    if OPEN.load(Ordering::Relaxed) {
        ALLOCATED.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

fn shrank(bytes: usize) {
    if OPEN.load(Ordering::Relaxed) {
        FREED.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

// SAFETY: every method calls `System`'s with the same arguments, under the
// guarantees its own caller gave, and returns what `System` returned; the
// counting around it touches no memory it hands out.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as the impl's.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            grew(layout.size());
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as the impl's.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            grew(layout.size());
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: as the impl's.
        unsafe { System.dealloc(pointer, layout) };
        shrank(layout.size());
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: as the impl's.
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            let old = layout.size();
            if new_size > old {
                grew(new_size - old);
            } else {
                shrank(old - new_size);
            }
        }
        moved
    }
}

/// Bytes counted so far: allocated minus freed, while windows were open.
fn counted() -> i128 {
    i128::from(ALLOCATED.load(Ordering::SeqCst)) - i128::from(FREED.load(Ordering::SeqCst))
}

/// How a caller measures what a step adds to the heap: open a window,
/// do the step, close it. A binary with [`Counting`] installed passes
/// [`Meter::COUNTING`]; tests can pass their own functions.
#[derive(Debug, Clone, Copy)]
pub struct Meter {
    /// Opens a window.
    pub start: fn(),
    /// Closes the window and returns the bytes the heap grew by in it:
    /// allocated minus freed, 0 if it shrank.
    pub stop: fn() -> u64,
}

/// Where the open window started, in [`counted`] bytes.
static BASE: std::sync::Mutex<i128> = std::sync::Mutex::new(0);

impl Meter {
    /// The meter of [`Counting`]. Its numbers mean something only in a
    /// binary that installed it as the global allocator.
    pub const COUNTING: Meter = Meter {
        start: || {
            let mut base = BASE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *base = counted();
            OPEN.store(true, Ordering::SeqCst);
        },
        stop: || {
            OPEN.store(false, Ordering::SeqCst);
            let base = *BASE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            u64::try_from((counted() - base).max(0)).unwrap_or(u64::MAX)
        },
    };
}
