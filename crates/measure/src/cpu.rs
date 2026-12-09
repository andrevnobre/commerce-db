//! How much CPU this process has used: what a load generator checks to
//! know it is not the bottleneck of what it measures.

// `getrusage` is a C call.
#![allow(unsafe_code)]

use std::time::Duration;

/// This process's CPU time so far, user and system, over all its threads.
pub fn process_time() -> Duration {
    // SAFETY: getrusage only writes the struct it is given, which is
    // zeroed plain data.
    let usage = unsafe {
        let mut usage = std::mem::zeroed::<libc::rusage>();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    };
    let time = |t: libc::timeval| {
        Duration::from_secs(u64::try_from(t.tv_sec).unwrap_or(0))
            + Duration::from_micros(u64::try_from(t.tv_usec).unwrap_or(0))
    };
    time(usage.ru_utime) + time(usage.ru_stime)
}
