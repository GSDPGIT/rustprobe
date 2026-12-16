//! Rate-limited logging for persistent repeating errors.

use std::{
    fmt::{Debug, Display},
    sync::Mutex,
    time::{Duration, Instant},
};

use crate::db::lock;
use tracing::{debug, info, warn};

const REMINDER: Duration = Duration::from_secs(3_600);
const SETTLED: Duration = Duration::from_secs(60);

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
        let mut state = lock(&self.state);
        let streak = state.get_or_insert(Streak {
            started_at: now,
            latest_at: now,
            count: 0,
            last_alert: None,
        });
        streak.count += 1;
        streak.latest_at = now;
        let label = self.label;
        match &streak.last_alert {
            Some((last, at)) if *last == tag && at.elapsed() < REMINDER => {
                debug!("{label} failed: {err:#}");
                false
            }
            _ => {
                let count = streak.count;
                let age = streak.started_at.elapsed().as_secs();
                warn!("{label} failed ({count} in a row over {age} s): {err:#}; repeats are logged at debug, with a warning each hour");
                streak.last_alert = Some((tag, now));
                true
            }
        }
    }

    pub(crate) fn succeeded(&self) -> bool {
        let completed = lock(&self.state).take_if(|s| s.latest_at.elapsed() >= SETTLED);
        if let Some(s) = &completed {
            let elapsed = s.latest_at.duration_since(s.started_at).as_secs();
            info!("{} succeeded again, after {} failures over {elapsed} s", self.label, s.count);
        }
        completed.is_some()
    }

}

scenarios! {
    shared {
        fn failures(tracker: &Recurring) -> u64 {
            lock(&tracker.state).as_ref().map_or(0, |s| s.count)
        }

        fn rewind(tracker: &Recurring, delta: Duration) {
            let mut guard = tracker.state.lock().unwrap();
            let streak = guard.as_mut().unwrap();
            streak.latest_at -= delta;
            if let Some((_, ts)) = &mut streak.last_alert {
                *ts -= delta;
            }
        }
    }

    @check(tracker = Recurring::new("probe-test")) {
        warns_on_first_category_change_and_hourly {
            assert!(tracker.failed(1, "initial"));
            assert!(!tracker.failed(1, "repeat"));
            assert!(tracker.failed(2, "new-category"));
            assert!(!tracker.failed(2, "repeat-2"));
            rewind(&tracker, REMINDER);
            assert!(tracker.failed(2, "hourly-reminder"));
            assert_eq!(failures(&tracker), 5);
        }

        clears_streak_only_after_settled_window {
            assert!(!tracker.succeeded());
            assert!(tracker.failed(1, "err"));
            assert!(!tracker.succeeded());
            assert!(!tracker.failed(1, "err2"));
            rewind(&tracker, SETTLED);
            assert!(tracker.succeeded());
            assert!(!tracker.succeeded());
            assert_eq!(failures(&tracker), 0);
            assert!(tracker.failed(1, "fresh-run"));
        }
    }
}
