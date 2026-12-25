//! Quota windows as the UI, the tray, and the alerts see them.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

/// Before this much of a window has passed, a pace says more about the first
/// few requests than about the rest of the window.
const MIN_ELAPSED_PERCENT: f64 = 3.0;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageRow {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub percent_left: Option<f64>,
    #[serde(default)]
    pub window_minutes: Option<f64>,
    #[serde(default)]
    pub resets_at: Option<DateTime<Utc>>,
    /// Amounts behind the percentage, such as `$3.20 of $50.00`.
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub pace: Option<Pace>,
}

/// Usage compared with spending the window evenly, at the time of measurement.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pace {
    pub expected_used_percent: f64,
    /// When the window runs out if usage goes on like this. `None` means it
    /// lasts until the reset.
    pub runs_out_at: Option<DateTime<Utc>>,
}

/// Resets the provider lets the user trigger early.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedResets {
    pub available: u32,
    /// When the first of them expires.
    pub next_expiry: Option<DateTime<Utc>>,
}

impl UsageRow {
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        used_percent: f64,
        window_minutes: Option<f64>,
        resets_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Self {
        let used_percent = clamp_percent(used_percent);
        Self {
            id: id.into(),
            title: title.into(),
            percent_left: Some(100.0 - used_percent),
            window_minutes,
            resets_at,
            detail: None,
            pace: pace(used_percent, window_minutes, resets_at, now),
        }
    }

    pub fn with_detail(mut self, detail: Option<String>) -> Self {
        self.detail = detail;
        self
    }

    pub fn is_exhausted(&self) -> bool {
        self.percent_left.is_some_and(|percent| percent <= 0.0)
    }

    /// Whether the window limits everything, not just one model or feature.
    pub fn is_general(&self) -> bool {
        matches!(self.id.as_str(), "session" | "weekly" | "monthly")
    }
}

pub fn clamp_percent(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

pub fn pace(
    used_percent: f64,
    window_minutes: Option<f64>,
    resets_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<Pace> {
    let window = window_minutes.filter(|minutes| *minutes > 0.0)? * 60.0;
    let resets_at = resets_at?;
    let remaining = (resets_at - now).num_seconds() as f64;
    if remaining <= 0.0 || remaining > window || used_percent >= 100.0 {
        return None;
    }
    let elapsed = window - remaining;
    let expected_used_percent = elapsed / window * 100.0;
    if expected_used_percent < MIN_ELAPSED_PERCENT {
        return None;
    }
    let seconds_left = if used_percent > 0.0 {
        (100.0 - used_percent) * elapsed / used_percent
    } else {
        f64::INFINITY
    };
    Some(Pace {
        expected_used_percent,
        runs_out_at: (seconds_left < remaining)
            .then(|| now + Duration::seconds(seconds_left as i64)),
    })
}

/// The window that stops the user first: one that is used up, else the one
/// projected to run out first, else the fullest.
pub fn headline(rows: &[UsageRow]) -> Option<&UsageRow> {
    let general = rows
        .iter()
        .filter(|row| row.is_general() && row.percent_left.is_some())
        .collect::<Vec<_>>();
    general
        .iter()
        .filter(|row| row.is_exhausted())
        .max_by_key(|row| row.resets_at)
        .or_else(|| {
            general
                .iter()
                .filter(|row| row.pace.is_some_and(|pace| pace.runs_out_at.is_some()))
                .min_by_key(|row| row.pace.and_then(|pace| pace.runs_out_at))
        })
        .copied()
        .or_else(|| tightest(general.iter().copied()))
        .or_else(|| tightest(rows.iter()))
}

fn tightest<'a>(rows: impl Iterator<Item = &'a UsageRow>) -> Option<&'a UsageRow> {
    rows.filter_map(|row| Some((row.percent_left?, row)))
        .min_by(|(a, _), (b, _)| a.total_cmp(b))
        .map(|(_, row)| row)
}

/// `in 2d 4h`, `in 45m`, `now`.
pub fn countdown(until: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = (until - now).num_seconds();
    if seconds <= 0 {
        return "now".to_string();
    }
    let minutes = (seconds + 59) / 60;
    let (days, hours, minutes) = (minutes / 1440, minutes / 60 % 24, minutes % 60);
    match (days, hours, minutes) {
        (0, 0, minutes) => format!("in {minutes}m"),
        (0, hours, 0) => format!("in {hours}h"),
        (0, hours, minutes) => format!("in {hours}h {minutes}m"),
        (days, 0, _) => format!("in {days}d"),
        (days, hours, _) => format!("in {days}d {hours}h"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        "2026-12-25T12:00:00Z".parse().unwrap()
    }

    fn row(id: &str, used: f64, hours_left: i64, window_hours: f64) -> UsageRow {
        UsageRow::new(
            id,
            id,
            used,
            Some(window_hours * 60.0),
            Some(now() + Duration::hours(hours_left)),
            now(),
        )
    }

    #[test]
    fn projects_when_a_window_runs_out() {
        // 80% used after half of a 10-hour window: 20% lasts 1h15m.
        let pace = row("session", 80.0, 5, 10.0).pace.unwrap();
        assert_eq!(pace.expected_used_percent, 50.0);
        assert_eq!(pace.runs_out_at, Some(now() + Duration::minutes(75)));
        // 50% used after half of it lasts exactly until the reset.
        assert_eq!(
            row("session", 50.0, 5, 10.0).pace.unwrap().runs_out_at,
            None
        );
        assert_eq!(row("session", 0.0, 5, 10.0).pace.unwrap().runs_out_at, None);
    }

    #[test]
    fn has_no_pace_without_enough_information() {
        assert_eq!(
            pace(50.0, None, Some(now() + Duration::hours(1)), now()),
            None
        );
        assert_eq!(pace(50.0, Some(300.0), None, now()), None);
        // Expired, just started, longer than the window, and used up.
        assert_eq!(row("session", 50.0, 0, 10.0).pace, None);
        assert_eq!(row("weekly", 1.0, 167, 168.0).pace, None);
        assert_eq!(row("session", 50.0, 11, 10.0).pace, None);
        assert_eq!(row("session", 100.0, 5, 10.0).pace, None);
    }

    #[test]
    fn headline_is_the_window_that_stops_the_user_first() {
        let headline_id = |rows: &[UsageRow]| headline(rows).map(|row| row.id.clone());
        // The session is fuller, but only the week runs out before its reset.
        let session = row("session", 85.0, 1, 10.0);
        let week = row("weekly", 60.0, 100, 168.0);
        assert_eq!(
            headline_id(&[session.clone(), week.clone()]).unwrap(),
            "weekly"
        );
        let calm_week = row("weekly", 20.0, 100, 168.0);
        assert_eq!(headline_id(&[session, calm_week]).unwrap(), "session");
        let used_up = row("weekly", 100.0, 100, 168.0);
        assert_eq!(
            headline_id(&[row("session", 100.0, 1, 5.0), used_up]).unwrap(),
            "weekly"
        );
        // One model's limit does not stand for the account.
        let model = row("claude-weekly-scoped-opus", 99.0, 100, 168.0);
        assert_eq!(headline_id(&[model.clone(), week]).unwrap(), "weekly");
        assert_eq!(headline_id(&[model]).unwrap(), "claude-weekly-scoped-opus");
        assert_eq!(headline_id(&[]), None);
    }

    #[test]
    fn countdowns_round_up_to_the_minute() {
        let after = |seconds| countdown(now() + Duration::seconds(seconds), now());
        assert_eq!(after(0), "now");
        assert_eq!(after(1), "in 1m");
        assert_eq!(after(3_600), "in 1h");
        assert_eq!(after(7_441), "in 2h 5m");
        assert_eq!(after(2 * 86_400), "in 2d");
        assert_eq!(after(2 * 86_400 + 4 * 3_600 + 60), "in 2d 4h");
    }
}
