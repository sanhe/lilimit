//! Decides when a change in quota is worth a notification.
//!
//! Each window alerts at most once per kind and reset cycle. The first reading
//! of a window only sets the starting point: turning lilimit on with 3% left
//! is not news to the user.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::quota::{countdown, UsageRow};

/// Remaining percentages that trigger a "running low" alert.
const LOW_THRESHOLDS: [f64; 2] = [20.0, 5.0];
/// Providers move reset times by a few minutes without resetting anything.
const RESET_TIME_TOLERANCE: Duration = Duration::minutes(15);
/// A pace alert needs at least half of the window to be used...
const PACE_MAX_LEFT: f64 = 50.0;
/// ...and this share of the window to be left without quota.
const PACE_MIN_GAP: f64 = 0.1;

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct AlertState {
    windows: HashMap<String, WindowState>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct WindowState {
    percent_left: f64,
    resets_at: Option<DateTime<Utc>>,
    /// The lowest threshold already announced, or passed before that.
    low_threshold: Option<f64>,
    pace_announced: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Alert {
    pub title: String,
    pub body: String,
}

impl AlertState {
    /// Compares a fresh reading with the previous one.
    pub fn update(&mut self, provider: &str, rows: &[UsageRow], now: DateTime<Utc>) -> Vec<Alert> {
        let mut alerts = Vec::new();
        // While the week is used up the session shows 0% as well, which would
        // only repeat the news.
        let is_week_exhausted = rows
            .iter()
            .any(|row| row.id == "weekly" && row.is_exhausted());
        let worth_watching =
            |row: &&UsageRow| row.is_general() && !(is_week_exhausted && row.id == "session");
        for row in rows.iter().filter(worth_watching) {
            let Some(percent_left) = row.percent_left else {
                continue;
            };
            let key = format!("{provider}/{}", row.id);
            let previous = self.windows.get(&key);
            let (state, alert) = evaluate(provider, row, percent_left, previous, now);
            alerts.extend(alert);
            self.windows.insert(key, state);
        }
        alerts
    }
}

fn evaluate(
    provider: &str,
    row: &UsageRow,
    percent_left: f64,
    previous: Option<&WindowState>,
    now: DateTime<Utc>,
) -> (WindowState, Option<Alert>) {
    let passed_threshold = LOW_THRESHOLDS
        .into_iter()
        .rfind(|threshold| percent_left <= *threshold);
    let needs_pace_alert = pace_gap_is_large(row, percent_left);
    let mut state = WindowState {
        percent_left,
        resets_at: row.resets_at,
        low_threshold: passed_threshold,
        pace_announced: needs_pace_alert,
    };
    let Some(previous) = previous else {
        return (state, None);
    };

    let window = format!("{provider} {}", row.title.to_lowercase());
    let left = format!("{}% left", percent_left.round());
    if has_reset(previous, row.resets_at, percent_left) {
        let was_low = previous.low_threshold.is_some();
        let alert = (was_low && passed_threshold.is_none()).then(|| Alert {
            title: format!("{window} limit has reset"),
            body: format!("{left}."),
        });
        return (state, alert);
    }

    let reset = row
        .resets_at
        .map(|resets_at| format!("Resets {}.", countdown(resets_at, now)));
    if percent_left <= 0.0 {
        let alert = (previous.percent_left > 0.0).then(|| Alert {
            title: format!("{window} limit reached"),
            body: reset.unwrap_or_else(|| "No quota left.".to_string()),
        });
        return (state, alert);
    }

    let is_lower = passed_threshold.is_some_and(|threshold| {
        previous
            .low_threshold
            .is_none_or(|announced| threshold < announced)
    });
    // Small corrections upwards must not announce the same threshold again.
    state.low_threshold = match (passed_threshold, previous.low_threshold) {
        (Some(passed), Some(announced)) => Some(passed.min(announced)),
        (passed, announced) => passed.or(announced),
    };
    if is_lower {
        state.pace_announced |= previous.pace_announced;
        let alert = Alert {
            title: format!("{window} limit: {left}"),
            body: reset.unwrap_or_else(|| "Running low.".to_string()),
        };
        return (state, Some(alert));
    }

    if needs_pace_alert && !previous.pace_announced {
        if let (Some(runs_out_at), Some(resets_at)) =
            (row.pace.and_then(|pace| pace.runs_out_at), row.resets_at)
        {
            let alert = Alert {
                title: format!("{window} limit may run out early"),
                body: format!(
                    "{left}. At this pace it runs out {}; it resets {}.",
                    countdown(runs_out_at, now),
                    countdown(resets_at, now)
                ),
            };
            return (state, Some(alert));
        }
    }
    // Armed again only once usage is back to a pace that lasts.
    let lasts = row.pace.is_some_and(|pace| pace.runs_out_at.is_none());
    state.pace_announced = needs_pace_alert || (previous.pace_announced && !lasts);
    (state, None)
}

fn pace_gap_is_large(row: &UsageRow, percent_left: f64) -> bool {
    let (Some(runs_out_at), Some(resets_at), Some(minutes)) = (
        row.pace.and_then(|pace| pace.runs_out_at),
        row.resets_at,
        row.window_minutes,
    ) else {
        return false;
    };
    let gap_minutes = (resets_at - runs_out_at).num_minutes() as f64;
    percent_left <= PACE_MAX_LEFT && gap_minutes >= minutes * PACE_MIN_GAP
}

fn has_reset(previous: &WindowState, resets_at: Option<DateTime<Utc>>, percent_left: f64) -> bool {
    let is_fuller = percent_left > previous.percent_left;
    let moved = match (previous.resets_at, resets_at) {
        (Some(before), Some(after)) => after - before > RESET_TIME_TOLERANCE,
        _ => false,
    };
    // A saved reset refills the window without waiting for its reset time.
    let was_refilled = percent_left - previous.percent_left >= 30.0;
    is_fuller && (moved || was_refilled)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Monitor {
        state: AlertState,
        now: DateTime<Utc>,
        resets_at: DateTime<Utc>,
    }

    impl Monitor {
        /// Three hours into a five-hour session.
        fn new() -> Self {
            let now = "2026-12-25T12:00:00Z".parse::<DateTime<Utc>>().unwrap();
            Self {
                state: AlertState::default(),
                now,
                resets_at: now + Duration::hours(2),
            }
        }

        fn reads(&mut self, percent_left: f64) -> Vec<String> {
            let row = UsageRow::new(
                "session",
                "Session",
                100.0 - percent_left,
                Some(300.0),
                Some(self.resets_at),
                self.now,
            );
            // Alerts have to survive a restart.
            let saved = serde_json::to_string(&self.state).unwrap();
            self.state = serde_json::from_str(&saved).unwrap();
            self.state
                .update("Codex", &[row], self.now)
                .into_iter()
                .map(|alert| format!("{} | {}", alert.title, alert.body))
                .collect()
        }
    }

    const NOTHING: [&str; 0] = [];

    #[test]
    fn the_first_reading_is_silent() {
        assert_eq!(Monitor::new().reads(3.0), NOTHING);
        assert_eq!(Monitor::new().reads(0.0), NOTHING);
    }

    #[test]
    fn announces_each_threshold_once() {
        let mut monitor = Monitor::new();
        assert_eq!(monitor.reads(60.0), NOTHING);
        assert_eq!(
            monitor.reads(20.0),
            ["Codex session limit: 20% left | Resets in 2h."]
        );
        assert_eq!(monitor.reads(21.0), NOTHING);
        assert_eq!(monitor.reads(19.0), NOTHING);
        assert_eq!(
            monitor.reads(4.6),
            ["Codex session limit: 5% left | Resets in 2h."]
        );
        assert_eq!(
            monitor.reads(0.0),
            ["Codex session limit reached | Resets in 2h."]
        );
        assert_eq!(monitor.reads(0.0), NOTHING);
    }

    #[test]
    fn announces_a_reset_only_after_running_low() {
        let mut monitor = Monitor::new();
        monitor.reads(60.0);
        monitor.reads(0.0);
        // A corrected reset time is not a reset.
        monitor.resets_at += Duration::minutes(5);
        assert_eq!(monitor.reads(0.0), NOTHING);
        monitor.now += Duration::hours(3);
        monitor.resets_at += Duration::hours(5);
        assert_eq!(
            monitor.reads(100.0),
            ["Codex session limit has reset | 100% left."]
        );

        monitor.reads(70.0);
        monitor.now += Duration::hours(5);
        monitor.resets_at += Duration::hours(5);
        assert_eq!(monitor.reads(100.0), NOTHING);
    }

    #[test]
    fn a_saved_reset_counts_as_a_reset() {
        let mut monitor = Monitor::new();
        monitor.reads(60.0);
        monitor.reads(4.0);
        assert_eq!(
            monitor.reads(100.0),
            ["Codex session limit has reset | 100% left."]
        );
    }

    #[test]
    fn warns_about_the_pace_once_until_it_recovers() {
        let mut monitor = Monitor::new();
        monitor.reads(60.0);
        // 70% used in three hours: the rest lasts 1h17m, the reset is in 2h.
        assert_eq!(
            monitor.reads(30.0),
            ["Codex session limit may run out early | \
              30% left. At this pace it runs out in 1h 18m; it resets in 2h."]
        );
        assert_eq!(monitor.reads(29.0), NOTHING);
        // Later the same usage lasts again, which arms the alert.
        monitor.now += Duration::minutes(100);
        assert_eq!(monitor.reads(28.0), NOTHING);
    }

    #[test]
    fn a_used_up_week_is_announced_once() {
        let mut monitor = Monitor::new();
        let mut rows = ["session", "weekly"]
            .map(|id| UsageRow::new(id, id, 50.0, None, Some(monitor.resets_at), monitor.now));
        monitor.state.update("Codex", &rows, monitor.now);
        for row in &mut rows {
            row.percent_left = Some(0.0);
        }
        let alerts = monitor.state.update("Codex", &rows, monitor.now);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].title, "Codex weekly limit reached");
    }

    #[test]
    fn ignores_windows_of_single_models() {
        let mut monitor = Monitor::new();
        let mut row = UsageRow::new("codex-spark", "Spark", 10.0, None, None, monitor.now);
        monitor.state.update("Codex", &[row.clone()], monitor.now);
        row.percent_left = Some(0.0);
        assert!(monitor
            .state
            .update("Codex", &[row], monitor.now)
            .is_empty());
    }
}
