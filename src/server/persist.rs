//! Debounced persistence scheduler for `state.json`.
//!
//! Pure time logic: callers feed `Instant::now()` values, which keeps the scheduler testable
//! without sleeping. The first [`PersistScheduler::mark`] makes the scheduler dirty and sets a
//! deadline `debounce` in the future. Further edits can delay it only up to the maximum
//! dirty interval and cannot shorten the retry delay. [`PersistScheduler::is_due`] only
//! reports that a save should be attempted;
//! the scheduler stays dirty until the caller confirms success with
//! [`PersistScheduler::mark_clean`] or postpones a failed save with [`PersistScheduler::defer`].

use std::time::{Duration, Instant};

/// Debounce window between a state mutation and the `state.json` write.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(500);
/// Limit the crash-loss window during continuous edits to four normal debounce periods.
pub const MAX_WAIT: Duration = Duration::from_secs(2);

/// Debounced dirty/deadline tracker for one persisted state file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistScheduler {
    pub debounce: Duration,
    dirty_since: Option<Instant>,
    retry_not_before: Option<Instant>,
    deadline: Option<Instant>,
}

impl PersistScheduler {
    pub fn new(debounce: Duration) -> PersistScheduler {
        PersistScheduler {
            debounce,
            dirty_since: None,
            retry_not_before: None,
            deadline: None,
        }
    }

    /// Delay for quiet time, bounded by the first dirty edit and any failed write.
    pub fn mark(&mut self, now: Instant) {
        let first = *self.dirty_since.get_or_insert(now);
        let due = (now + self.debounce).min(first + MAX_WAIT);
        self.deadline = Some(self.retry_not_before.map_or(due, |retry| retry.max(due)));
    }

    /// Deadline of the pending save, if the state is dirty.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// When the current dirty period started.
    pub fn dirty_since(&self) -> Option<Instant> {
        self.dirty_since
    }

    /// Returns `true` once the pending deadline has been reached at `now`.
    ///
    /// Does not clear the dirty state; the caller confirms a successful save with
    /// [`PersistScheduler::mark_clean`].
    pub fn is_due(&self, now: Instant) -> bool {
        self.deadline.is_some_and(|deadline| now >= deadline)
    }

    /// Postpones the pending save to `now + delay` while keeping the dirty state (and the start
    /// of the dirty period). An already later deadline is kept. No-op when clean.
    pub fn defer(&mut self, now: Instant, delay: Duration) {
        if self.dirty_since.is_none() {
            return;
        }
        let candidate = now + delay;
        self.retry_not_before = Some(
            self.retry_not_before
                .map_or(candidate, |old| old.max(candidate)),
        );
        self.deadline = Some(
            self.deadline
                .map_or(candidate, |current| current.max(candidate)),
        );
    }

    /// Clears the dirty flag and any pending deadline (call after a successful save).
    pub fn mark_clean(&mut self) {
        self.dirty_since = None;
        self.retry_not_before = None;
        self.deadline = None;
    }

    /// Returns `true` while there are unsaved changes.
    pub fn is_dirty(&self) -> bool {
        self.dirty_since.is_some()
    }
}

impl Default for PersistScheduler {
    fn default() -> PersistScheduler {
        PersistScheduler::new(DEFAULT_DEBOUNCE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuous_edits_stop_postponing_and_cannot_bypass_retry() {
        let base = Instant::now();
        let mut scheduler = PersistScheduler::default();
        for i in 0..=20 {
            scheduler.mark(base + Duration::from_millis(100 * i));
        }
        let failed = base + MAX_WAIT;
        assert!(scheduler.is_due(failed));
        scheduler.defer(failed, Duration::from_secs(5));
        scheduler.mark(failed + Duration::from_millis(100));
        assert!(!scheduler.is_due(failed + Duration::from_millis(4999)));
        assert!(scheduler.is_due(failed + Duration::from_secs(5)));
        scheduler.mark_clean();
        scheduler.mark(failed + Duration::from_millis(200));
        assert_eq!(
            scheduler.deadline(),
            Some(failed + Duration::from_millis(700))
        );
    }

    #[test]
    fn new_scheduler_is_clean() {
        let scheduler = PersistScheduler::new(Duration::from_millis(100));

        assert!(!scheduler.is_dirty());
        assert_eq!(scheduler.deadline(), None);
        assert!(!scheduler.is_due(Instant::now()));
    }

    #[test]
    fn mark_sets_deadline_and_is_not_due_before_it() {
        let base = Instant::now();
        let mut scheduler = PersistScheduler::new(Duration::from_millis(500));

        scheduler.mark(base);

        assert!(scheduler.is_dirty());
        assert_eq!(scheduler.dirty_since(), Some(base));
        assert_eq!(
            scheduler.deadline(),
            Some(base + Duration::from_millis(500))
        );
        assert!(!scheduler.is_due(base));
        assert!(!scheduler.is_due(base + Duration::from_millis(499)));
        assert!(scheduler.is_due(base + Duration::from_millis(500)));
    }

    #[test]
    fn repeated_marks_extend_the_deadline_but_keep_dirty_since() {
        let base = Instant::now();
        let mut scheduler = PersistScheduler::new(Duration::from_millis(300));

        scheduler.mark(base);
        scheduler.mark(base + Duration::from_millis(200));
        scheduler.mark(base + Duration::from_millis(400));

        assert_eq!(scheduler.dirty_since(), Some(base));
        assert_eq!(
            scheduler.deadline(),
            Some(base + Duration::from_millis(700))
        );
        assert!(!scheduler.is_due(base + Duration::from_millis(500)));
        assert!(scheduler.is_due(base + Duration::from_millis(700)));
    }

    #[test]
    fn is_due_does_not_clear_dirty_state() {
        let base = Instant::now();
        let mut scheduler = PersistScheduler::new(Duration::from_millis(100));
        scheduler.mark(base);

        assert!(!scheduler.is_due(base + Duration::from_millis(50)));
        assert!(scheduler.is_due(base + Duration::from_millis(100)));
        assert!(scheduler.is_dirty());
        assert_eq!(scheduler.dirty_since(), Some(base));
        assert_eq!(
            scheduler.deadline(),
            Some(base + Duration::from_millis(100))
        );

        scheduler.mark_clean();
        assert!(!scheduler.is_dirty());
        assert_eq!(scheduler.deadline(), None);
        assert!(!scheduler.is_due(base + Duration::from_millis(200)));
    }

    #[test]
    fn failed_save_can_be_deferred_while_staying_dirty() {
        let base = Instant::now();
        let mut scheduler = PersistScheduler::new(Duration::from_millis(100));
        scheduler.mark(base);
        let failed_at = base + Duration::from_millis(100);
        assert!(scheduler.is_due(failed_at));

        scheduler.defer(failed_at, Duration::from_secs(5));

        assert!(scheduler.is_dirty());
        assert_eq!(scheduler.dirty_since(), Some(base));
        assert_eq!(
            scheduler.deadline(),
            Some(failed_at + Duration::from_secs(5))
        );
        assert!(!scheduler.is_due(failed_at));
        assert!(!scheduler.is_due(failed_at + Duration::from_secs(4)));
        assert!(scheduler.is_due(failed_at + Duration::from_secs(5)));

        // A successful retry is the only thing that clears the dirty state.
        scheduler.mark_clean();
        assert!(!scheduler.is_dirty());
        assert_eq!(scheduler.deadline(), None);
    }

    #[test]
    fn defer_keeps_a_later_deadline_and_ignores_clean_schedulers() {
        let base = Instant::now();
        let mut scheduler = PersistScheduler::new(Duration::from_millis(500));
        scheduler.defer(base, Duration::from_secs(5));
        assert!(!scheduler.is_dirty());
        assert_eq!(scheduler.deadline(), None);

        scheduler.mark(base);
        let later = base + Duration::from_millis(500);
        scheduler.defer(base, Duration::from_millis(100));
        assert_eq!(scheduler.deadline(), Some(later));
        assert_eq!(scheduler.dirty_since(), Some(base));
    }

    #[test]
    fn mark_clean_discards_pending_changes() {
        let base = Instant::now();
        let mut scheduler = PersistScheduler::new(Duration::from_millis(100));
        scheduler.mark(base);

        scheduler.mark_clean();

        assert!(!scheduler.is_dirty());
        assert_eq!(scheduler.deadline(), None);
        assert!(!scheduler.is_due(base + Duration::from_secs(10)));
    }

    #[test]
    fn marking_again_after_clean_starts_a_new_period() {
        let base = Instant::now();
        let mut scheduler = PersistScheduler::new(Duration::from_millis(100));
        scheduler.mark(base);
        scheduler.mark_clean();

        let later = base + Duration::from_secs(5);
        scheduler.mark(later);

        assert_eq!(scheduler.dirty_since(), Some(later));
        assert_eq!(
            scheduler.deadline(),
            Some(later + Duration::from_millis(100))
        );
        assert!(!scheduler.is_due(later));
        assert!(scheduler.is_due(later + Duration::from_millis(100)));
    }
}
