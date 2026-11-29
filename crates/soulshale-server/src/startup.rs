//! The startup profile: how long each step of [`ServerBuilder::start`](crate::ServerBuilder)
//! took, logged at debug level once the server is up (`SOULSHALE_LOG=debug`).

use std::time::{Duration, Instant};

/// The steps of one start, each with the time since the step before.
pub(crate) struct StartupPhases {
    last: Instant,
    laps: Vec<(&'static str, Duration)>,
}

impl StartupPhases {
    pub(crate) fn new() -> StartupPhases {
        StartupPhases {
            last: Instant::now(),
            laps: Vec::with_capacity(32),
        }
    }

    /// Ends the step `name`.
    pub(crate) fn lap(&mut self, name: &'static str) {
        let now = Instant::now();
        self.laps.push((name, now - self.last));
        self.last = now;
    }

    /// Logs every step that took at least a millisecond.
    pub(crate) fn log(&self) {
        if !log::log_enabled!(log::Level::Debug) {
            return;
        }
        let mut line = String::from("Startup phases (ms):");
        for (name, took) in &self.laps {
            let ms = took.as_secs_f64() * 1000.0;
            if ms >= 1.0 {
                line.push_str(&format!(" {name} {ms:.0},"));
            }
        }
        line.pop();
        log::debug!("{line}");
    }
}
