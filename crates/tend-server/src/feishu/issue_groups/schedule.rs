use super::{COLD_BATCH_LIMIT, COLD_RECONCILE, HOT_RECONCILE, RECONCILE};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Tier {
    Hot,
    Warm,
    Cold,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hot_first_and_delayed_tiers_keep_their_deadlines_across_wakes() {
        let t = Instant::now();
        let mut schedule = TierSchedule::default();
        let ids = ["cold", "warm", "hot"];
        let sweep = |schedule: &mut TierSchedule, seconds| {
            let now = t + Duration::from_secs(seconds);
            let plan = schedule.sweep(
                now,
                [
                    ("cold", Tier::Cold),
                    ("warm", Tier::Warm),
                    ("hot", Tier::Hot),
                ],
            );
            for &index in &plan.due {
                schedule.complete(ids[index], now);
            }
            (schedule.wait(now, plan.has_hot), plan.due)
        };
        assert_eq!(sweep(&mut schedule, 0), (HOT_RECONCILE, vec![2, 1, 0]));
        assert_eq!(sweep(&mut schedule, 1), (HOT_RECONCILE, vec![2]));
        assert_eq!(sweep(&mut schedule, 5), (HOT_RECONCILE, vec![2]));
        assert_eq!(sweep(&mut schedule, 29), (HOT_RECONCILE, vec![2]));
        assert_eq!(sweep(&mut schedule, 30), (HOT_RECONCILE, vec![2, 1]));
        assert_eq!(sweep(&mut schedule, 179), (HOT_RECONCILE, vec![2, 1]));
        assert_eq!(sweep(&mut schedule, 180), (HOT_RECONCILE, vec![2, 0]));
    }

    #[test]
    fn cold_backlog_drains_in_fair_batches_of_two() {
        let t = Instant::now();
        let mut schedule = TierSchedule::default();
        let ids: Vec<_> = (0..100).map(|i| i.to_string()).collect();
        let sweep = |schedule: &mut TierSchedule, seconds| {
            let now = t + Duration::from_secs(seconds);
            let plan = schedule.sweep(now, ids.iter().map(|id| (id.as_str(), Tier::Cold)));
            for &index in &plan.due {
                schedule.complete(&ids[index], now);
            }
            (schedule.wait(now, plan.has_hot), plan.due)
        };
        // The cold backlog lasts beyond the first 180s cooldown. A retried
        // group must not jump ahead of any group still waiting for its first read.
        for batch in 0..50 {
            assert_eq!(
                sweep(&mut schedule, batch as u64 * 5),
                (HOT_RECONCILE, vec![batch * 2, batch * 2 + 1])
            );
        }
        assert_eq!(sweep(&mut schedule, 250), (HOT_RECONCILE, vec![0, 1]));
    }

    #[test]
    fn settlement_reopen_pruning_and_idle_wait() {
        let t = Instant::now();
        let mut schedule = TierSchedule::default();
        let sweep = |schedule: &mut TierSchedule, seconds, tier: Option<Tier>| {
            let now = t + Duration::from_secs(seconds);
            let plan = schedule.sweep(now, tier.map(|tier| ("issue", tier)));
            if !plan.due.is_empty() {
                schedule.complete("issue", now);
            }
            (schedule.wait(now, plan.has_hot), plan.due)
        };
        assert_eq!(
            sweep(&mut schedule, 0, Some(Tier::Hot)),
            (HOT_RECONCILE, vec![0])
        );
        assert_eq!(
            sweep(&mut schedule, 1, Some(Tier::Cold)),
            (RECONCILE, vec![0])
        );
        assert_eq!(
            sweep(&mut schedule, 2, Some(Tier::Cold)),
            (RECONCILE, vec![])
        );
        assert_eq!(
            sweep(&mut schedule, 180, Some(Tier::Cold)),
            (Duration::from_secs(1), vec![])
        );
        assert_eq!(
            sweep(&mut schedule, 180, Some(Tier::Hot)),
            (HOT_RECONCILE, vec![0])
        );
        assert!(schedule.delayed.is_empty());
        assert_eq!(
            sweep(&mut schedule, 181, Some(Tier::Cold)),
            (RECONCILE, vec![0])
        );
        assert_eq!(
            sweep(&mut schedule, 182, Some(Tier::Cold)),
            (RECONCILE, vec![])
        );
        assert_eq!(sweep(&mut schedule, 182, None), (RECONCILE, vec![]));
        assert!(schedule.delayed.is_empty());
        assert_eq!(
            sweep(&mut schedule, 183, Some(Tier::Warm)),
            (RECONCILE, vec![0])
        );
        assert_eq!(
            sweep(&mut schedule, 184, Some(Tier::Warm)),
            (Duration::from_secs(29), vec![])
        );
    }

    #[test]
    fn aborted_sweep_only_cools_completed_bindings() {
        let t = Instant::now();
        let entries = [
            ("warm", Tier::Warm),
            ("cold-a", Tier::Cold),
            ("cold-b", Tier::Cold),
        ];
        let mut schedule = TierSchedule::default();
        let plan = schedule.sweep(t, entries);
        assert_eq!(plan.due, [0, 1, 2]);
        // No identity or provider read succeeded, so all three are still due.
        assert_eq!(schedule.wait(t, plan.has_hot), HOT_RECONCILE);
        let t = t + HOT_RECONCILE;
        assert_eq!(schedule.sweep(t, entries).due, [0, 1, 2]);
        schedule.complete("warm", t);
        schedule.complete("cold-a", t);
        assert_eq!(schedule.wait(t, false), HOT_RECONCILE);
        assert_eq!(schedule.sweep(t + HOT_RECONCILE, entries).due, [2]);
    }

    #[test]
    fn failed_cold_read_retries_behind_other_due_groups() {
        let t = Instant::now();
        let entries = [
            ("failed", Tier::Cold),
            ("healthy", Tier::Cold),
            ("queued-a", Tier::Cold),
            ("queued-b", Tier::Cold),
        ];
        let mut schedule = TierSchedule::default();
        assert_eq!(schedule.sweep(t, entries).due, [0, 1]);
        schedule.retry("failed", t, HOT_RECONCILE);
        schedule.complete("healthy", t);
        let t = t + HOT_RECONCILE;
        assert_eq!(schedule.sweep(t, entries).due, [2, 3]);
        schedule.complete("queued-a", t);
        schedule.complete("queued-b", t);
        let t = t + HOT_RECONCILE;
        assert_eq!(schedule.sweep(t, entries).due, [0]);
        schedule.retry("failed", t, HOT_RECONCILE);
        assert_eq!(schedule.wait(t, false), HOT_RECONCILE);
        assert!(
            schedule
                .sweep(t + Duration::from_secs(4), entries)
                .due
                .is_empty()
        );
        assert_eq!(schedule.sweep(t + HOT_RECONCILE, entries).due, [0]);
    }

    #[test]
    fn warm_probe_retries_on_the_short_deadline_without_hot_bindings() {
        let t = Instant::now();
        let mut schedule = TierSchedule::default();
        let entries = [("navigation", Tier::Warm)];
        let attempt = schedule.sweep(t, entries);
        assert_eq!(attempt.due, [0]);
        assert!(!attempt.has_hot);
        schedule.retry("navigation", t, HOT_RECONCILE);
        assert_eq!(schedule.wait(t, attempt.has_hot), HOT_RECONCILE);
        assert!(
            schedule
                .sweep(t + Duration::from_secs(4), entries)
                .due
                .is_empty()
        );
        let t = t + HOT_RECONCILE;
        assert_eq!(schedule.sweep(t, entries).due, [0]);
        schedule.complete("navigation", t);
        assert_eq!(schedule.wait(t, false), RECONCILE);
        assert!(schedule.sweep(t + HOT_RECONCILE, entries).due.is_empty());
    }
}

#[derive(Default)]
pub(super) struct TierSchedule {
    delayed: HashMap<String, (Tier, Instant)>,
}

pub(super) struct Sweep {
    pub(super) due: Vec<usize>,
    pub(super) has_hot: bool,
}

impl TierSchedule {
    pub(super) fn sweep<'a>(
        &mut self,
        now: Instant,
        entries: impl IntoIterator<Item = (&'a str, Tier)>,
    ) -> Sweep {
        let mut tracked = HashSet::new();
        let mut hot = Vec::new();
        let mut warm = Vec::new();
        let mut cold = Vec::new();
        for (index, (id, tier)) in entries.into_iter().enumerate() {
            if tier == Tier::Hot {
                hot.push(index);
                continue;
            }
            tracked.insert(id);
            let entry = self.delayed.get_mut(id);
            let entry = match entry {
                Some(entry) => entry,
                None => self.delayed.entry(id.to_owned()).or_insert((tier, now)),
            };
            if entry.0 != tier {
                *entry = (tier, now);
            }
            if entry.1 <= now {
                match tier {
                    Tier::Warm => warm.push(index),
                    Tier::Cold => cold.push((entry.1, index)),
                    Tier::Hot => unreachable!(),
                }
            }
        }
        self.delayed.retain(|id, _| tracked.contains(id.as_str()));
        if cold.len() > COLD_BATCH_LIMIT {
            // Select only the first batch in linear time, then sort that batch.
            cold.select_nth_unstable(COLD_BATCH_LIMIT);
            cold.truncate(COLD_BATCH_LIMIT);
        }
        cold.sort_unstable();
        let has_hot = !hot.is_empty();
        hot.extend(warm);
        hot.extend(cold.into_iter().map(|(_, index)| index));
        Sweep { due: hot, has_hot }
    }

    pub(super) fn complete(&mut self, id: &str, now: Instant) {
        if let Some((tier, due)) = self.delayed.get_mut(id) {
            *due = now
                + match tier {
                    Tier::Warm => RECONCILE,
                    Tier::Cold => COLD_RECONCILE,
                    Tier::Hot => unreachable!(),
                };
        }
    }

    pub(super) fn retry(&mut self, id: &str, now: Instant, delay: Duration) {
        if let Some((_, due)) = self.delayed.get_mut(id) {
            *due = now + delay;
        }
    }

    pub(super) fn wait(&self, now: Instant, has_hot: bool) -> Duration {
        let next_due = self.delayed.values().map(|(_, due)| *due).min();
        if has_hot || next_due.is_some_and(|due| due <= now) {
            HOT_RECONCILE
        } else {
            next_due.map_or(RECONCILE, |due| (due - now).min(RECONCILE))
        }
    }
}
