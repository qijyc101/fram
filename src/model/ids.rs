//! Identifier types and the id generator shared by workspaces, tabs and panes.
//!
//! All identifiers are drawn from one global counter persisted in
//! [`PersistedState::next_id`](super::PersistedState::next_id); the first allocated id is `1`.

pub type WorkspaceId = u64;
pub type TabId = u64;
pub type PaneId = u64;

/// First id handed out by [`IdGen`].
pub const FIRST_ID: u64 = 1;

/// Hands out monotonically increasing ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdGen {
    next: u64,
}

impl IdGen {
    pub fn new(next: u64) -> IdGen {
        IdGen {
            next: next.max(FIRST_ID),
        }
    }

    /// Reserve a complete operation or leave the counter unchanged.
    /// The persisted counter must still represent the next id after the reservation.
    pub fn reserve<const N: usize>(&mut self) -> Option<[u64; N]> {
        let start = self.next;
        self.next = start.checked_add(u64::try_from(N).ok()?)?;
        Some(std::array::from_fn(|index| start + index as u64))
    }

    pub fn alloc(&mut self) -> Option<u64> {
        let [id] = self.reserve()?;
        Some(id)
    }

    /// The id that the next call to [`IdGen::alloc`] will return.
    pub fn peek(&self) -> u64 {
        self.next
    }
}

impl Default for IdGen {
    fn default() -> Self {
        IdGen::new(FIRST_ID)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_start_at_one() {
        let mut ids = IdGen::default();

        assert_eq!(ids.peek(), FIRST_ID);
        assert_eq!(ids.alloc(), Some(1));
        assert_eq!(ids.alloc(), Some(2));
        assert_eq!(ids.peek(), 3);
    }

    #[test]
    fn ids_can_resume_from_a_persisted_counter() {
        let mut ids = IdGen::new(10);

        assert_eq!(ids.alloc(), Some(10));
        assert_eq!(ids.alloc(), Some(11));
    }

    #[test]
    fn zero_counter_is_clamped_to_first_id() {
        let mut ids = IdGen::new(0);

        assert_eq!(ids.alloc(), Some(FIRST_ID));
    }

    #[test]
    fn exhausted_reservations_never_repeat_or_consume_partial_ranges() {
        let mut ids = IdGen::new(u64::MAX - 1);
        assert_eq!(ids.reserve::<2>(), None);
        assert_eq!(ids.peek(), u64::MAX - 1);
        assert_eq!(ids.alloc(), Some(u64::MAX - 1));
        assert_eq!(ids.alloc(), None);
        assert_eq!(ids.alloc(), None);
        assert_eq!(ids.peek(), u64::MAX);
    }
}
