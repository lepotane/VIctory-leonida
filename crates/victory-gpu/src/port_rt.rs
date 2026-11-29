//! Renderer port ray tracing: the cost ray tracing adds to a submission
//! (`VICTORY_PORT_RT=1`, off by default; see [`on`]).
//!
//! Part 1 removes the lane's wait for the card. With the structure builder
//! running, one submission a frame stood about 61 ms in the city and 15-23 ms
//! on the boat until every flight had landed. A 0xb0-byte constant buffer in
//! upload memory was read on the CPU at submission (`Step::Fill`) over bytes
//! a copy at its place had declared written in an earlier submission. The
//! card could bring those bytes instead (`card_steps`), but another copy at
//! its place in the same submission stood over them, and
//! `card_steps::plan` refused the submission for `BEHIND_PLACED` no matter
//! where that copy stood.
//!
//! With the switch on, a copy at its place is in the way only when it stands
//! ahead of a step the card runs in front of the lists that reads or writes
//! its bytes (the order `VICTORY_PLACED_ORDER=1` describes). A step in front
//! of all lists that precedes a later copy runs in list order. When a copy
//! does block such a step in a later list, the submission is cut behind the
//! copy's list (`card_steps::cut_for`). The frame line counts each case.
//!
//! When the step behind a copy is a fill of that same list and the copy holds
//! all the fill's bytes, the fill takes them from the copy's source when it
//! is recorded (`HostList::forward_fill`). The copy carries what the CPU
//! takes from that source at submission; nothing between the two writes the
//! source or declares a shader write over either range, so the fill reads
//! the same bytes the card holds at the destination. It then waits for no
//! flight.
//!
//! Diagnostics (`VICTORY_RT_STAMPS=1`, diagnostics builds only) time each
//! compute dispatch on the card by kind and by pipeline
//! (`crate::host::rtstamps`).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Whether the switch is on. A/B-able through `VICTORY_AB=<s>,VICTORY_PORT_RT`
/// in diagnostics builds, and settable per thread by the tests below.
pub(crate) fn on() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_PORT_RT") {
        return on;
    }
    #[cfg(test)]
    if PORT_RT_IN_TEST.get() {
        return true;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_PORT_RT").is_ok_and(|v| v.trim() == "1"))
}

#[cfg(test)]
thread_local! {
    /// [`on`] for this thread (tests only).
    pub(crate) static PORT_RT_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Counts since the last frame line: submissions whose copy at its place was
/// in the card's way only under the old rule, ones cut behind the copy, ones
/// left waiting because the step is in the copy's own list, submissions
/// refused with the switch off, and fills forwarded to a copy's source.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
pub(crate) const BY_ORDER: usize = 0;
pub(crate) const CUT: usize = 1;
pub(crate) const SAME_LIST: usize = 2;
pub(crate) const REFUSED_OFF: usize = 3;
pub(crate) const FORWARDED: usize = 4;

pub(crate) fn count(what: usize) {
    COUNTS[what].fetch_add(1, Relaxed);
}

/// What a step of a list does, as [`forwarded`] needs to know.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Seen {
    /// A copy at its place: destination, source, bytes, and whether the card
    /// copies what the CPU takes out of the source at submission.
    Placed { dst: usize, src: usize, len: usize, from_upload: bool },
    /// The step writes title memory `[from, to)` or declares a shader write.
    Writes(usize, usize),
    /// The step may write anywhere.
    Anything,
    /// The step writes no title memory.
    Nothing,
}

/// Where a fill of `[src, src + len)` recorded now takes its bytes, given the
/// list's earlier steps, last first. `None`: out of `src` itself. The last
/// step that writes any of them must be a copy at its place that holds all of
/// them, copies from upload memory, is not onto itself, and nothing after it
/// writes its source or declares a shader write.
pub(crate) fn forwarded(steps: impl Iterator<Item = Seen>, src: usize, len: usize) -> Option<usize> {
    let to = src.checked_add(len)?;
    if len == 0 {
        return None;
    }
    let meet = |a: usize, b: usize, c: usize, d: usize| a < d && c < b;
    // What steps after the candidate write.
    let mut later: Vec<(usize, usize)> = Vec::new();
    for step in steps {
        let (from, until) = match step {
            Seen::Placed { dst, src: from, len: n, from_upload } => {
                if meet(dst, dst + n, src, to) {
                    let holds = dst <= src && to <= dst + n;
                    let moved = later.iter().any(|&(a, b)| meet(a, b, from, from + n));
                    let apart = !meet(from, from + n, dst, dst + n);
                    return (holds && !moved && apart && from_upload).then(|| from + (src - dst));
                }
                (dst, dst + n)
            }
            Seen::Writes(a, b) => (a, b),
            Seen::Anything => return None,
            Seen::Nothing => continue,
        };
        if meet(from, until, src, to) {
            return None;
        }
        later.push((from, until));
    }
    None
}

/// The port's contribution to the frame line, printed with the switch on or
/// when something was counted.
pub(crate) fn line(frames: f64) {
    let n: Vec<f64> = COUNTS.iter().map(|c| c.swap(0, Relaxed) as f64 / frames).collect();
    if on() || n.iter().any(|&v| v > 0.0) {
        tracing::info!(
            "renderer port RT (VICTORY_PORT_RT={}) per frame: submissions with a copy at its place over what the card brings: \
             {:.2} let through by the order, {:.2} cut behind the copy, {:.2} left to wait (the step in the copy's own list); \
             {:.2} refused with the switch off; {:.1} fills that take a copy's bytes out of its source",
            u8::from(on()),
            n[BY_ORDER],
            n[CUT],
            n[SAME_LIST],
            n[REFUSED_OFF],
            n[FORWARDED],
        );
    }
    #[cfg(feature = "diagnostics")]
    crate::host::rtstamps::line(frames);
}

#[cfg(test)]
mod tests {
    use super::{Seen, forwarded};

    fn placed(dst: usize, src: usize, len: usize) -> Seen {
        Seen::Placed { dst, src, len, from_upload: true }
    }

    /// Steps are walked last first, as a list's steps are.
    fn walk(steps: &[Seen], src: usize, len: usize) -> Option<usize> {
        forwarded(steps.iter().rev().copied(), src, len)
    }

    #[test]
    fn a_fill_behind_a_copy_that_holds_it_reads_the_copys_source() {
        assert_eq!(walk(&[placed(0x1000, 0x8000, 0xb0)], 0x1000, 0xb0), Some(0x8000));
        assert_eq!(walk(&[placed(0x1000, 0x8000, 0x100)], 0x1040, 0x20), Some(0x8040));
        let between = [placed(0x1000, 0x8000, 0xb0), Seen::Nothing, Seen::Writes(0x9000, 0x9100), placed(0x3000, 0x4000, 16)];
        assert_eq!(walk(&between, 0x1000, 0xb0), Some(0x8000));
    }

    #[test]
    fn anything_else_reads_where_it_did() {
        assert_eq!(walk(&[placed(0x1000, 0x8000, 0xb0)], 0x1080, 0x40), None);
        assert_eq!(walk(&[], 0x1000, 0xb0), None);
        assert_eq!(walk(&[placed(0x2000, 0x8000, 0xb0)], 0x1000, 0xb0), None);
        assert_eq!(
            walk(
                &[Seen::Placed { dst: 0x1000, src: 0x8000, len: 0xb0, from_upload: false }],
                0x1000,
                0xb0
            ),
            None
        );
        assert_eq!(walk(&[placed(0x1000, 0x1040, 0x100)], 0x1000, 0x40), None);
        for after in [Seen::Writes(0x10a0, 0x10b0), Seen::Writes(0x8010, 0x8020), Seen::Anything] {
            assert_eq!(walk(&[placed(0x1000, 0x8000, 0xb0), after], 0x1000, 0xb0), None, "{after:?}");
        }
        assert_eq!(
            walk(&[placed(0x1000, 0x8000, 0xb0), placed(0x1000, 0x9000, 0x10)], 0x1000, 0xb0),
            None
        );
        assert_eq!(
            walk(&[placed(0x1000, 0x9000, 0x10), placed(0x1000, 0x8000, 0xb0)], 0x1000, 0xb0),
            Some(0x8000)
        );
        assert_eq!(walk(&[placed(0x1000, 0x8000, 0xb0)], 0x1000, 0), None);
        assert_eq!(walk(&[placed(0x1000, 0x8000, 0xb0)], usize::MAX, 2), None);
    }

    #[test]
    fn the_switch_is_off_unless_asked_for() {
        assert!(!super::PORT_RT_IN_TEST.get());
        super::PORT_RT_IN_TEST.set(true);
        assert!(super::on());
        super::PORT_RT_IN_TEST.set(false);
    }
}
