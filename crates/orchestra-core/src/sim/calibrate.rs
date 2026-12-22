//! A simulated world with the numbers of real runs: `orchestra --json stats`
//! replaces the keys of a [`Behavior`] it can support. RFC 0003 §7.1 states
//! the estimators and what the counters cannot tell apart.

use super::Behavior;
use crate::config::Config;
use crate::model::{Phase, Tally, Tier, Ts};
use serde::Deserialize;
use std::collections::BTreeMap;

/// Below this many samples a key keeps its value: the standard error of a
/// rate is then above 11 points.
pub const MIN_SAMPLES: u64 = 20;

/// The part of the JSON of `orchestra stats` that the simulator uses.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Stats {
    pub phases: BTreeMap<Phase, Ts>,
    pub profiles: BTreeMap<String, Tally>,
    /// Part of `Enqueued` that is not the merge queue's time. `None` in
    /// statistics written before the field existed.
    #[serde(default)]
    pub handover_secs: Option<Ts>,
}

/// What became of one group of behavior keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub keys: &'static [&'static str],
    pub taken: bool,
    /// The new values and their source, or why the old ones stay.
    pub note: String,
}

#[derive(Clone, Debug)]
pub struct Calibration {
    pub behavior: Behavior,
    pub findings: Vec<Finding>,
}

/// Counters summed by what the profiles did.
#[derive(Default)]
struct Totals {
    worker: Tally,
    reviewer: Tally,
    /// A review profile of the policy that also has worker outcomes.
    mixed: Option<String>,
}

/// Profiles the routing of the policy can give work to.
fn routed(cfg: &Config) -> Vec<&str> {
    let rules = cfg.routing.rules.iter().map(|r| r.profile.as_str());
    let mut names: Vec<&str> = std::iter::once(cfg.routing.default.as_str()).chain(rules).collect();
    let mut i = 0;
    while i < names.len() {
        if let Some(next) = cfg.profile(names[i]).and_then(|p| p.escalate_to.as_deref())
            && !names.contains(&next)
        {
            names.push(next);
        }
        i += 1;
    }
    names
}

fn totals(stats: &Stats, cfg: &Config) -> Totals {
    let mut t = Totals::default();
    let routed = routed(cfg);
    for (name, p) in &stats.profiles {
        let reviews = [Tier::S, Tier::M, Tier::L].into_iter().any(|tier| cfg.review.profile(tier) == Some(name));
        let outcomes = p.returned + p.rejected + p.landed > 0;
        if reviews && outcomes {
            t.mixed = Some(name.clone());
        }
        // Only workers get returns, rejections and landings, so merge
        // attempts and losses never depend on the split. Without them the
        // simulated policy may differ from the one that ran: a profile worked
        // only if the routing can give it work.
        let group = if !outcomes && (reviews || !routed.contains(&name.as_str())) { &mut t.reviewer } else { &mut t.worker };
        group.sessions += p.sessions;
        group.lost += p.lost;
        group.returned += p.returned;
        group.rejected += p.rejected;
        group.landed += p.landed;
    }
    t
}

fn enough(samples: u64, what: &str) -> Result<u64, String> {
    if samples < MIN_SAMPLES { Err(format!("{samples} {what}, {MIN_SAMPLES} needed")) } else { Ok(samples) }
}

/// Mean length of a stay in `phase`, rounded, without the `handover` seconds
/// of the phase that were spent waiting to hand over.
fn mean(stats: &Stats, phase: Phase, handover: Ts, stays: u64, what: &str) -> Result<u64, String> {
    let stays = enough(stays, what)?;
    match stats.phases.get(&phase) {
        Some(&secs) if secs > handover => Ok((secs - handover + stays / 2) / stays),
        Some(&secs) if secs > 0 => Err(format!("nothing left of {secs} s in {phase:?} after {handover} s of hand-over")),
        _ => Err(format!("no time recorded in {phase:?}")),
    }
}

/// `hits` of `samples` in permille, rounded.
fn permille(hits: u32, samples: u64, what: &str) -> Result<u32, String> {
    let samples = enough(samples, what)?;
    Ok(((u64::from(hits) * 1000 + samples / 2) / samples).min(1000) as u32)
}

/// Start from `base` and replace what `stats` supports. `cfg` is the
/// simulated policy: its review table says which profiles review.
pub fn calibrate(stats: &Stats, cfg: &Config, base: &Behavior) -> Calibration {
    let Totals { worker, reviewer, mixed } = totals(stats, cfg);
    let split = || match &mixed {
        Some(name) => Err(format!("profile {name} both works and reviews")),
        None if reviewer.sessions == 0 && stats.phases.get(&Phase::InReview).is_some_and(|secs| *secs > 0) => {
            Err("InReview time recorded but no profile can be told to be a reviewer".to_string())
        }
        None => Ok(()),
    };
    // Every session is a stay, and so is every delivery to a session that was
    // reused: both counts are lower bounds.
    let work_stays = u64::from(worker.sessions).max([worker.landed, worker.returned, worker.rejected, worker.lost].into_iter().map(u64::from).sum());
    let reviews = u64::from(reviewer.sessions);
    let verdicts = u64::from(reviewer.sessions.saturating_sub(reviewer.lost));
    let attempts = u64::from(worker.landed) + u64::from(worker.rejected);

    let mut b = base.clone();
    let mut findings = Vec::new();
    let mut put = |keys: &'static [&'static str], result: Result<String, String>| {
        let taken = result.is_ok();
        findings.push(Finding { keys, taken, note: result.unwrap_or_else(|why| why) });
    };

    put(
        &["work_secs", "work_jitter_secs", "rework_secs"],
        split().and_then(|()| mean(stats, Phase::Running, 0, work_stays, "work stays")).map(|m| {
            // The spread of the scenario stays, centred on the measured mean.
            b.work_jitter_secs = b.work_jitter_secs.min(2 * m);
            b.work_secs = m - b.work_jitter_secs / 2;
            b.rework_secs = m;
            format!("work_secs = {}, work_jitter_secs = {}, rework_secs = {m}: mean {m} s of {work_stays} work stays", b.work_secs, b.work_jitter_secs)
        }),
    );
    put(
        &["review_secs"],
        split().and_then(|()| mean(stats, Phase::InReview, 0, reviews, "reviews")).map(|m| {
            b.review_secs = m;
            format!("review_secs = {m}: mean of {reviews} reviews")
        }),
    );
    put(
        &["queue_secs"],
        mean(stats, Phase::Enqueued, stats.handover_secs.unwrap_or(0), attempts, "merge attempts").map(|m| {
            b.queue_secs = m;
            let handover = match stats.handover_secs {
                Some(secs) => format!("without {secs} s of hand-over"),
                None => "merges by hand may be included: the statistics have no handover_secs".into(),
            };
            format!("queue_secs = {m}: mean of {attempts} merge attempts, {handover}")
        }),
    );
    let lost = worker.lost + reviewer.lost;
    let stays = work_stays + reviews;
    put(
        &["p_exit", "p_stall", "p_effect_fail", "p_rate_limit"],
        permille(lost, stays, "stays").map(|p| {
            (b.p_exit, b.p_stall, b.p_effect_fail, b.p_rate_limit) = (p, 0, 0, 0);
            format!("p_exit = {p} ({lost} lost of {stays} stays), p_stall = p_effect_fail = p_rate_limit = 0: one counter for every loss")
        }),
    );
    put(
        &["p_return"],
        split().and_then(|()| permille(worker.returned, verdicts, "verdicts")).map(|p| {
            b.p_return = p;
            format!("p_return = {p}: {} returns of {verdicts} verdicts", worker.returned)
        }),
    );
    put(
        &["p_checks", "p_conflict"],
        permille(worker.rejected, attempts, "merge attempts").map(|p| {
            (b.p_checks, b.p_conflict) = (p, 0);
            format!("p_checks = {p} ({} rejected of {attempts} merge attempts), p_conflict = 0: one counter for both", worker.rejected)
        }),
    );
    Calibration { behavior: b, findings }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::presets;

    fn tally(sessions: u32, lost: u32, returned: u32, rejected: u32, landed: u32) -> Tally {
        Tally { sessions, lost, returned, rejected, landed, cents: 0 }
    }

    fn cfg() -> Config {
        presets::config(2, 4, 1, &[Tier::M])
    }

    fn stats(phases: &[(Phase, Ts)], profiles: &[(&str, Tally)]) -> Stats {
        Stats { phases: phases.iter().copied().collect(), profiles: profiles.iter().map(|(n, t)| (n.to_string(), t.clone())).collect(), handover_secs: None }
    }

    fn taken(c: &Calibration) -> Vec<&'static str> {
        c.findings.iter().filter(|f| f.taken).map(|f| f.keys[0]).collect()
    }

    #[test]
    fn enough_samples_replace_the_supported_keys() {
        // Work stays: max(40 sessions, 30 + 6 + 10 + 4) = 50.
        let s = stats(
            &[(Phase::Running, 100_000), (Phase::InReview, 12_000), (Phase::Enqueued, 8_000)],
            &[("w", tally(40, 4, 6, 10, 30)), ("r", tally(30, 5, 0, 0, 0))],
        );
        let base = Behavior { work_jitter_secs: 1000, p_stall: 70, p_conflict: 90, p_ask: 100, ..Behavior::default() };
        let c = calibrate(&s, &cfg(), &base);
        let want = Behavior {
            work_secs: 1500,
            work_jitter_secs: 1000,
            rework_secs: 2000,
            review_secs: 400,
            queue_secs: 200,
            p_exit: 113, // 9 of 50 + 30
            p_return: 240,
            p_checks: 250,
            p_stall: 0,
            p_conflict: 0,
            ..base
        };
        assert_eq!(c.behavior, want);
        assert!(c.findings.iter().all(|f| f.taken), "{:?}", c.findings);
    }

    /// The `queue_secs` finding of 40 merge attempts with 8000 s in `Enqueued`.
    fn queue(handover_secs: Option<Ts>) -> (u64, Finding) {
        let s = Stats { handover_secs, ..stats(&[(Phase::Enqueued, 8_000)], &[("w", tally(40, 0, 0, 10, 30))]) };
        let c = calibrate(&s, &cfg(), &Behavior::default());
        let finding = c.findings.into_iter().find(|f| f.keys == ["queue_secs"]).unwrap();
        (c.behavior.queue_secs, finding)
    }

    #[test]
    fn hand_over_time_is_not_queue_time() {
        let (secs, f) = queue(Some(6_000));
        assert_eq!((secs, f.taken), (50, true));
        assert_eq!(f.note, "queue_secs = 50: mean of 40 merge attempts, without 6000 s of hand-over");
    }

    #[test]
    fn statistics_without_hand_over_time_say_what_may_be_included() {
        let old: Stats = serde_json::from_str(r#"{"phases":{},"profiles":{}}"#).unwrap();
        assert_eq!(old.handover_secs, None);
        let (secs, f) = queue(None);
        assert_eq!((secs, f.taken), (200, true));
        assert!(f.note.contains("merges by hand may be included"), "{}", f.note);
    }

    #[test]
    fn nothing_left_after_hand_over_keeps_queue_secs() {
        for handover in [8_000, 9_000] {
            let (secs, f) = queue(Some(handover));
            assert_eq!((secs, f.taken), (Behavior::default().queue_secs, false));
            assert_eq!(f.note, format!("nothing left of 8000 s in Enqueued after {handover} s of hand-over"));
        }
    }

    #[test]
    fn too_few_samples_keep_the_scenario() {
        let s = stats(
            &[(Phase::Running, 19_000), (Phase::Enqueued, 1_900)],
            &[("w", tally(19, 1, 2, 1, 15)), ("r", tally(0, 0, 0, 0, 0))],
        );
        let base = presets::chaos(1, 1).behavior;
        let c = calibrate(&s, &cfg(), &base);
        assert_eq!(c.behavior, base);
        assert_eq!(taken(&c), Vec::<&str>::new());
        assert_eq!(c.findings[0].note, "19 work stays, 20 needed");
    }

    #[test]
    fn each_key_needs_its_own_samples() {
        // Enough work and losses, too few reviews and merges.
        let s = stats(&[(Phase::Running, 50_000)], &[("w", tally(25, 5, 0, 0, 3))]);
        let c = calibrate(&s, &cfg(), &Behavior::default());
        assert_eq!(taken(&c), ["work_secs", "p_exit"]);
        assert_eq!((c.behavior.work_secs, c.behavior.p_exit, c.behavior.queue_secs), (2000, 200, 1200));
    }

    #[test]
    fn an_empty_project_changes_nothing() {
        let base = presets::chaos(1, 1).behavior;
        let c = calibrate(&Stats::default(), &cfg(), &base);
        assert_eq!(c.behavior, base);
        assert_eq!(c.findings.len(), 6);
        assert_eq!(taken(&c), Vec::<&str>::new());
    }

    #[test]
    fn profiles_unknown_to_the_policy_are_told_apart_by_their_counters() {
        let s = stats(&[(Phase::Running, 40_000), (Phase::InReview, 6_000)], &[("opus", tally(20, 0, 0, 0, 20)), ("codex", tally(20, 0, 0, 0, 0))]);
        let c = calibrate(&s, &cfg(), &Behavior::default());
        assert_eq!((c.behavior.work_secs, c.behavior.review_secs), (2000, 300));
    }

    #[test]
    fn a_declared_profile_outside_the_review_table_still_reviewed() {
        // What if nothing is reviewed: `r` is declared, but gets no work.
        let mut cfg = presets::config(2, 4, 1, &[]);
        cfg.profiles.push(crate::config::ProfileConfig { name: "w2".into(), pool: "work".into(), provider: "a".into(), escalate_to: None });
        cfg.profiles[0].escalate_to = Some("w2".into());
        let s = stats(
            &[(Phase::Running, 100_000), (Phase::InReview, 12_000)],
            &[("w", tally(40, 0, 0, 0, 30)), ("w2", tally(10, 10, 0, 0, 0)), ("r", tally(30, 0, 0, 0, 0))],
        );
        let c = calibrate(&s, &cfg, &Behavior::default());
        // `w2` is reached by `escalate_to`: its sessions are work.
        assert_eq!((c.behavior.rework_secs, c.behavior.review_secs, c.behavior.p_exit), (2000, 400, 125));
        assert!(taken(&c).contains(&"p_return"));
    }

    #[test]
    fn review_time_without_a_known_reviewer_keeps_the_split_keys() {
        // `opus` worked and reviewed under a policy that is not the simulated one.
        let s = stats(&[(Phase::Running, 90_000), (Phase::InReview, 9_000), (Phase::Enqueued, 8_000)], &[("opus", tally(70, 0, 5, 0, 40))]);
        let c = calibrate(&s, &cfg(), &Behavior::default());
        assert_eq!(taken(&c), ["queue_secs", "p_exit", "p_checks"]);
        for i in [0, 1, 4] {
            assert_eq!(c.findings[i].note, "InReview time recorded but no profile can be told to be a reviewer");
        }
    }

    #[test]
    fn a_profile_that_works_and_reviews_cannot_be_split() {
        let phases = [(Phase::Running, 90_000), (Phase::InReview, 9_000), (Phase::Enqueued, 120_000)];
        // Alone, and next to a pure worker: its merges count either way.
        let alone = [("r", tally(150, 6, 5, 20, 80))];
        let beside = [("w", tally(30, 2, 0, 5, 20)), ("r", tally(120, 4, 5, 15, 60))];
        for profiles in [&alone[..], &beside[..]] {
            let c = calibrate(&stats(&phases, profiles), &cfg(), &Behavior::default());
            assert_eq!(taken(&c), ["queue_secs", "p_exit", "p_checks"], "{profiles:?}");
            assert_eq!((c.behavior.queue_secs, c.behavior.p_checks, c.behavior.p_exit), (1200, 200, 40), "{profiles:?}");
            assert_eq!(c.findings[1].note, "profile r both works and reviews");
        }
    }
}
