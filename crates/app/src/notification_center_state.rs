#![allow(dead_code)]

//! Pure, GPU-free state for the desktop Notification Center popover and preferences.

use std::collections::HashSet;

use agent_desk_core::notifications::{
    MAX_NOTIFICATION_RECORDS, NotificationCategory, NotificationPreferences, NotificationRecord,
};

/// Read-status filter for notifications displayed in the Notification Center.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotificationReadFilter {
    #[default]
    All,
    Unread,
}

impl NotificationReadFilter {
    /// Returns `true` when `record` satisfies this read-status filter.
    pub fn matches(self, record: &NotificationRecord) -> bool {
        match self {
            Self::All => true,
            Self::Unread => record.is_unread(),
        }
    }

    /// Display label for segmented filter controls.
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Unread => "Unread",
        }
    }
}

/// Category filter for notifications displayed in the Notification Center.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotificationCategoryFilter {
    #[default]
    All,
    Session,
    Git,
    Workflow,
    Update,
}

impl NotificationCategoryFilter {
    /// All category filter options in display order.
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Session,
        Self::Git,
        Self::Workflow,
        Self::Update,
    ];

    /// Returns `true` when `category` satisfies this filter.
    pub fn matches(self, category: NotificationCategory) -> bool {
        match self {
            Self::All => true,
            _ => Some(category) == self.as_category(),
        }
    }

    /// Converts this UI filter into an optional core [`NotificationCategory`].
    pub fn as_category(self) -> Option<NotificationCategory> {
        match self {
            Self::All => None,
            Self::Session => Some(NotificationCategory::Session),
            Self::Git => Some(NotificationCategory::Git),
            Self::Workflow => Some(NotificationCategory::Workflow),
            Self::Update => Some(NotificationCategory::Update),
        }
    }

    /// Converts an optional core [`NotificationCategory`] into a UI filter.
    pub fn from_category(category: Option<NotificationCategory>) -> Self {
        match category {
            None => Self::All,
            Some(NotificationCategory::Session) => Self::Session,
            Some(NotificationCategory::Git) => Self::Git,
            Some(NotificationCategory::Workflow) => Self::Workflow,
            Some(NotificationCategory::Update) => Self::Update,
        }
    }

    /// Display label for category filter chips.
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Session => "Session",
            Self::Git => "Git",
            Self::Workflow => "Workflow",
            Self::Update => "Update",
        }
    }
}

/// Formats an unread notification badge count: hides `0`, caps values above `99` as `"99+"`.
pub fn format_unread_badge_count(count: usize) -> Option<String> {
    match count {
        0 => None,
        1..=99 => Some(count.to_string()),
        _ => Some("99+".to_string()),
    }
}

/// Pure Notification Center state stored on `WorkspaceState`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotificationCenterState {
    pub open: bool,
    pub items: Vec<NotificationRecord>,
    pub unread_count: usize,
    pub read_filter: NotificationReadFilter,
    pub category_filter: NotificationCategoryFilter,
    pub preferences: NotificationPreferences,
    pub last_error: Option<String>,
}

impl NotificationCenterState {
    /// Returns references to `self.items` matching both active read and category filters,
    /// preserving item order.
    pub fn filtered_items(&self) -> Vec<&NotificationRecord> {
        self.items
            .iter()
            .filter(|item| {
                self.read_filter.matches(item) && self.category_filter.matches(item.category)
            })
            .collect()
    }

    /// Formats `self.unread_count` as a badge label, returning `None` when zero.
    pub fn format_unread_badge(&self) -> Option<String> {
        format_unread_badge_count(self.unread_count)
    }

    /// Replaces the in-memory list with a deduplicated, bounded snapshot and clears `last_error`.
    pub fn apply_snapshot(&mut self, items: Vec<NotificationRecord>, unread_count: usize) {
        let mut seen = HashSet::with_capacity(items.len());
        self.items = items
            .into_iter()
            .filter(|item| seen.insert(item.id.clone()))
            .take(MAX_NOTIFICATION_RECORDS)
            .collect();
        self.unread_count = unread_count;
        self.last_error = None;
    }

    /// Prepends a newly created notification, deduplicating by ID and enforcing the 200-item cap.
    ///
    /// When `unread_count` is `Some(n)`, adopts that authoritative count; otherwise adjusts
    /// `self.unread_count` with saturating arithmetic based on inserted/replaced/pruned items.
    pub fn apply_created(&mut self, record: NotificationRecord, unread_count: Option<usize>) {
        let mut next_unread = self.unread_count;
        if let Some(pos) = self.items.iter().position(|item| item.id == record.id) {
            let replaced = self.items.remove(pos);
            if replaced.is_unread() {
                next_unread = next_unread.saturating_sub(1);
            }
        }
        if record.is_unread() {
            next_unread = next_unread.saturating_add(1);
        }
        self.items.insert(0, record);
        while self.items.len() > MAX_NOTIFICATION_RECORDS {
            if let Some(pruned) = self.items.pop()
                && pruned.is_unread()
            {
                next_unread = next_unread.saturating_sub(1);
            }
        }
        self.unread_count = unread_count.unwrap_or(next_unread);
    }

    /// Marks the matching unread notification as read without overwriting an existing timestamp.
    /// Returns `true` when the item transitioned from unread to read.
    pub fn apply_marked_read(
        &mut self,
        id: &str,
        read_at_ms: i64,
        unread_count: Option<usize>,
    ) -> bool {
        let trimmed = id.trim();
        let mut marked = false;
        if !trimmed.is_empty()
            && let Some(item) = self.items.iter_mut().find(|item| item.id == trimmed)
            && item.is_unread()
        {
            item.read_at_ms = Some(read_at_ms);
            marked = true;
        }
        if let Some(authoritative) = unread_count {
            self.unread_count = authoritative;
            self.last_error = None;
        } else if marked {
            self.unread_count = self.unread_count.saturating_sub(1);
            self.last_error = None;
        }
        marked
    }

    /// Marks all currently unread items as read, preserving existing read timestamps.
    pub fn apply_marked_all_read(&mut self, read_at_ms: i64) {
        for item in &mut self.items {
            if item.read_at_ms.is_none() {
                item.read_at_ms = Some(read_at_ms);
            }
        }
        self.unread_count = 0;
        self.last_error = None;
    }

    /// Deletes the notification matching `id`. Returns `true` when a record was removed.
    pub fn apply_deleted(&mut self, id: &str, unread_count: Option<usize>) -> bool {
        let trimmed = id.trim();
        let removed = if trimmed.is_empty() {
            None
        } else {
            self.items
                .iter()
                .position(|item| item.id == trimmed)
                .map(|pos| self.items.remove(pos))
        };
        let was_removed = removed.is_some();
        if let Some(authoritative) = unread_count {
            self.unread_count = authoritative;
            self.last_error = None;
        } else if let Some(item) = removed {
            if item.is_unread() {
                self.unread_count = self.unread_count.saturating_sub(1);
            }
            self.last_error = None;
        }
        was_removed
    }

    /// Clears all stored items, resets `unread_count` to zero, and clears `last_error`.
    pub fn apply_cleared(&mut self) {
        self.items.clear();
        self.unread_count = 0;
        self.last_error = None;
    }

    /// Replaces Tier-1 notification preferences and clears `last_error`.
    pub fn apply_preferences(&mut self, preferences: NotificationPreferences) {
        self.preferences = preferences;
        self.last_error = None;
    }

    /// Toggles whether the Notification Center popover is open and returns the new state.
    pub fn toggle_open(&mut self) -> bool {
        self.open = !self.open;
        self.open
    }

    /// Closes the Notification Center popover.
    pub fn close(&mut self) {
        self.open = false;
    }

    /// Updates the active read-status filter.
    pub fn set_read_filter(&mut self, filter: NotificationReadFilter) {
        self.read_filter = filter;
    }

    /// Updates the active category filter.
    pub fn set_category_filter(&mut self, filter: NotificationCategoryFilter) {
        self.category_filter = filter;
    }

    /// Looks up a notification record by trimmed ID.
    pub fn find_by_id(&self, id: &str) -> Option<&NotificationRecord> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.items.iter().find(|item| item.id == trimmed)
    }

    /// Records a Notification Center error message.
    pub fn set_error(&mut self, err: impl Into<String>) {
        self.last_error = Some(err.into());
    }

    /// Clears any recorded Notification Center error message.
    pub fn clear_error(&mut self) {
        self.last_error = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::WorkspaceState;
    use agent_desk_core::models::WorkspaceSnapshot;
    use agent_desk_core::notifications::{NotificationKind, NotificationSeverity};

    fn make_record(
        id: &str,
        kind: NotificationKind,
        created_at_ms: i64,
        read_at_ms: Option<i64>,
    ) -> NotificationRecord {
        NotificationRecord {
            id: id.to_string(),
            category: kind.category(),
            kind,
            severity: NotificationSeverity::Info,
            title: format!("Title {id}"),
            subtitle: None,
            body: format!("Body {id}"),
            project_name: Some("agent-desk".to_string()),
            target: None,
            dedupe_key: None,
            created_at_ms,
            read_at_ms,
        }
    }

    #[test]
    fn defaults_and_workspace_state_initialization() {
        let state = NotificationCenterState::default();
        assert!(!state.open);
        assert!(state.items.is_empty());
        assert_eq!(state.unread_count, 0);
        assert_eq!(state.read_filter, NotificationReadFilter::All);
        assert_eq!(state.category_filter, NotificationCategoryFilter::All);
        assert_eq!(state.preferences, NotificationPreferences::default());
        assert_eq!(state.last_error, None);
        assert_eq!(state.format_unread_badge(), None);

        let ws = WorkspaceState::new(WorkspaceSnapshot::default());
        assert_eq!(ws.notification_center, NotificationCenterState::default());
    }

    #[test]
    fn filter_matrix_covers_all_read_and_category_combinations() {
        let items = vec![
            make_record("s-unread", NotificationKind::SessionDone, 80, None),
            make_record("s-read", NotificationKind::SessionError, 70, Some(75)),
            make_record("g-unread", NotificationKind::GitNewPr, 60, None),
            make_record("g-read", NotificationKind::GitNewPr, 50, Some(55)),
            make_record("w-unread", NotificationKind::WorkflowCheckpoint, 40, None),
            make_record("w-read", NotificationKind::AutomationStatus, 30, Some(35)),
            make_record("u-unread", NotificationKind::AppUpdate, 20, None),
            make_record("u-read", NotificationKind::AppUpdate, 10, Some(15)),
        ];

        let mut st = NotificationCenterState::default();
        st.apply_snapshot(items, 4);

        let cases = [
            (
                NotificationReadFilter::All,
                NotificationCategoryFilter::All,
                vec![
                    "s-unread", "s-read", "g-unread", "g-read", "w-unread", "w-read", "u-unread",
                    "u-read",
                ],
            ),
            (
                NotificationReadFilter::All,
                NotificationCategoryFilter::Session,
                vec!["s-unread", "s-read"],
            ),
            (
                NotificationReadFilter::All,
                NotificationCategoryFilter::Git,
                vec!["g-unread", "g-read"],
            ),
            (
                NotificationReadFilter::All,
                NotificationCategoryFilter::Workflow,
                vec!["w-unread", "w-read"],
            ),
            (
                NotificationReadFilter::All,
                NotificationCategoryFilter::Update,
                vec!["u-unread", "u-read"],
            ),
            (
                NotificationReadFilter::Unread,
                NotificationCategoryFilter::All,
                vec!["s-unread", "g-unread", "w-unread", "u-unread"],
            ),
            (
                NotificationReadFilter::Unread,
                NotificationCategoryFilter::Session,
                vec!["s-unread"],
            ),
            (
                NotificationReadFilter::Unread,
                NotificationCategoryFilter::Git,
                vec!["g-unread"],
            ),
            (
                NotificationReadFilter::Unread,
                NotificationCategoryFilter::Workflow,
                vec!["w-unread"],
            ),
            (
                NotificationReadFilter::Unread,
                NotificationCategoryFilter::Update,
                vec!["u-unread"],
            ),
        ];

        for (read_filter, cat_filter, expected_ids) in cases {
            st.set_read_filter(read_filter);
            st.set_category_filter(cat_filter);
            let actual: Vec<&str> = st
                .filtered_items()
                .into_iter()
                .map(|r| r.id.as_str())
                .collect();
            assert_eq!(
                actual, expected_ids,
                "mismatch for ({read_filter:?}, {cat_filter:?})"
            );
        }

        // Category conversion round-trips and labels.
        assert_eq!(NotificationReadFilter::All.label(), "All");
        assert_eq!(NotificationReadFilter::Unread.label(), "Unread");
        for filter in NotificationCategoryFilter::ALL {
            assert_eq!(
                NotificationCategoryFilter::from_category(filter.as_category()),
                filter
            );
            assert!(!filter.label().is_empty());
        }
    }

    #[test]
    fn format_unread_badge_hides_zero_and_caps_at_99_plus() {
        assert_eq!(format_unread_badge_count(0), None);
        assert_eq!(format_unread_badge_count(1), Some("1".to_string()));
        assert_eq!(format_unread_badge_count(99), Some("99".to_string()));
        assert_eq!(format_unread_badge_count(100), Some("99+".to_string()));
        assert_eq!(format_unread_badge_count(200), Some("99+".to_string()));
        assert_eq!(
            format_unread_badge_count(usize::MAX),
            Some("99+".to_string())
        );

        let mut st = NotificationCenterState::default();
        assert_eq!(st.format_unread_badge(), None);
        st.unread_count = 42;
        assert_eq!(st.format_unread_badge(), Some("42".to_string()));
        st.unread_count = 105;
        assert_eq!(st.format_unread_badge(), Some("99+".to_string()));
    }

    #[test]
    fn apply_snapshot_dedupes_caps_at_200_and_clears_error() {
        let mut st = NotificationCenterState::default();
        st.set_error("previous load failed");

        let mut raw = vec![
            make_record("dup-id", NotificationKind::SessionDone, 5_000, None),
            make_record("dup-id", NotificationKind::SessionError, 4_000, Some(4_500)),
        ];
        for i in 0..205_i64 {
            raw.push(make_record(
                &format!("item-{i}"),
                NotificationKind::GitNewPr,
                3_000 - i,
                None,
            ));
        }

        st.apply_snapshot(raw, 123);
        assert_eq!(st.items.len(), MAX_NOTIFICATION_RECORDS);
        assert_eq!(st.items[0].id, "dup-id");
        assert_eq!(st.items[0].kind, NotificationKind::SessionDone);
        assert_eq!(st.items[1].id, "item-0");
        assert_eq!(st.items[MAX_NOTIFICATION_RECORDS - 1].id, "item-198");
        assert_eq!(st.unread_count, 123);
        assert_eq!(st.last_error, None);
    }

    #[test]
    fn apply_created_prepends_dedupes_tracks_unread_transitions_and_caps_at_200() {
        let mut st = NotificationCenterState::default();
        st.apply_created(
            make_record("n-1", NotificationKind::SessionDone, 100, None),
            None,
        );
        assert_eq!(st.items.len(), 1);
        assert_eq!(st.unread_count, 1);

        // Replacing unread with unread does not double-count.
        st.apply_created(
            make_record("n-1", NotificationKind::SessionError, 110, None),
            None,
        );
        assert_eq!(st.items.len(), 1);
        assert_eq!(st.items[0].kind, NotificationKind::SessionError);
        assert_eq!(st.unread_count, 1);

        // Replacing unread with read decrements unread_count.
        st.apply_created(
            make_record("n-1", NotificationKind::SessionError, 120, Some(125)),
            None,
        );
        assert_eq!(st.items.len(), 1);
        assert_eq!(st.unread_count, 0);

        // Replacing read with unread increments and moves to front.
        st.apply_created(
            make_record("n-2", NotificationKind::GitNewPr, 130, None),
            None,
        );
        st.apply_created(
            make_record("n-1", NotificationKind::SessionError, 140, None),
            None,
        );
        assert_eq!(st.items[0].id, "n-1");
        assert_eq!(st.items[1].id, "n-2");
        assert_eq!(st.unread_count, 2);

        // Authoritative unread count overrides local delta.
        st.apply_created(
            make_record("n-3", NotificationKind::AppUpdate, 150, None),
            Some(77),
        );
        assert_eq!(st.items[0].id, "n-3");
        assert_eq!(st.unread_count, 77);

        // 200-cap pruning: tail item is read -> unread_count increments by 1 (not decremented).
        let mut seed_read_tail = Vec::with_capacity(MAX_NOTIFICATION_RECORDS);
        for i in 0..MAX_NOTIFICATION_RECORDS {
            let read_at = (i == MAX_NOTIFICATION_RECORDS - 1).then_some(500);
            seed_read_tail.push(make_record(
                &format!("r-{i}"),
                NotificationKind::WorkflowStatus,
                1_000 - i as i64,
                read_at,
            ));
        }
        st.apply_snapshot(seed_read_tail, 199);
        st.apply_created(
            make_record("r-new", NotificationKind::AppUpdate, 2_000, None),
            None,
        );
        assert_eq!(st.items.len(), MAX_NOTIFICATION_RECORDS);
        assert_eq!(st.items[0].id, "r-new");
        assert_eq!(st.items[MAX_NOTIFICATION_RECORDS - 1].id, "r-198");
        assert_eq!(st.unread_count, 200);

        // 200-cap pruning: tail item is unread -> +1 inserted -1 pruned = net 0.
        st.apply_created(
            make_record("r-new-2", NotificationKind::GitNewPr, 2_100, None),
            None,
        );
        assert_eq!(st.items.len(), MAX_NOTIFICATION_RECORDS);
        assert_eq!(st.items[0].id, "r-new-2");
        assert_eq!(st.items[MAX_NOTIFICATION_RECORDS - 1].id, "r-197");
        assert_eq!(st.unread_count, 200);

        // Inserting an already-read item when tail is unread decrements unread_count.
        st.apply_created(
            make_record(
                "r-new-read",
                NotificationKind::SessionDone,
                2_200,
                Some(2_201),
            ),
            None,
        );
        assert_eq!(st.items.len(), MAX_NOTIFICATION_RECORDS);
        assert_eq!(st.unread_count, 199);
    }

    #[test]
    fn apply_marked_read_and_all_read_update_timestamps_counts_and_errors() {
        let mut st = NotificationCenterState::default();
        st.apply_snapshot(
            vec![
                make_record("a", NotificationKind::SessionDone, 30, None),
                make_record("b", NotificationKind::GitNewPr, 20, Some(25)),
                make_record("c", NotificationKind::AppUpdate, 10, None),
            ],
            2,
        );
        st.set_error("transient error");

        assert!(!st.apply_marked_read("   ", 100, None));
        assert_eq!(st.last_error.as_deref(), Some("transient error"));
        assert!(!st.apply_marked_read("missing", 100, None));
        assert_eq!(st.last_error.as_deref(), Some("transient error"));

        // Already-read item preserves original timestamp and does not decrement unread_count.
        assert!(!st.apply_marked_read("b", 100, None));
        assert_eq!(st.find_by_id("b").unwrap().read_at_ms, Some(25));
        assert_eq!(st.unread_count, 2);

        // Unread -> read updates timestamp, decrements count, and clears error.
        assert!(st.apply_marked_read("a", 100, None));
        assert_eq!(st.find_by_id("a").unwrap().read_at_ms, Some(100));
        assert_eq!(st.unread_count, 1);
        assert_eq!(st.last_error, None);

        // Authoritative unread sync clears error even if item wasn't in memory.
        st.set_error("sync warning");
        assert!(!st.apply_marked_read("off-page", 105, Some(5)));
        assert_eq!(st.unread_count, 5);
        assert_eq!(st.last_error, None);

        // Mark all read preserves existing timestamps on "a" and "b", fills "c".
        st.set_error("mark-all error");
        st.apply_marked_all_read(200);
        assert_eq!(st.find_by_id("a").unwrap().read_at_ms, Some(100));
        assert_eq!(st.find_by_id("b").unwrap().read_at_ms, Some(25));
        assert_eq!(st.find_by_id("c").unwrap().read_at_ms, Some(200));
        assert_eq!(st.unread_count, 0);
        assert_eq!(st.last_error, None);
    }

    #[test]
    fn apply_deleted_cleared_preferences_toggle_close_and_lookup() {
        let mut st = NotificationCenterState::default();
        st.apply_snapshot(
            vec![
                make_record("u1", NotificationKind::SessionDone, 30, None),
                make_record("r1", NotificationKind::GitNewPr, 20, Some(25)),
                make_record("u2", NotificationKind::AppUpdate, 10, None),
            ],
            2,
        );

        assert_eq!(st.find_by_id("   "), None);
        assert_eq!(st.find_by_id("  r1  ").map(|r| r.id.as_str()), Some("r1"));

        st.set_error("delete err");
        assert!(!st.apply_deleted("   ", None));
        assert!(!st.apply_deleted("missing", None));
        assert_eq!(st.last_error.as_deref(), Some("delete err"));

        // Deleting an unread record decrements unread_count and clears error.
        assert!(st.apply_deleted("u1", None));
        assert_eq!(st.items.len(), 2);
        assert_eq!(st.unread_count, 1);
        assert_eq!(st.last_error, None);

        // Deleting a read record keeps unread_count unchanged.
        assert!(st.apply_deleted("r1", None));
        assert_eq!(st.items.len(), 1);
        assert_eq!(st.unread_count, 1);

        // Authoritative unread sync overrides local count.
        assert!(st.apply_deleted("u2", Some(9)));
        assert!(st.items.is_empty());
        assert_eq!(st.unread_count, 9);

        // Clear resets items, unread_count, and error.
        st.set_error("clear err");
        st.apply_snapshot(
            vec![make_record(
                "x",
                NotificationKind::WorkflowCheckpoint,
                1,
                None,
            )],
            1,
        );
        st.set_error("clear err 2");
        st.apply_cleared();
        assert!(st.items.is_empty());
        assert_eq!(st.unread_count, 0);
        assert_eq!(st.last_error, None);

        // Preferences update clears error.
        let prefs = NotificationPreferences {
            enabled: false,
            git_new_pr: false,
            ..NotificationPreferences::default()
        };
        st.set_error("pref err");
        st.apply_preferences(prefs.clone());
        assert_eq!(st.preferences, prefs);
        assert_eq!(st.last_error, None);

        // Open/close helpers.
        assert!(!st.open);
        assert!(st.toggle_open());
        assert!(st.open);
        assert!(!st.toggle_open());
        assert!(!st.open);
        assert!(st.toggle_open());
        st.close();
        assert!(!st.open);

        st.set_error("manual error");
        assert_eq!(st.last_error.as_deref(), Some("manual error"));
        st.clear_error();
        assert_eq!(st.last_error, None);
    }
}
