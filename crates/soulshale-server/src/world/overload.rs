//! The overload regulator of a world (`performance.overload`): while the smoothed world tick
//! is slower than `tick-millis`, the world sheds load one level at a time (rarer natural spawn
//! rounds, no wake-ups of inactive mobs, a smaller path finding budget, a shorter simulation
//! distance) and gives the levels back in reverse order once ticks are fast again.
//!
//! Each world has its own regulator (no shared state, tile-ready); without overload it costs
//! one comparison per tick.

use vanillite_config::OverloadRules;

/// One level of the regulator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Natural spawn rounds `n` times rarer.
    SpawnInterval(u16),
    /// No wake-ups of inactive mobs.
    PauseWakeUps,
    /// The path finding budget divided by `n`.
    PathBudget(u16),
    /// The simulation distance lowered to `n` chunks.
    SimulationDistance(u8),
}

/// What the levels in force change; the default changes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Relief {
    /// Factor on the natural spawn intervals.
    pub(crate) spawn_interval_scale: u16,
    /// Inactive mobs are not woken up.
    pub(crate) pause_wake_ups: bool,
    /// Divisor of the path finding budget.
    pub(crate) path_budget_divisor: u16,
    /// The simulation distance in chunks; `None` keeps the world's own.
    pub(crate) simulation_distance: Option<u8>,
}

impl Default for Relief {
    fn default() -> Self {
        Relief {
            spawn_interval_scale: 1,
            pause_wake_ups: false,
            path_budget_divisor: 1,
            simulation_distance: None,
        }
    }
}

/// A level change of [`Regulator::update`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LevelChange {
    pub(crate) from: usize,
    pub(crate) to: usize,
    /// The smoothed world tick time in milliseconds.
    pub(crate) millis: f64,
    pub(crate) relief: Relief,
}

/// The regulator of one world.
#[derive(Debug, Default)]
pub(crate) struct Regulator {
    /// Levels in force.
    level: usize,
    /// Ticks since the level last changed.
    since_change: u32,
}

impl Regulator {
    /// The levels in their order for `rules`, with the world's own simulation distance and
    /// whether its path finding budget is limited.
    fn steps(rules: &OverloadRules, simulation_distance: u8, paths_limited: bool) -> Vec<Step> {
        let mut steps = Vec::new();
        if rules.spawn_interval_scale > 1 {
            steps.push(Step::SpawnInterval(rules.spawn_interval_scale));
        }
        if rules.pause_wake_ups {
            steps.push(Step::PauseWakeUps);
        }
        if rules.path_budget_divisor > 1 && paths_limited {
            steps.push(Step::PathBudget(rules.path_budget_divisor));
        }
        if let Some(min) = rules.min_simulation_distance.get() {
            steps.extend(
                (min..simulation_distance)
                    .rev()
                    .map(Step::SimulationDistance),
            );
        }
        steps
    }

    /// Takes this tick's smoothed world tick time: `Some` when the level changed. Cheap while
    /// `millis` stays between the recovery and the overload threshold.
    pub(crate) fn update(
        &mut self,
        millis: f64,
        rules: &OverloadRules,
        simulation_distance: u8,
        paths_limited: bool,
    ) -> Option<LevelChange> {
        self.since_change = self.since_change.saturating_add(1);
        let Some(limit) = rules.tick_millis.get() else {
            return self.set(0, millis, rules, simulation_distance, paths_limited);
        };
        let limit = f64::from(limit);
        let step_ticks = u32::from(rules.step_seconds.max(1)) * 20;
        if millis > limit {
            if self.since_change < step_ticks {
                return None;
            }
            let max = Self::steps(rules, simulation_distance, paths_limited).len();
            return self.set(
                (self.level + 1).min(max),
                millis,
                rules,
                simulation_distance,
                paths_limited,
            );
        }
        if self.level > 0
            && millis < limit * f64::from(rules.recover_percent) / 100.0
            && self.since_change >= step_ticks * 2
        {
            return self.set(
                self.level - 1,
                millis,
                rules,
                simulation_distance,
                paths_limited,
            );
        }
        None
    }

    fn set(
        &mut self,
        level: usize,
        millis: f64,
        rules: &OverloadRules,
        simulation_distance: u8,
        paths_limited: bool,
    ) -> Option<LevelChange> {
        if level == self.level {
            return None;
        }
        let from = self.level;
        self.level = level;
        self.since_change = 0;
        let mut relief = Relief::default();
        for step in Self::steps(rules, simulation_distance, paths_limited)
            .into_iter()
            .take(level)
        {
            match step {
                Step::SpawnInterval(n) => relief.spawn_interval_scale = n,
                Step::PauseWakeUps => relief.pause_wake_ups = true,
                Step::PathBudget(n) => relief.path_budget_divisor = n,
                Step::SimulationDistance(n) => relief.simulation_distance = Some(n),
            }
        }
        Some(LevelChange {
            from,
            to: level,
            millis,
            relief,
        })
    }

    /// The text of a level change for the log.
    pub(crate) fn describe(relief: &Relief) -> String {
        let mut parts = Vec::new();
        if relief.spawn_interval_scale > 1 {
            parts.push(format!(
                "natural spawning {}x rarer",
                relief.spawn_interval_scale
            ));
        }
        if relief.pause_wake_ups {
            parts.push("no wake-ups of inactive mobs".to_owned());
        }
        if relief.path_budget_divisor > 1 {
            parts.push(format!(
                "path finding budget /{}",
                relief.path_budget_divisor
            ));
        }
        if let Some(d) = relief.simulation_distance {
            parts.push(format!("simulation distance {d}"));
        }
        if parts.is_empty() {
            "no load shed".to_owned()
        } else {
            parts.join(", ")
        }
    }
}

/// The view distance under memory pressure (`performance.overload.memory-percent`): while
/// the server's resident memory is above that share of the memory limit, the view distance
/// goes down one chunk per `step-seconds` to `min-view-distance`; below the share minus 10 it
/// comes back one chunk per two `step-seconds`. Reads the memory once a second, only when on
/// and with a memory limit.
#[derive(Debug, Default)]
pub(crate) struct MemoryRelief {
    /// Chunks the view distance is lowered by.
    lowered: u8,
    /// Ticks since the last change.
    since_change: u32,
}

impl MemoryRelief {
    /// Takes one tick: `Some` with the view distance to use when it changes. `view_distance`
    /// is the world's own, `limit` the memory limit in bytes, `rss` reads the resident memory.
    pub(crate) fn update(
        &mut self,
        tick: u64,
        rules: &OverloadRules,
        limit: Option<u64>,
        view_distance: u8,
        rss: impl FnOnce() -> Option<u64>,
    ) -> Option<u8> {
        self.since_change = self.since_change.saturating_add(1);
        let (Some(percent), Some(limit)) = (rules.memory_percent.get(), limit) else {
            // Switched off: the whole view distance at once.
            return (std::mem::take(&mut self.lowered) > 0).then_some(view_distance);
        };
        if !tick.is_multiple_of(20) {
            return None;
        }
        let rss = rss()?;
        let step = u32::from(rules.step_seconds.max(1)) * 20;
        let most = view_distance.saturating_sub(rules.min_view_distance);
        let high = limit / 100 * u64::from(percent);
        let low = limit / 100 * u64::from(percent.saturating_sub(10));
        let lowered = if rss > high && self.lowered < most && self.since_change >= step {
            self.lowered + 1
        } else if rss < low && self.lowered > 0 && self.since_change >= step * 2 {
            self.lowered - 1
        } else {
            return None;
        };
        self.lowered = lowered.min(most);
        self.since_change = 0;
        Some(view_distance - self.lowered)
    }
}

#[cfg(test)]
mod tests {
    use vanillite_config::{Profile, RuleSet, WorldRules};

    use super::*;

    /// Steps up one level per `step-seconds` under overload, back down with hysteresis.
    #[test]
    fn steps_up_under_overload_and_back_with_hysteresis() {
        let rules = WorldRules::for_profile(Profile::Performance).overload;
        let mut r = Regulator::default();
        let step = u32::from(rules.step_seconds) * 20;
        let mut changes = Vec::new();
        for _ in 0..step * 8 {
            if let Some(c) = r.update(80.0, &rules, 8, true) {
                changes.push(c);
            }
        }
        // Spawning, wake-ups, paths, then simulation distance 7, 6, 5.
        assert_eq!(changes.len(), 6);
        assert_eq!(changes[0].relief.spawn_interval_scale, 4);
        let last = changes.last().unwrap().relief;
        assert!(last.pause_wake_ups);
        assert_eq!(last.path_budget_divisor, 2);
        assert_eq!(last.simulation_distance, Some(5));
        // Between the thresholds nothing changes.
        for _ in 0..step * 4 {
            assert_eq!(r.update(40.0, &rules, 8, true), None);
        }
        let mut level = 6;
        for _ in 0..step * 20 {
            if let Some(c) = r.update(10.0, &rules, 8, true) {
                assert_eq!(c.to, level - 1);
                level = c.to;
            }
        }
        assert_eq!(level, 0);
        // Off in the vanilla profile.
        let vanilla = WorldRules::for_profile(Profile::Vanilla).overload;
        assert!(vanilla.tick_millis.get().is_none());
        assert_eq!(r.update(500.0, &vanilla, 8, true), None);
    }
}
