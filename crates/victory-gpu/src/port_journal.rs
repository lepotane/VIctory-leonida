//! Renderer port #7 (`VICTORY_PORT_JOURNAL=1`, off by default): the journal's
//! notes in 64 parts, each with a lock of its own, and the frame line that
//! reports them.
//!
//! This tree already carries the heaps'-records part of port 7 as
//! `crate::heap_marks` (`VICTORY_HEAP_SYNC_AT_SUBMIT`, on by default). That
//! path is deliberately left alone: `VICTORY_PORT_JOURNAL` gates only the
//! journal sharding in `crate::watch` and this report, so existing heap-sync
//! behaviour and the user's explicit switches are never overridden.
//!
//! Based-on: DoubleGhosty-cool_fox@8a31b96, Itsbatt-victory-unified@34061929

/// Whether the switch is on (`crate::watch::port_journal`).
pub(crate) fn on() -> bool {
    crate::watch::port_journal()
}

/// Renderer port #7's line of the frame lines, per frame.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let journal = crate::watch::port_journal_counts();
    use crate::heap_marks::{EARLY_ROUNDS, LATE_ROUNDS, ROUNDS_ASKED, STATS};
    use std::sync::atomic::Ordering::Relaxed;
    // `heap_marks::STATS[3]`/`[4]`: nanoseconds and count of the submitting
    // thread's wait for the heaps' records.
    const HEAPS_NS: usize = 3;
    const HEAPS: usize = 4;
    let n = |i: usize| STATS[i].swap(0, Relaxed) as f64 / frames.max(1.0);
    tracing::info!(
        "renderer port 7 (VICTORY_PORT_JOURNAL=1) per frame: heaps' records asked for at the title's submit: the submitting \
         thread waited {:.2} ms in {:.1} preparings; {:.1} rounds asked for at a submit, {:.1} found theirs asked earlier, \
         {:.1} asked it at the preparing; journal: {}",
        n(HEAPS_NS) / 1e6,
        n(HEAPS),
        n(ROUNDS_ASKED),
        n(EARLY_ROUNDS),
        n(LATE_ROUNDS),
        journal.per_frame(frames.max(1.0)),
    );
}
