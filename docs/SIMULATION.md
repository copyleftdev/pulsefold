# Deterministic simulation

`pulsefold sim` generates operations from a seed, runs them against one implementation and the reference, checks properties at every step, and shrinks the first failure to a replayable assay. The approach follows TigerBeetle's VOPR (seeded runs, swarm testing) and Antithesis-style properties (always/sometimes).

    pulsefold sim [--variant V] [--seed N] [--runs K] [--ops L] [--shrink-to DIR]

Defaults: `--variant indexed --seed 1 --runs 100 --ops 48`. Seeds `N..N+K-1` run in order.

| Exit | Meaning |
|---|---|
| 0 | No failure, and every sometimes-property fired. |
| 1 | A failure was found. The report names the seed, the reason, the shrunk operations and the command that reproduces it. |
| 2 | Usage error. |
| 3 | **Weak:** no failure, but some sometimes-property never fired, so a green result says little. |

## Seeds and swarm

The generator is SplitMix64 with Lemire's unbiased range reduction (`engine/src/rng.rs`), so a seed means the same run on every platform. Each seed first draws its own knobs: how many booking IDs are in play, how often an operation is a move, how often a window is placed against an existing booking, and how wide the time region is. Different seeds stress different mixes instead of one average mix. Operations are a pure function of the seed, and a shorter run is a prefix of a longer one. Tests pin the first operations of seed 1 and a fingerprint of seeds 1–100, so a generator change cannot silently change what a published seed means.

## Properties

**Always:** `agrees_with_reference`. After every operation, the implementation's result, booking list and availability match the reference. Availability is probed in the moved booking's original window and the attempted window; if both agree, a sweep probes every interval between consecutive endpoints of the reference's bookings and the operation's windows.

**Sometimes** (each must fire at least once per report):

| Property | Fires when |
|---|---|
| `rejected_move` | a move is rejected with `CONFLICT` |
| `stale_write_observable` | a stale index write on that rejected move would change some availability answer |
| `stale_write_hidden_from_named_probes` | ...but neither the full original nor the full attempted window would show it |
| `valid_move` | a move is accepted |
| `move_after_rejection` | a booking moves after one of its moves was rejected |
| `stale_write_hidden` | a stale index write on a rejected move would change no availability answer at all |
| `hidden_stale_write_uncovered` | such a hidden write would show after another booking moves off it |
| `touching_accept` | an operation touching another booking end-to-start is accepted |
| `duplicate_rejected` | a reserve of an existing ID is rejected |
| `missing_move` | a move of an unknown ID is rejected |
| `chamber_full` | no chamber is free in a probed window |

Sometimes-properties are judged from the reference alone, so they count the same situations for every variant.

## Shrinking

The first failing seed is cut at its failing operation, then minimized: delete chunks of operations, fold a move into the reserve of the same booking, repeat until nothing changes, and rename IDs to `A`, `B`, ... in order of appearance. Every step keeps the failure. `--shrink-to DIR` writes `seed-N.assay` and a one-turn `seed-N.session`; `pulsefold trace DIR/seed-N.session` produces a trace v2 file the browser console imports. A simulation has no agent response, so its marker is `UNOBSERVED`.

## What it found about the stale-index bug

Measured with `pulsefold sim --variant stale-index --seed 1 --runs 1000 --ops 64`:

- 859 of 1000 seeds fail. The others never produce an observable stale write.
- The full **attempted** window never catches it: the conflicting booking keeps that chamber busy there either way.
- The full **original** window reports the failure first in 691 seeds (80%). It misses when the attempted window overlaps the original one (the stale entry still covers part of it) or another booking covers it.
- The remaining 168 (20%) are visible only to the sweep, in the vacated or newly claimed part of the window. This matches the independently computed `stale_write_hidden_from_named_probes` rate for correct runs (1126 of 5655 observable stale writes).
- A stale write can be **latent**: if other bookings cover everything it changed, no availability query can see it, and it surfaces operations later when that cover moves. A test checks that every late catch follows only invisible stale writes, so the sweep never misses an observable one.

All three correct variants (`scan`, `indexed`, `rebuild`) pass 1000 seeds with every sometimes-property reached.

## Planted-bug catalog

    pulsefold catalog [--seed N] [--runs K] [--ops L]     # defaults: 1, 1000, 64

Each row runs the same seeds against one implementation. Exit 0 means every bug was found at least once and no correct implementation (control) was ever flagged.

| Variant | Kind | What it gets wrong | Minimal witness |
|---|---|---|---|
| `scan`, `indexed`, `rebuild` | control | nothing | |
| `stale-index` | bug | a rejected move still writes the attempted slot into the index | 3 ops |
| `leftover-entry` | bug | a valid move adds the new index entry but leaves the old one | 2 ops |
| `closed-interval` | bug | index lookups treat touching intervals as overlapping | 2 ops |
| `wrong-bucket` | bug | every booking is filed under the first chamber's index list | 1 op |
| `index-before-check` | bug | a reserve writes the index before the duplicate and conflict checks | 2 ops |
| `no-self-exclusion` | bug | a move conflicts with the booking's own current slot (not index-related; a contrast) | 2 ops |

The index is a list of entries per chamber, as agent code usually writes it, so a leftover or misfiled entry can exist instead of being silently overwritten. Each bug has a hand-written minimal witness in the tests that fails on it and passes on `indexed`.

Measured with `pulsefold catalog --runs 1000 --ops 64` (rates per seed; 95% Wilson intervals; "op" is the operation number of the first failure):

| Variant | Detected | 95% CI | Median op | p90 op | Named probes only | Median op, named only | Shrunk | First check |
|---|---|---|---|---|---|---|---|---|
| `scan` | 0/1000 | 0.000–0.004 | – | – | 0/1000 | – | – | – |
| `indexed` | 0/1000 | 0.000–0.004 | – | – | 0/1000 | – | – | – |
| `rebuild` | 0/1000 | 0.000–0.004 | – | – | 0/1000 | – | – | – |
| `stale-index` | 859/1000 | 0.836–0.879 | 20 | 43 | 850/1000 | 21 | 3 | original 691, sweep 168 |
| `leftover-entry` | 999/1000 | 0.994–1.000 | 8 | 19 | 998/1000 | 9 | 2 | original 701, sweep 298 |
| `closed-interval` | 1000/1000 | 0.996–1.000 | 3 | 7 | 999/1000 | 8 | 2 | sweep 835, attempted 150, original 15 |
| `wrong-bucket` | 943/1000 | 0.927–0.956 | 3 | 16 | 943/1000 | 3 | 1 | attempted 943 |
| `index-before-check` | 1000/1000 | 0.996–1.000 | 6 | 19 | 1000/1000 | 7 | 2 | attempted 621, sweep 358, original 21 |
| `no-self-exclusion` | 967/1000 | 0.954–0.976 | 14 | 36 | 967/1000 | 14 | 2 | result 967 |

What the table supports:

- **No false positives:** 0 of 3000 control runs flagged; each control's 95% upper bound is 0.4%.
- **Misses are coverage, not blindness, where tested.** For `wrong-bucket` and `no-self-exclusion`, a test checks all 1000 seeds: a seed is detected exactly when the generator triggered the bug (an accepted reserve in C2; a move overlapping its own slot that the reference accepts). The 141 `stale-index` misses are seeds with no observable stale write or with one still latent when the run ended; the tests do not separate those two.
- **The sweep mostly buys speed.** With only the two named windows, almost the same seeds are caught eventually (850 vs 859 for `stale-index`), because latent damage surfaces later. The clearest gain is `closed-interval`: median first detection at operation 3 with the sweep, 8 without. A test checks per seed that the full oracle never detects later than the named-only one.
- These are rates for this generator, run length and swarm, not for agent-written code.

## Auditing the sweep

The sweep chooses its probes from endpoints it already knows. A reader, AheadKit, asked in the comments on the follow-up article what a check that does not depend on that guess would look like. `pulsefold audit` is that check, run next to the oracle on every step of every seed:

    pulsefold audit [--seed N] [--runs K] [--ops L]       # defaults: 1, 1000, 64

It probes every one-tick window across the span the generated operations cover, plus one window below that span and one above it. Ticks are integers and windows are half-open, so if availability differs for any window it differs for some single tick, and that tick is inside one of these probes. The probes come from the operations alone, never from the implementation's state, so a store that misreports its own entries cannot steer them. The argument assumes `available` answers from a set of busy intervals.

The audit adds one store that is not in the catalog, `kept-duration`: a valid move shifts the index entry to the new start but keeps the old duration, so a longer move leaves the booking's tail out of the index. The ledger and every reply stay right; it exists to put a wrong entry where the sweep has no endpoint.

Measured with `pulsefold audit --runs 1000 --ops 64` (about 12 seconds on one core with the edged sweep alongside; 513 probes per step on average). "Audit-only steps" are steps where the run was still green under the oracle and the audit saw a difference; "audit earlier" counts seeds where the audit failed at an earlier operation than the oracle.

| Variant | Oracle | Audit | Median op, oracle | Median op, audit | Audit-only steps | Missed by oracle | Audit earlier |
|---|---|---|---|---|---|---|---|
| `scan`, `indexed`, `rebuild` | 0/1000 each | 0/1000 each | – | – | 0 | 0 | 0 |
| `stale-index` | 859/1000 | 859/1000 | 20 | 20 | 5 | 0/1000 | 1 |
| `leftover-entry` | 999/1000 | 999/1000 | 8 | 8 | 0 | 0/1000 | 0 |
| `closed-interval` | 1000/1000 | 1000/1000 | 3 | 1 | 1169 | 0/1000 | 1000 |
| `wrong-bucket` | 943/1000 | 943/1000 | 3 | 3 | 0 | 0/1000 | 0 |
| `index-before-check` | 1000/1000 | 1000/1000 | 6 | 6 | 0 | 0/1000 | 0 |
| `no-self-exclusion` | 967/1000 | 962/1000 | 14 | 14 | 0 | 0/1000 | 0 |
| `kept-duration` (audit only) | 999/1000 | 999/1000 | 10 | 8 | 1854 | 0/1000 | 500 |

What it found:

- **No false positives from the audit either:** 0 of 3000 control runs flagged.
- **The oracle never missed a seed the audit caught.** Within 64 operations, later steps always supplied an endpoint that exposed the difference. What the sweep loses is time.
- **The sweep never looks past the outermost endpoint.** With one booking, C2 795–825, its only probe is the booking itself, so a window ending at 795, which `closed-interval` wrongly calls busy, is never asked about. The audit catches `closed-interval` at the first operation in the median seed, against the third for the oracle, and earlier in all 1000 seeds.
- **A hidden stale entry can outlive its endpoints.** In seed 840 a rejected move leaves a ghost entry that a covering booking hides, so the step correctly passes. Ten operations later a second rejected move drops a real entry. The ghost still overlaps part of every interval the sweep builds there, and its endpoint has left the ledger, so the sweep agrees with the reference while a one-tick probe does not. The earlier version of this page said the sweep was complete for stale entries. That holds only for the entry written at the current step.
- **Invented endpoints cost time, not detection, here.** `kept-duration` is caught first by the audit in half the seeds, two operations earlier at the median.
- `no-self-exclusion` differs only in its replies, which the audit does not check; the oracle's result comparison catches the five seeds the audit misses.

### Edge probes

The edge finding has a one-line fix: probe everything below the lowest endpoint the sweep knows and everything above the highest. That is `Mode::Edged` in `oracle.rs`, and the audit runs it next to the sweep (the `edged` columns). Same 1000 seeds × 64 operations:

| Variant | Median op, sweep | Median op, edged | Audit-only steps, sweep | Audit-only steps, edged |
|---|---|---|---|---|
| `closed-interval` | 3 | 1 | 1169 | 0 |
| `kept-duration` | 10 | 9 | 1854 | 1329 |
| `stale-index` | 20 | 20 | 5 | 5 |
| every other variant and control | unchanged | unchanged | 0 | 0 |

The edges close the gap they were meant to close: `closed-interval` is now caught at the same step as the audit in every seed. They also help `kept-duration` when the missing tail is past the last booking. They cannot help seed 840, whose problem is inside the span. Sessions and the published numbers still use `Mode::Full`; switching the default would change every pinned catalog number, so it is a separate decision.

The audit is cheap enough here to run on every seeded run. Against a live system each probe is a real call, so it would be sampled on steps the oracle passes, since that is the only place it can disagree.

## When a bug enters, shows, and is caught

Asked on [canary-article issue #3](https://github.com/copyleftdev/canary-article/issues/3) by GnomeMan: record when a bug was introduced separately from when it first became observable. `pulsefold latency` runs every seed to the end and records three steps:

    pulsefold latency [--seed N] [--runs K] [--ops L]     # defaults: 1, 1000, 64

- **Introduced:** the store first does something wrong: a wrong reply, or state that disagrees with the true bookings (its booking list, or what it answers availability from). Only a simulator can read that state; the stores are ours, so their report of it is trusted.
- **Observable:** some black-box answer first differs: the result, the booking list, or availability in any one-tick window (the audit's probes).
- **Detected:** the oracle first fails the step.

A seed is **silent** when the store went wrong and nothing observable followed before the run ended. That is the drift halfcycle predicted in the comments: the answer and the main record are right, and a secondary record is not.

At 1000 seeds × 64 operations (7 seconds):

| Variant | Introduced | Silent | Latent (introduced before observable) | Longest latent gap | Detected after observable |
|---|---|---|---|---|---|
| controls | 0/1000 each | 0 | – | – | – |
| `stale-index` | 859 | 0 | 21 seeds | 23 operations (seed 737) | 1 seed, 5 operations (seed 840) |
| `leftover-entry` | 999 | 0 | 89 seeds | 37 operations (seed 234) | 0 |
| `closed-interval` | never (a read-path bug) | – | – | – | 1000 seeds, up to 7 |
| `wrong-bucket` | 943 | 0 | 0 | 0 | 0 |
| `index-before-check` | 1000 | 0 | 148 seeds | 18 operations (seed 12) | 0 |
| `no-self-exclusion` | 967 | 0 | 0 (its wrong replies show at once) | 0 | 0 |
| `kept-duration` | 999 | 0 | 28 seeds | 36 operations (seed 809) | 500 seeds, up to 60 |

Most bugs show the step they enter. The minority that do not can sit unseen for dozens of operations, and at 64 operations every one of them eventually showed. Shorter runs are where drift stays silent:

| Operations per seed | `leftover-entry` silent | `index-before-check` silent (healed) | `stale-index` silent (healed) | `kept-duration` silent |
|---|---|---|---|---|
| 8 | 30 of 598 | 28 of 706 (5) | 3 of 89 (1) | 7 of 546 |
| 16 | 28 of 884 | 13 of 893 (3) | 3 of 318 (2) | 7 of 863 |
| 32 | 7 of 985 | 2 of 991 (0) | 4 of 678 (2) | 4 of 981 |
| 64 | 0 | 0 | 0 | 0 |

"Healed" seeds went wrong and were right again by the end: a later move rewrote the bad entry before anything looked. No black-box check can ever see those.

### Hidden stale writes, later

sherotree asked, in the comments, for the case where other bookings cover everything a stale write changed, so nothing shows when it is made, and a later move lifts a covering booking. Two sometimes-properties now count it from the reference alone: `stale_write_hidden` when the write is made, and `hidden_stale_write_uncovered` when a covering booking moves away while the write would still be in place. The smallest case:

    reserve A 0 600 660
    reserve B 0 660 700
    move A 600 700        # rejected; a stale write files A at 600-700, which B already covers
    move B 800 840        # B leaves, and 660-700 still looks busy

At 1000 seeds × 64 operations: 5782 rejected moves, 5655 with an observable stale write, 127 hidden, and 38 of those 127 uncovered later in the same seed. The rest were rewritten by a real move of the same booking or still covered when the run ended. A test checks the property against the store that really makes stale writes: at every step where it fires, a one-tick probe finds a difference.

## Limits

The sweep only probes endpoints taken from the reference and the operation. The audit shows three ways that leaves it behind a one-tick probe: endpoints the run never used, the edge past the outermost endpoint, and an older stale entry whose endpoints have left the ledger. In these runs each was caught later, not missed, but the audit is the check that does not rely on the guess. Edge probes remove the second; the other two remain. "Introduced" in `latency` trusts each store's report of its own state, which a store written by an agent would not have to give. There are six planted bugs in one process here, plus `kept-duration` in the audit; concurrency is covered separately in [RACES.md](RACES.md). Results describe this simulator, not agents.
