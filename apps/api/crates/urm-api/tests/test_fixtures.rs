//! Regression coverage for `tests/common`'s own fixture helpers — not for
//! `urm-api` itself. Needs no database: every other integration test's
//! isolation depends on `unique_suffix()` actually being unique, so that
//! guarantee gets its own test rather than being assumed.

use std::collections::HashSet;
use std::sync::{Arc, Barrier};
use std::thread;

mod common;

/// `unique_suffix()` is called concurrently by many `#[tokio::test]`s inside
/// one process — a (nanos, pid) pair alone can collide when two threads read
/// an identical timestamp within one clock tick. This is exactly how
/// `secrets_crud.rs`'s `principal_subject_key` unique-constraint violation
/// happened under CI's `quality:rust:coverage` job. An unsynchronized burst
/// of threads did not reliably reproduce that locally (the OS still staggers
/// their `SystemTime::now()` calls enough of the time); a shared
/// [`Barrier`] releasing all 512 at once closes that gap — against the old
/// (nanos, pid)-only implementation this reliably produced a duplicate
/// within a handful of runs, confirming the race is real and not a CI-VM
/// fluke, before the fix (an added per-process atomic counter) was proven to
/// close it.
#[test]
fn unique_suffix_is_distinct_under_concurrent_same_process_calls() {
    const THREADS: usize = 512;
    let barrier = Arc::new(Barrier::new(THREADS));

    let handles: Vec<_> = (0..THREADS)
        .map(|_| {
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                barrier.wait();
                common::unique_suffix()
            })
        })
        .collect();
    let suffixes: Vec<String> =
        handles.into_iter().map(|handle| handle.join().expect("thread does not panic")).collect();

    let unique: HashSet<&String> = suffixes.iter().collect();
    assert_eq!(
        unique.len(),
        suffixes.len(),
        "unique_suffix() produced a duplicate under concurrent same-process calls: {suffixes:?}"
    );
}
