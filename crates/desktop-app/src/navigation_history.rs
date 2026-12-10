//! A small linear history abstraction for user-visible desktop navigation.
//!
//! This deliberately mirrors browser-style history: pushing a new location after going back
//! drops the forward branch, while back/forward only move the current index. The payload is kept
//! generic so the GPUI shell can store a complete restorable location without coupling this policy
//! to route or view types.

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NavigationHistory<T> {
    entries: Vec<T>,
    index: usize,
}

impl<T> NavigationHistory<T>
where
    T: Clone + PartialEq,
{
    pub fn new(initial: T) -> Self {
        Self {
            entries: vec![initial],
            index: 0,
        }
    }

    #[must_use]
    pub fn current(&self) -> &T {
        &self.entries[self.index]
    }

    #[must_use]
    pub const fn current_index(&self) -> usize {
        self.index
    }

    #[must_use]
    pub const fn can_go_back(&self) -> bool {
        self.index > 0
    }

    #[must_use]
    pub const fn can_go_forward(&self) -> bool {
        self.index + 1 < self.entries.len()
    }

    pub fn push(&mut self, entry: T) {
        if self.current() == &entry {
            return;
        }

        self.entries.truncate(self.index + 1);
        self.entries.push(entry);
        self.index += 1;
    }

    pub fn replace(&mut self, entry: T) {
        self.entries[self.index] = entry;
    }

    /// Replaces the current entry with `entry`, drops any forward branch, and collapses a
    /// duplicate if the entry right before it already equals `entry`.
    pub fn replace_and_truncate(&mut self, entry: T) {
        self.entries.truncate(self.index + 1);
        if self.index > 0 && self.entries[self.index - 1] == entry {
            self.entries.pop();
            self.index -= 1;
        } else {
            self.entries[self.index] = entry;
        }
    }

    /// Moves back one entry and drops the entry being left (plus any forward branch).
    pub fn pop_current_and_go_back(&mut self) -> Option<T> {
        if !self.can_go_back() {
            return None;
        }

        self.index -= 1;
        self.entries.truncate(self.index + 1);
        Some(self.current().clone())
    }

    pub fn go_back(&mut self) -> Option<T> {
        if !self.can_go_back() {
            return None;
        }

        self.index -= 1;
        Some(self.current().clone())
    }

    pub fn go_forward(&mut self) -> Option<T> {
        if !self.can_go_forward() {
            return None;
        }

        self.index += 1;
        Some(self.current().clone())
    }
}

#[cfg(test)]
mod tests {
    use super::NavigationHistory;

    #[test]
    fn push_truncates_forward_branch() {
        let mut history = NavigationHistory::new("library");
        history.push("resource-a");
        history.push("resource-b");
        assert_eq!(history.go_back(), Some("resource-a"));

        history.push("settings");

        assert!(!history.can_go_forward());
        assert_eq!(history.current(), &"settings");
        assert_eq!(history.go_back(), Some("resource-a"));
    }

    #[test]
    fn replace_updates_current_entry_without_creating_history() {
        let mut history = NavigationHistory::new("library");
        history.replace("library-with-filter");

        assert!(!history.can_go_back());
        assert_eq!(history.current(), &"library-with-filter");
    }

    #[test]
    fn back_and_forward_are_bounded() {
        let mut history = NavigationHistory::new("library");
        history.push("resource");

        assert_eq!(history.go_back(), Some("library"));
        assert_eq!(history.go_back(), None);
        assert_eq!(history.go_forward(), Some("resource"));
        assert_eq!(history.go_forward(), None);
    }

    #[test]
    fn replace_and_truncate_replaces_current_and_collapses_duplicate_previous() {
        let mut first_run = NavigationHistory::new("setup");
        first_run.replace_and_truncate("resources");
        assert_eq!(first_run.current(), &"resources");
        assert!(!first_run.can_go_back());
        assert!(!first_run.can_go_forward());

        let mut rerun = NavigationHistory::new("resources");
        rerun.push("setup");
        rerun.replace_and_truncate("resources");
        assert_eq!(rerun.current(), &"resources");
        assert!(!rerun.can_go_back());
        assert!(!rerun.can_go_forward());
    }

    #[test]
    fn pop_current_and_go_back_drops_the_left_entry_from_forward_history() {
        let mut history = NavigationHistory::new("resources");
        history.push("settings");
        history.push("setup");

        assert_eq!(history.pop_current_and_go_back(), Some("settings"));
        assert!(!history.can_go_forward());
        assert!(history.can_go_back());
        assert_eq!(history.current(), &"settings");
    }
}
