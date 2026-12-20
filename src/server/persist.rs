//! Debounced persistence scheduler for `state.json`.
//!
//! Pure time logic: callers feed `Instant::now()` values, which keeps the scheduler testable
//! without sleeping. The first [`PersistScheduler::mark`] makes the scheduler dirty and sets a
//! deadline `debounce` in the future; every further mark pushes the deadline out again
//! (debouncing). [`PersistScheduler::is_due`] only reports that a save should be attempted;
//! the scheduler stays dirty until the caller confirms success with
//! [`PersistScheduler::mark_clean`] or postpones a failed save with [`PersistScheduler::defer`].

use std::time::{Duration, Instant};

/// Debounce window between a state mutation and the `state.json` write.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(500);

/// Debounced dirty/deadline tracker for one persisted state file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistScheduler {
    pub debounce: Duration,
    dirty_since: Option<Instant>,
    deadline: Option<Instant>,
}

impl PersistScheduler {
    pub fn new(debounce: Duration) -> PersistScheduler {
        PersistScheduler {
            debounce,
            dirty_since: None,
            deadline: None,
        }
    }

    /// Marks the state dirty at `now`, extending the save deadline to `now + debounce`.
    pub fn mark(&mut self, now: Instant) {
        if self.dirty_since.is_none() {
            self.dirty_since = Some(now);
        }
        self.deadline = Some(now + self.debounce);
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
        self.deadline = Some(
            self.deadline
                .map_or(candidate, |current| current.max(candidate)),
        );
    }

    /// Clears the dirty flag and any pending deadline (call after a successful save).
    pub fn mark_clean(&mut self) {
        self.dirty_since = None;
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
