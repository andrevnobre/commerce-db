//! The counting allocator, installed as this test binary's allocator.

use std::hint::black_box;

use measure::heap::{Counting, Meter};

#[global_allocator]
static GLOBAL: Counting = Counting;

// One test, so no other test's allocations fall into its windows.
#[test]
fn counts_only_inside_a_window() {
    let meter = Meter::COUNTING;

    // Kept past the window: counted.
    (meter.start)();
    let kept = black_box(vec![0u8; 1 << 20]);
    let grew = (meter.stop)();
    assert!((1 << 20..(1 << 20) + 4096).contains(&grew), "{grew}");

    // Made and freed inside a window: nothing left.
    (meter.start)();
    drop(black_box(vec![0u8; 1 << 20]));
    assert!((meter.stop)() < 4096);

    // Outside a window: not counted, nor freeing what was counted.
    let outside = black_box(vec![0u8; 1 << 20]);
    drop(kept);
    (meter.start)();
    let grew = (meter.stop)();
    assert!(grew < 4096, "{grew}");

    // Growing and shrinking in place counts the difference.
    let mut growing = black_box(Vec::<u8>::with_capacity(1024));
    (meter.start)();
    growing.reserve_exact(1 << 20);
    let grew = (meter.stop)();
    assert!(grew >= (1 << 20) - 1024, "{grew}");
    drop((outside, growing));
}
