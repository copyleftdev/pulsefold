//! An audit of the oracle's endpoint sweep, run next to it on every step of every seed.
//!
//! The sweep probes the intervals between endpoints it already knows: the reference's
//! bookings and the operation's own windows. An implementation that stores a window with
//! other endpoints can make availability differ in a place no such interval isolates. The
//! audit removes the guess. It probes every one-tick window across the span the generated
//! operations cover, plus one window for everything below that span and one for everything
//! above it. With integer ticks and half-open windows, if availability differs for any
//! window, it differs for some single tick, and that tick is inside one of these probes.
//! (Outside the span the reference holds nothing, so any occupancy there is a difference
//! the outer probes see.) The probe set comes from the operations alone, never from the
//! implementation's state, so a store that misreports its own entries cannot steer it.
//!
//! The assumption is that `available` answers from a set of busy intervals, so a window is
//! busy when any tick in it is. A store that answers arbitrarily is outside this argument.
//!
//! The number that matters is `audit_only_steps`: steps where the run was still green
//! under the sweep and the audit found a difference. Three shapes make it nonzero:
//!
//! - Endpoints the sweep never learns: `kept-duration`, planted here for that purpose.
//! - The outer edge: the sweep probes only between endpoints it knows, never just outside
//!   the outermost ones. Under `closed-interval`, a window ending exactly where the only
//!   booking starts is not probed until some later booking supplies an endpoint.
//! - A hidden stale entry that outlives its endpoints: under `stale-index`, a rejected
//!   move can leave a ghost entry that a covering booking hides, so the step passes. The
//!   ghost's endpoints are not in any later step's set, and a later difference that the
//!   ghost partly overlaps is invisible to every interval the sweep builds. Seed 840 at
//!   64 operations is the case the audit found; see the test that replays it.
//!
//! The audit also runs the oracle with edge probes (`Mode::Edged`) and reports the same
//! measures for it, so the fix for the second shape can be judged against the other two.
//!
//! Suggested by AheadKit in the comments on "Before You Trust the Canary, Plant a Bug".
use std::fmt;

use crate::catalog::wilson;
use crate::model::{sort_entries, Bookings, Entries, Op, Outcome, Slot, Tick, Window, CHAMBERS};
use crate::oracle::{self, Mode};
use crate::sim::generate;
use crate::stores::{Reference, Store, Variant};

/// What the audit runs: every catalog variant, plus a bug planted between the probes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subject {
    Catalog(Variant),
    /// A valid move shifts the index entry to the new start but keeps the old duration, so
    /// a longer move leaves the end of the booking out of the index. The ledger and every
    /// reply stay correct; only availability inside the booking's new tail is wrong, and
    /// that tail's start is an endpoint nothing else in the run has to share.
    KeptDuration,
}

impl Subject {
    pub fn all() -> Vec<Subject> {
        Variant::ALL.into_iter().map(Subject::Catalog).chain([Subject::KeptDuration]).collect()
    }

    pub fn name(self) -> &'static str {
        match self {
            Subject::Catalog(v) => v.name(),
            Subject::KeptDuration => "kept-duration",
        }
    }

    pub fn correct(self) -> bool {
        matches!(self, Subject::Catalog(v) if v.correct())
    }

    pub fn build(self) -> Box<dyn Store> {
        match self {
            Subject::Catalog(v) => v.build(),
            Subject::KeptDuration => Box::new(KeptDuration::default()),
        }
    }
}

#[derive(Default)]
struct KeptDuration {
    ledger: Bookings,
    index: [Vec<(String, Slot)>; CHAMBERS],
}

impl KeptDuration {
    fn conflicts(&self, slot: Slot, exclude: Option<&str>) -> bool {
        self.ledger.iter().any(|(k, s)| Some(k.as_str()) != exclude && s.overlaps(slot))
    }
}

impl Store for KeptDuration {
    fn reserve(&mut self, id: &str, slot: Slot) -> Outcome {
        if self.ledger.contains_key(id) {
            return Outcome::Duplicate;
        }
        if self.conflicts(slot, None) {
            return Outcome::Conflict;
        }
        self.ledger.insert(id.into(), slot);
        self.index[slot.chamber].push((id.into(), slot));
        Outcome::Ok
    }

    fn reschedule(&mut self, id: &str, window: Window) -> Outcome {
        let Some(old) = self.ledger.get(id).copied() else {
            return Outcome::NotFound;
        };
        let slot = Slot { chamber: old.chamber, window };
        if self.conflicts(slot, Some(id)) {
            return Outcome::Conflict;
        }
        self.ledger.insert(id.into(), slot);
        let room = &mut self.index[old.chamber];
        room.retain(|(k, _)| k != id);
        let duration = old.window.end - old.window.start;
        let shifted = Window { start: window.start, end: window.start + duration };
        room.push((id.into(), Slot { chamber: old.chamber, window: shifted }));
        Outcome::Ok
    }

    fn bookings(&self) -> Bookings {
        self.ledger.clone()
    }

    fn available(&self, window: Window) -> Vec<usize> {
        (0..CHAMBERS).filter(|&c| !self.index[c].iter().any(|(_, s)| s.window.overlaps(window))).collect()
    }

    fn answers_from(&self) -> Entries {
        sort_entries(self.index.iter().flatten().cloned().collect())
    }
}

/// Every one-tick window across the span of `ops`, plus everything below and above it.
pub fn audit_windows(ops: &[Op]) -> Vec<Window> {
    let windows = ops.iter().map(|op| match op {
        Op::Reserve(_, s) => s.window,
        Op::Move(_, w) => *w,
    });
    let (lo, hi) = windows.fold((Tick::MAX, Tick::MIN), |(lo, hi), w| (lo.min(w.start), hi.max(w.end)));
    if lo >= hi {
        return vec![Window { start: Tick::MIN, end: Tick::MAX }];
    }
    let below = (lo > Tick::MIN).then_some(Window { start: Tick::MIN, end: lo });
    let above = (hi < Tick::MAX).then_some(Window { start: hi, end: Tick::MAX });
    below.into_iter().chain((lo..hi).map(|t| Window { start: t, end: t + 1 })).chain(above).collect()
}

/// One subject across many seeds: when the sweep and the audit first see a failure.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub subject: Subject,
    pub runs: u64,
    pub steps: u64,
    pub probes: u64,
    /// Seeds where the oracle, sweep included, failed some step.
    pub sweep_seeds: u64,
    /// Seeds where the audit failed some step.
    pub audit_seeds: u64,
    /// Steps where the oracle passed and the audit failed, before the oracle's first failure.
    pub audit_only_steps: u64,
    /// Seeds the audit failed and the oracle passed throughout.
    pub missed_seeds: u64,
    /// Seeds both failed, the audit at an earlier step.
    pub earlier_seeds: u64,
    /// First such seed, the step where the audit failed, and the difference it saw.
    pub first: Option<(u64, usize, String)>,
    /// 1-based step of the first failure in each failing seed, sorted.
    pub sweep_ops: Vec<usize>,
    pub audit_ops: Vec<usize>,
    /// The same three measures for the oracle with edge probes (`Mode::Edged`).
    pub edged_seeds: u64,
    pub edged_ops: Vec<usize>,
    pub edged_audit_only_steps: u64,
    pub edged_first: Option<(u64, usize, String)>,
}

/// Median by nearest rank, or `-` when nothing failed.
fn median(sorted: &[usize]) -> String {
    if sorted.is_empty() {
        return "-".into();
    }
    sorted[(sorted.len() + 1) / 2 - 1].to_string()
}

pub fn audit_subject(subject: Subject, first_seed: u64, runs: u64, ops: usize) -> Row {
    let mut row = Row {
        subject,
        runs,
        steps: 0,
        probes: 0,
        sweep_seeds: 0,
        audit_seeds: 0,
        audit_only_steps: 0,
        missed_seeds: 0,
        earlier_seeds: 0,
        first: None,
        sweep_ops: Vec::new(),
        audit_ops: Vec::new(),
        edged_seeds: 0,
        edged_ops: Vec::new(),
        edged_audit_only_steps: 0,
        edged_first: None,
    };
    for seed in (0..runs).map(|i| first_seed.wrapping_add(i)) {
        let (_, generated) = generate(seed, ops);
        let windows = audit_windows(&generated);
        let mut reference = Reference::default();
        let mut store = subject.build();
        // The edged oracle gets its own pair; both pairs see the same operations.
        let mut edged_reference = Reference::default();
        let mut edged_store = subject.build();
        let (mut sweep_at, mut audit_at, mut edged_at) = (None, None, None);
        for (i, op) in generated.iter().enumerate() {
            let s = oracle::step_with(&mut reference, store.as_mut(), op, Mode::Full);
            let e = oracle::step_with(&mut edged_reference, edged_store.as_mut(), op, Mode::Edged);
            row.steps += 1;
            row.probes += windows.len() as u64;
            let diff = windows.iter().find_map(|&w| {
                let (want, got) = (reference.available(w), store.available(w));
                (want != got).then(|| format!("window {w} available {got:?}, reference {want:?}"))
            });
            if let Some(d) = &diff {
                if audit_at.is_none() {
                    audit_at = Some(i);
                    if sweep_at.is_none() && s.passed() && row.first.is_none() {
                        row.first = Some((seed, i + 1, d.clone()));
                    }
                }
                if sweep_at.is_none() && s.passed() {
                    row.audit_only_steps += 1;
                }
                if edged_at.is_none() && e.passed() {
                    row.edged_audit_only_steps += 1;
                    if row.edged_first.is_none() {
                        row.edged_first = Some((seed, i + 1, d.clone()));
                    }
                }
            }
            if !s.passed() && sweep_at.is_none() {
                sweep_at = Some(i);
            }
            if !e.passed() && edged_at.is_none() {
                edged_at = Some(i);
            }
        }
        row.edged_ops.extend(edged_at.map(|i| i + 1));
        row.edged_seeds += u64::from(edged_at.is_some());
        row.sweep_ops.extend(sweep_at.map(|i| i + 1));
        row.audit_ops.extend(audit_at.map(|i| i + 1));
        row.sweep_seeds += u64::from(sweep_at.is_some());
        row.audit_seeds += u64::from(audit_at.is_some());
        match (sweep_at, audit_at) {
            (None, Some(_)) => row.missed_seeds += 1,
            (Some(s), Some(a)) if a < s => row.earlier_seeds += 1,
            _ => {}
        }
    }
    row.sweep_ops.sort_unstable();
    row.audit_ops.sort_unstable();
    row.edged_ops.sort_unstable();
    row
}

pub struct Audit {
    pub first_seed: u64,
    pub runs: u64,
    pub ops: usize,
    pub rows: Vec<Row>,
}

pub fn audit(first_seed: u64, runs: u64, ops: usize) -> Audit {
    let rows = Subject::all().into_iter().map(|s| audit_subject(s, first_seed, runs, ops)).collect();
    Audit { first_seed, runs, ops, rows }
}

impl Audit {
    /// No control flagged by either the sweep or the audit. Steps the audit flags while
    /// the sweep is green are findings about the sweep, reported rather than failed.
    pub fn sound(&self) -> bool {
        self.rows.iter().filter(|r| r.subject.correct()).all(|r| r.sweep_seeds == 0 && r.audit_seeds == 0 && r.edged_seeds == 0)
    }
}

fn example(first: &Option<(u64, usize, String)>) -> String {
    first.as_ref().map_or_else(|| "-".into(), |(seed, step, d)| format!("seed {seed} op {step}: {d}"))
}

impl fmt::Display for Audit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let last = self.first_seed.wrapping_add(self.runs.saturating_sub(1));
        writeln!(f, "# seeds {}..={last}, {} operations each; rates are per seed, ci95 is Wilson", self.first_seed, self.ops)?;
        writeln!(f, "variant\tkind\tsweep\taudit\tsweep_median_op\taudit_median_op\taudit_only_steps\tmissed_by_sweep\tmissed_ci95\taudit_earlier\tedged\tedged_median_op\taudit_only_steps_edged\tprobes_per_step\tfirst_audit_only\tfirst_audit_only_edged")?;
        for r in &self.rows {
            let (lo, hi) = wilson(r.missed_seeds, r.runs);
            let kind = if r.subject.correct() {
                "control"
            } else if r.subject == Subject::KeptDuration {
                "planted-between-probes"
            } else {
                "bug"
            };
            writeln!(
                f,
                "{}\t{kind}\t{}/{}\t{}/{}\t{}\t{}\t{}\t{}/{}\t{lo:.3}-{hi:.3}\t{}\t{}/{}\t{}\t{}\t{}\t{}\t{}",
                r.subject.name(),
                r.sweep_seeds,
                r.runs,
                r.audit_seeds,
                r.runs,
                median(&r.sweep_ops),
                median(&r.audit_ops),
                r.audit_only_steps,
                r.missed_seeds,
                r.runs,
                r.earlier_seeds,
                r.edged_seeds,
                r.runs,
                median(&r.edged_ops),
                r.edged_audit_only_steps,
                r.probes / r.steps.max(1),
                example(&r.first),
                example(&r.edged_first),
            )?;
        }
        writeln!(
            f,
            "result\t{}",
            if self.sound() { "sound: no control flagged by the sweep, the edged sweep or the audit" } else { "unsound: a control was flagged" }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(start: Tick, end: Tick) -> Window {
        Window { start, end }
    }

    #[test]
    fn audit_windows_cover_every_tick_once() {
        let ops = vec![
            Op::Reserve("A".into(), Slot { chamber: 0, window: w(600, 630) }),
            Op::Move("A".into(), w(615, 660)),
        ];
        let ws = audit_windows(&ops);
        assert_eq!(ws.first(), Some(&w(0, 600)));
        assert_eq!(ws.last(), Some(&w(660, Tick::MAX)));
        assert_eq!(ws.len(), 60 + 2);
        assert!(ws.windows(2).all(|p| p[0].end == p[1].start), "contiguous, no gaps or overlaps");
    }

    #[test]
    fn kept_duration_is_invisible_to_the_sweep_but_not_the_audit() {
        // A moves from a 15-tick window to a 60-tick one. The index keeps 15 ticks, so
        // 660-705 looks free. The sweep's probe from 645 to 705 still overlaps the kept
        // part and agrees with the reference; a one-tick probe inside the tail does not.
        let ops = vec![Op::Reserve("A".into(), Slot { chamber: 0, window: w(600, 615) }), Op::Move("A".into(), w(645, 705))];
        let mut reference = Reference::default();
        let mut store = Subject::KeptDuration.build();
        for op in &ops {
            assert!(oracle::step_with(&mut reference, store.as_mut(), op, Mode::Full).passed(), "{op}");
        }
        assert_eq!(reference.available(w(680, 681)), vec![1]);
        assert_eq!(store.available(w(680, 681)), vec![0, 1]);
        assert!(audit_windows(&ops).iter().any(|&x| reference.available(x) != store.available(x)));
        assert_eq!(store.bookings(), reference.bookings(), "the ledger is right; only the index is wrong");
    }

    #[test]
    fn what_the_audit_finds_beyond_the_sweep() {
        let a = audit(1, 100, 48);
        assert!(a.sound(), "{a}");
        let row = |name: &str| a.rows.iter().find(|r| r.subject.name() == name).unwrap();
        // At this size, bugs whose wrong entries carry known endpoints never get ahead of
        // the sweep. (stale-index does, rarely: see the seed 840 test.)
        for name in ["stale-index", "leftover-entry", "wrong-bucket", "index-before-check"] {
            assert_eq!(row(name).audit_only_steps, 0, "{name}\n{a}");
        }
        // Edges and invented endpoints: the audit sees these while the sweep is still green.
        for name in ["closed-interval", "kept-duration"] {
            assert!(row(name).audit_only_steps > 0 && row(name).earlier_seeds > 0, "{name}\n{a}");
        }
    }

    #[test]
    fn the_sweep_never_probes_past_the_outermost_endpoint() {
        // One booking, C2 795-825: the sweep's only interval is the booking itself, so a
        // window ending at 795, which closed-interval wrongly calls busy, is never probed.
        let op = Op::Reserve("C".into(), Slot { chamber: 1, window: w(795, 825) });
        let mut reference = Reference::default();
        let mut store = Subject::Catalog(Variant::ClosedInterval).build();
        assert!(oracle::step_with(&mut reference, store.as_mut(), &op, Mode::Full).passed());
        assert_eq!((reference.available(w(794, 795)), store.available(w(794, 795))), (vec![0, 1], vec![0]));
    }

    #[test]
    fn a_hidden_ghost_masks_a_later_stale_write_from_the_sweep() {
        // Seed 840, op 26: a rejected move writes the ghost B 960-1050 into C2's index.
        // C 930-990 covers its only visible part, so nothing is observable and the step
        // passes. Op 36: a rejected move of C drops C's real entry, so 930-960 is free in
        // the index. Every sweep interval that reaches 930-960 also reaches past 960,
        // where the ghost still makes the room busy, and 960 is no longer an endpoint the
        // sweep knows. The sweep passes; a one-tick probe does not.
        let (_, ops) = generate(840, 64);
        let mut reference = Reference::default();
        let mut store = Subject::Catalog(Variant::StaleIndex).build();
        for (i, op) in ops.iter().enumerate().take(36) {
            let s = oracle::step_with(&mut reference, store.as_mut(), op, Mode::Full);
            assert!(s.passed(), "op {} {op}: {:?}", i + 1, s.reasons);
        }
        assert_eq!(ops[25], Op::Move("B".into(), w(960, 1050)));
        assert_eq!(ops[35], Op::Move("C".into(), w(1110, 1125)));
        assert_eq!((reference.available(w(940, 941)), store.available(w(940, 941))), (vec![], vec![1]));
    }
}
