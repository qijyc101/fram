//! Debounced persistence scheduler for `state.json`.
//!
//! Pure time logic: callers feed `Instant::now()` values, which keeps the scheduler testable
//! without sleeping. The first [`PersistScheduler::mark`] makes the scheduler dirty and sets a
//! deadline `debounce` in the future; every further mark pushes the deadline out again
//! (debouncing). Once [`PersistScheduler::take_due`] reports due, the scheduler is clean.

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
    pub fn is_due(&self, now: Instant) -> bool {
        self.deadline.is_some_and(|deadline| now >= deadline)
    }

    /// Returns `true` and clears the dirty/deadline state when the save is due at `now`.
    pub fn take_due(&mut self, now: Instant) -> bool {
        if !self.is_due(now) {
            return false;
        }
        self.mark_clean();
        true
    }

    /// Clears the dirty flag and any pending deadline.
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
        let mut scheduler = PersistScheduler::new(Duration::from_millis(100));

        assert!(!scheduler.is_dirty());
        assert_eq!(scheduler.deadline(), None);
        assert!(!scheduler.is_due(Instant::now()));
        assert!(!scheduler.take_due(Instant::now()));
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
    fn take_due_only_clears_when_due() {
        let base = Instant::now();
        let mut scheduler = PersistScheduler::new(Duration::from_millis(100));
        scheduler.mark(base);

        assert!(!scheduler.take_due(base + Duration::from_millis(50)));
        assert!(scheduler.is_dirty());

        assert!(scheduler.take_due(base + Duration::from_millis(100)));
        assert!(!scheduler.is_dirty());
        assert_eq!(scheduler.deadline(), None);
        assert!(!scheduler.take_due(base + Duration::from_millis(200)));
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
        assert!(scheduler.take_due(base + Duration::from_millis(100)));

        let later = base + Duration::from_secs(5);
        scheduler.mark(later);

        assert_eq!(scheduler.dirty_since(), Some(later));
        assert_eq!(
            scheduler.deadline(),
            Some(later + Duration::from_millis(100))
        );
        assert!(!scheduler.is_due(base + Duration::from_secs(5)));
    }
}
