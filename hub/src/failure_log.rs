//! Rate-limited logging for persistent repeating errors.

use std::fmt::{Debug, Display};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};

pub const REMINDER: Duration = Duration::from_secs(3600);
pub const SETTLED: Duration = Duration::from_secs(60);

struct Streak {
    started_at: Instant,
    latest_at: Instant,
    count: u64,
    last_alert: Option<(String, Instant)>,
}

pub struct Recurring {
    label: &'static str,
    state: Mutex<Option<Streak>>,
}

impl Recurring {
    pub const fn new(label: &'static str) -> Self {
        Self {
            label,
            state: Mutex::new(None),
        }
    }

    pub fn failed(&self, category: impl Debug, err: impl Display) -> bool {
        let now = Instant::now();
        let tag = format!("{category:?}");
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let streak = guard.get_or_insert(Streak {
            started_at: now,
            latest_at: now,
            count: 0,
            last_alert: None,
        });
        streak.count += 1;
        streak.latest_at = now;

        let suppressed = streak
            .last_alert
            .as_ref()
            .is_some_and(|(prev_tag, prev_ts)| *prev_tag == tag && prev_ts.elapsed() < REMINDER);
        if suppressed {
            debug!("{} failed: {err:#}", self.label);
            return false;
        }

        warn!(
            "{} failed ({} in a row over {} s): {err:#}; repeats are logged at debug, with a warning each hour",
            self.label,
            streak.count,
            streak.started_at.elapsed().as_secs()
        );
        streak.last_alert = Some((tag, now));
        true
    }

    pub fn succeeded(&self) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(done) = guard.take_if(|s| s.latest_at.elapsed() >= SETTLED) else {
            return false;
        };
        info!(
            "{} succeeded again, after {} failures over {} s",
            self.label,
            done.count,
            done.latest_at.duration_since(done.started_at).as_secs()
        );
        true
    }

    #[cfg(test)]
    pub fn failures(&self) -> u64 {
        self.state
            .lock()
            .unwrap()
            .as_ref()
            .map_or(0, |s| s.count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rewind(tracker: &Recurring, delta: Duration) {
        let mut guard = tracker.state.lock().unwrap();
        let streak = guard.as_mut().unwrap();
        streak.latest_at -= delta;
        if let Some((_, ts)) = &mut streak.last_alert {
            *ts -= delta;
        }
    }

    #[test]
    fn warns_on_first_category_change_and_hourly() {
        let tracker = Recurring::new("probe-test");
        assert!(tracker.failed(1, "initial"));
        assert!(!tracker.failed(1, "repeat"));
        assert!(tracker.failed(2, "new-category"));
        assert!(!tracker.failed(2, "repeat-2"));
        rewind(&tracker, REMINDER);
        assert!(tracker.failed(2, "hourly-reminder"));
        assert_eq!(tracker.failures(), 5);
    }

    #[test]
    fn clears_streak_only_after_settled_window() {
        let tracker = Recurring::new("probe-test");
        assert!(!tracker.succeeded());
        assert!(tracker.failed(1, "err"));
        assert!(!tracker.succeeded());
        assert!(!tracker.failed(1, "err2"));
        rewind(&tracker, SETTLED);
        assert!(tracker.succeeded());
        assert!(!tracker.succeeded());
        assert_eq!(tracker.failures(), 0);
        assert!(tracker.failed(1, "fresh-run"));
    }
}
