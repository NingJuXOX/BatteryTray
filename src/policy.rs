//! Consecutive-failure tracking for automatic reads.
//!
//! Polling never stops; `FailurePolicy` only records per-device streaks and
//! reports when a streak first reaches the threshold so diagnostics can log
//! the milestone once.
use std::collections::HashMap;

/// Number of consecutive failures after which the log notes a device once.
pub const MAX_AUTO_FAILURES: u32 = 5;

/// Per-device consecutive failure tracker. Polling never stops: every
/// enabled device is refreshed on every cycle; this only records how long a
/// device has been failing so the log can note the milestone once.
#[derive(Debug, Clone)]
pub struct FailurePolicy {
    max_failures: u32,
    streaks: HashMap<String, u32>,
}

impl Default for FailurePolicy {
    fn default() -> Self {
        Self::new(MAX_AUTO_FAILURES)
    }
}

impl FailurePolicy {
    /// Creates a tracker with a threshold of at least one.
    pub fn new(max_failures: u32) -> Self {
        Self { max_failures: max_failures.max(1), streaks: HashMap::new() }
    }

    /// Resets every failure counter.
    pub fn reset(&mut self) {
        self.streaks.clear();
    }

    /// Returns the current consecutive failure count.
    pub fn streak(&self, key: &str) -> u32 {
        self.streaks.get(key).copied().unwrap_or_default()
    }

    /// Records an automatic result; returns true once when the streak first
    /// reaches the threshold, so callers can log the milestone a single time.
    pub fn record(&mut self, key: &str, ok: bool) -> bool {
        if ok {
            self.streaks.remove(key);
            return false;
        }
        let current = self.streaks.get(key).copied().unwrap_or_default() + 1;
        self.streaks.insert(key.to_owned(), current);
        current == self.max_failures
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streak_reaches_threshold_once_and_success_resets() {
        let mut policy = FailurePolicy::default();
        for _ in 1..MAX_AUTO_FAILURES {
            assert!(!policy.record("headphone", false));
        }
        assert!(policy.record("headphone", false));
        assert_eq!(policy.streak("headphone"), MAX_AUTO_FAILURES);
        assert!(!policy.record("headphone", false));
        assert!(!policy.record("headphone", true));
        assert_eq!(policy.streak("headphone"), 0);
    }

    #[test]
    fn reset_clears_every_streak() {
        let mut policy = FailurePolicy::new(1);
        assert!(policy.record("b", false));
        policy.reset();
        assert_eq!(policy.streak("b"), 0);
    }
}
