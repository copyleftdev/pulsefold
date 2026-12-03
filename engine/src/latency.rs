//! When a bug enters the store, when it first shows through the API, and when the oracle
//! first reports it.
//!
//! Three steps per seed, each the first at which:
//!
//! - **introduced**: the store first does something wrong: it replies wrongly, or its state
//!   disagrees with the true bookings (its booking list, or what it answers availability
//!   from, `answers_from`). Reading that state is something only a simulator can do: the
//!   stores here are ours, so their self-report is trusted.
//! - **observable**: some black-box answer differs from the reference: the operation's
//!   result, the booking list, or availability in any one-tick window (the audit's probes,
//!   which are complete for availability; see `audit`).
//! - **detected**: the oracle, sweep included, fails the step.
//!
//! `introduced <= observable` holds for every bug that lives in stored state: a store whose
//! bookings and index both agree with the truth answers availability correctly, and a
//! wrong reply counts as both. A wrong decision (`no-self-exclusion`) shows in its reply,
//! so there the two coincide. A bug in the read path (`closed-interval`) is never
//! introduced in this sense; it is observable the first time the generator exercises it.
//! `observable <= detected` holds because every check the oracle makes is an observation.
//!
//! A seed is **silent** when state went wrong and nothing observable followed before the
//! run ended: the drifting secondary record that halfcycle described in the comments.
//! Some of those heal (a later valid move rewrites the entry); the rest are still wrong at
//! the end of the run. Suggested by GnomeMan on copyleftdev/canary-article issue #3.
use std::fmt;

use crate::audit::{audit_windows, Subject};
use crate::model::{entries_of, sort_entries, Op, Window};
use crate::oracle::{self, Mode};
use crate::sim::generate;
use crate::stores::{Reference, Store};

/// The three firsts for one seed, as 1-based operation numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Firsts {
    pub introduced: Option<usize>,
    pub observable: Option<usize>,
    pub detected: Option<usize>,
    /// State was wrong at some step and right again at the end of the run.
    pub healed: bool,
}

fn diverged(reference: &Reference, store: &dyn Store) -> bool {
    let truth = reference.bookings();
    store.bookings() != truth || sort_entries(store.answers_from()) != sort_entries(entries_of(&truth))
}

fn observable(reference: &Reference, store: &dyn Store, windows: &[Window], step_failed_on_reply: bool) -> bool {
    step_failed_on_reply || windows.iter().any(|&w| reference.available(w) != store.available(w))
}

/// Runs `ops` to the end (not stopping at the first failure) and records the three firsts.
pub fn firsts(subject: Subject, ops: &[Op]) -> Firsts {
    let windows = audit_windows(ops);
    let mut reference = Reference::default();
    let mut store = subject.build();
    let mut f = Firsts::default();
    let mut wrong_now = false;
    for (i, op) in ops.iter().enumerate() {
        let s = oracle::step_with(&mut reference, store.as_mut(), op, Mode::Full);
        let on_reply = s.result != s.expected || store.bookings() != s.ledger;
        wrong_now = diverged(&reference, store.as_ref());
        if (wrong_now || on_reply) && f.introduced.is_none() {
            f.introduced = Some(i + 1);
        }
        if f.observable.is_none() && observable(&reference, store.as_ref(), &windows, on_reply) {
            f.observable = Some(i + 1);
        }
        if f.detected.is_none() && !s.passed() {
            f.detected = Some(i + 1);
        }
    }
    f.healed = f.introduced.is_some() && !wrong_now;
    f
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub subject: Subject,
    pub runs: u64,
    pub introduced: u64,
    pub observable: u64,
    pub detected: u64,
    /// Introduced, never observable in the run.
    pub silent: u64,
    /// Silent, and the state was right again by the end.
    pub silent_healed: u64,
    /// For seeds both introduced and observable: observable - introduced, sorted.
    pub latent: Vec<usize>,
    /// For seeds both observable and detected: detected - observable, sorted.
    pub lag: Vec<usize>,
    /// The seed with the longest latent gap (the first such seed on a tie).
    pub longest: Option<(u64, Firsts)>,
}

pub fn measure(subject: Subject, first_seed: u64, runs: u64, ops: usize) -> Row {
    let mut row = Row {
        subject,
        runs,
        introduced: 0,
        observable: 0,
        detected: 0,
        silent: 0,
        silent_healed: 0,
        latent: Vec::new(),
        lag: Vec::new(),
        longest: None,
    };
    for seed in (0..runs).map(|i| first_seed.wrapping_add(i)) {
        let (_, generated) = generate(seed, ops);
        let f = firsts(subject, &generated);
        row.introduced += u64::from(f.introduced.is_some());
        row.observable += u64::from(f.observable.is_some());
        row.detected += u64::from(f.detected.is_some());
        match (f.introduced, f.observable) {
            (Some(i), Some(o)) => {
                assert!(i <= o, "{} seed {seed}: observable at {o} before introduced at {i}", subject.name());
                let gap = o - i;
                if row.longest.map_or(true, |(_, l)| gap > l.observable.unwrap() - l.introduced.unwrap()) {
                    row.longest = Some((seed, f));
                }
                row.latent.push(gap);
            }
            (Some(_), None) => {
                row.silent += 1;
                row.silent_healed += u64::from(f.healed);
            }
            _ => {}
        }
        if let (Some(o), Some(d)) = (f.observable, f.detected) {
            assert!(o <= d, "{} seed {seed}: detected at {d} before observable at {o}", subject.name());
            row.lag.push(d - o);
        }
    }
    row.latent.sort_unstable();
    row.lag.sort_unstable();
    row
}

pub struct Latency {
    pub first_seed: u64,
    pub runs: u64,
    pub ops: usize,
    pub rows: Vec<Row>,
}

pub fn latency(first_seed: u64, runs: u64, ops: usize) -> Latency {
    let rows = Subject::all().into_iter().map(|s| measure(s, first_seed, runs, ops)).collect();
    Latency { first_seed, runs, ops, rows }
}

impl Latency {
    /// No control's state ever diverged, showed, or was flagged.
    pub fn sound(&self) -> bool {
        self.rows.iter().filter(|r| r.subject.correct()).all(|r| r.introduced == 0 && r.observable == 0 && r.detected == 0)
    }
}

/// Nearest-rank percentile, or `-` for an empty slice.
fn pct(sorted: &[usize], p: usize) -> String {
    if sorted.is_empty() {
        return "-".into();
    }
    sorted[((p * sorted.len() + 99) / 100).max(1) - 1].to_string()
}

impl fmt::Display for Latency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let last = self.first_seed.wrapping_add(self.runs.saturating_sub(1));
        writeln!(f, "# seeds {}..={last}, {} operations each; gaps are in operations", self.first_seed, self.ops)?;
        writeln!(f, "variant\tintroduced\tobservable\tdetected\tsilent\tsilent_healed\tlatent_zero\tlatent_median\tlatent_p90\tlatent_max\tlag_nonzero\tlag_max\tlongest_latent")?;
        for r in &self.rows {
            let n = r.runs;
            writeln!(
                f,
                "{}\t{}/{n}\t{}/{n}\t{}/{n}\t{}\t{}\t{}/{}\t{}\t{}\t{}\t{}/{}\t{}\t{}",
                r.subject.name(),
                r.introduced,
                r.observable,
                r.detected,
                r.silent,
                r.silent_healed,
                r.latent.iter().filter(|&&g| g == 0).count(),
                r.latent.len(),
                pct(&r.latent, 50),
                pct(&r.latent, 90),
                r.latent.last().map_or("-".into(), usize::to_string),
                r.lag.iter().filter(|&&g| g > 0).count(),
                r.lag.len(),
                r.lag.last().map_or("-".into(), usize::to_string),
                r.longest.map_or("-".into(), |(seed, x)| format!(
                    "seed {seed}: introduced op {}, observable op {}, detected op {}",
                    x.introduced.unwrap(),
                    x.observable.unwrap(),
                    x.detected.map_or("-".into(), |d| d.to_string())
                )),
            )?;
        }
        writeln!(f, "result\t{}", if self.sound() { "sound: no control diverged, showed or was flagged" } else { "unsound" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assay;
    use crate::stores::Variant;

    #[test]
    fn a_covered_stale_write_is_introduced_before_it_shows() {
        // A's move to 600-700 is rejected (B holds 660-700), and the stale write files A at
        // 600-700. That covers A's real slot and only adds 660-700, which B already fills,
        // so no answer changes. Moving B away leaves the ghost answering for 660-700.
        let ops = assay::parse("reserve A 0 600 660\nreserve B 0 660 700\nmove A 600 700\nmove B 800 840").unwrap();
        let f = firsts(Subject::Catalog(Variant::StaleIndex), &ops);
        assert_eq!((f.introduced, f.observable, f.detected), (Some(3), Some(4), Some(4)), "{f:?}");
        let f = firsts(Subject::Catalog(Variant::Indexed), &ops);
        assert_eq!(f, Firsts::default());
    }

    #[test]
    fn latent_gap_on_the_seed_840_ghost() {
        let (_, ops) = generate(840, 64);
        let f = firsts(Subject::Catalog(Variant::StaleIndex), &ops);
        assert_eq!(f.introduced, Some(26), "{f:?}");
        assert!(f.observable.unwrap() > 26 && f.observable <= f.detected, "{f:?}");
    }

    #[test]
    fn read_path_bugs_are_never_introduced_and_decision_bugs_show_at_once() {
        let r = measure(Subject::Catalog(Variant::ClosedInterval), 1, 100, 48);
        assert!(r.introduced == 0 && r.observable > 0, "closed-interval");
        let r = measure(Subject::Catalog(Variant::NoSelfExclusion), 1, 100, 48);
        assert!(r.introduced > 0 && r.latent.iter().all(|&g| g == 0) && r.silent == 0, "no-self-exclusion");
    }

    #[test]
    fn controls_never_diverge() {
        assert!(latency(1, 50, 48).sound());
    }
}
