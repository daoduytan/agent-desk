use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use agent_desk_core::models::{
    ChatMessage, Session, SessionLabel, SessionLifecycleState, SessionStatus, WorkspaceSnapshot,
};

/// Default number of most recent messages displayed per session before pagination.
pub const DEFAULT_VISIBLE_MESSAGES: usize = 30;

/// Sidebar project row with its total matching session count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectEntry {
    pub name: String,
    pub session_count: usize,
}

/// Filtered sessions grouped into the 3 inbox sections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionedSessions<'a> {
    pub pinned: Vec<&'a Session>,
    pub active: Vec<&'a Session>,
    pub recent: Vec<&'a Session>,
}

/// Flattened virtualized row entry for the Session Inbox `gpui::list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxRow {
    SectionHeader {
        title: &'static str,
        count: usize,
        is_first: bool,
    },
    Session {
        section_prefix: &'static str,
        session_index: usize,
    },
}

/// Flattened virtualized row entry for the Chat Stream `gpui::list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatRow {
    LoadMore { hidden_older: usize },
    Message { message_index: usize },
}

/// Pure, GPU-free UI state for the 3-column desktop workspace.
#[derive(Debug, Clone)]
pub struct WorkspaceState {
    pub snapshot: WorkspaceSnapshot,
    pub messages_by_session: HashMap<String, Vec<ChatMessage>>,
    pub load_error: Option<String>,
    pub sidebar_collapsed: bool,
    pub selected_project: Option<String>,
    pub selected_lifecycle: Option<SessionLifecycleState>,
    pub selected_label_id: Option<String>,
    pub only_active: bool,
    pub selected_session_id: Option<String>,
    pub visible_message_limit: usize,
    pub expanded_thinking: HashSet<String>,
    pub expanded_tools: HashSet<String>,
    pub show_all_thinking: bool,
}

impl WorkspaceState {
    /// Creates workspace state from a loaded snapshot and selects a default session.
    pub fn new(snapshot: WorkspaceSnapshot) -> Self {
        let mut state = Self::empty_with(snapshot, None);
        state.select_default_session();
        state
    }

    /// Creates workspace state representing a failed snapshot load.
    pub fn from_error(message: String) -> Self {
        Self::empty_with(WorkspaceSnapshot::default(), Some(message))
    }

    fn empty_with(snapshot: WorkspaceSnapshot, load_error: Option<String>) -> Self {
        Self {
            snapshot,
            messages_by_session: HashMap::new(),
            load_error,
            sidebar_collapsed: false,
            selected_project: None,
            selected_lifecycle: None,
            selected_label_id: None,
            only_active: false,
            selected_session_id: None,
            visible_message_limit: DEFAULT_VISIBLE_MESSAGES,
            expanded_thinking: HashSet::new(),
            expanded_tools: HashSet::new(),
            show_all_thinking: false,
        }
    }

    /// Replaces the snapshot, clears cached messages and errors, and reconciles selection.
    pub fn replace_snapshot(&mut self, snapshot: WorkspaceSnapshot) {
        self.snapshot = snapshot;
        self.messages_by_session.clear();
        self.load_error = None;
        self.select_default_session();
    }

    /// Returns all known projects plus non-empty session project names, sorted case-insensitively.
    pub fn project_entries(&self) -> Vec<ProjectEntry> {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for session in &self.snapshot.sessions {
            let key = normalize_project_key(&session.project_name);
            if !key.is_empty() {
                let count = counts.entry(key).or_insert(0);
                *count = count.saturating_add(1);
            }
        }

        let mut entries = Vec::new();
        let mut seen_keys = HashSet::new();

        // Check declared projects first so their canonical display casing wins over session copies.
        for raw_name in self
            .snapshot
            .projects
            .iter()
            .map(|project| project.name.as_str())
            .chain(
                self.snapshot
                    .sessions
                    .iter()
                    .map(|session| session.project_name.as_str()),
            )
        {
            let trimmed = raw_name.trim();
            if trimmed.is_empty() {
                continue;
            }
            let key = trimmed.to_lowercase();
            if seen_keys.insert(key.clone()) {
                entries.push(ProjectEntry {
                    name: trimmed.to_string(),
                    session_count: counts.get(&key).copied().unwrap_or(0),
                });
            }
        }

        entries.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
        });
        entries
    }

    /// Counts sessions per lifecycle state, scoped to `selected_project` when set.
    pub fn lifecycle_counts(&self) -> [(SessionLifecycleState, usize); 4] {
        let mut active = 0usize;
        let mut on_hold = 0usize;
        let mut complete = 0usize;
        let mut dropped = 0usize;

        for session in self.project_scoped_sessions() {
            match session.lifecycle_state {
                SessionLifecycleState::Active => active = active.saturating_add(1),
                SessionLifecycleState::OnHold => on_hold = on_hold.saturating_add(1),
                SessionLifecycleState::Complete => complete = complete.saturating_add(1),
                SessionLifecycleState::Dropped => dropped = dropped.saturating_add(1),
            }
        }

        [
            (SessionLifecycleState::Active, active),
            (SessionLifecycleState::OnHold, on_hold),
            (SessionLifecycleState::Complete, complete),
            (SessionLifecycleState::Dropped, dropped),
        ]
    }

    /// Counts sessions per defined label in `snapshot.labels` order, scoped to `selected_project`.
    pub fn label_counts(&self) -> Vec<(&SessionLabel, usize)> {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for session in self.project_scoped_sessions() {
            let mut seen_in_session = HashSet::new();
            for label_id in &session.label_ids {
                if seen_in_session.insert(label_id.as_str()) {
                    let count = counts.entry(label_id.as_str()).or_insert(0);
                    *count = count.saturating_add(1);
                }
            }
        }

        self.snapshot
            .labels
            .iter()
            .map(|label| (label, counts.get(label.id.as_str()).copied().unwrap_or(0)))
            .collect()
    }

    /// Returns `true` when any sidebar or inbox filter is currently active.
    pub fn has_active_filters(&self) -> bool {
        self.selected_project.is_some()
            || self.selected_lifecycle.is_some()
            || self.selected_label_id.is_some()
            || self.only_active
    }

    /// Returns sessions matching all active project, lifecycle, label, and status filters.
    pub fn filtered_sessions(&self) -> Vec<&Session> {
        self.project_scoped_sessions()
            .filter(|session| {
                if let Some(lifecycle) = self.selected_lifecycle
                    && session.lifecycle_state != lifecycle
                {
                    return false;
                }
                if let Some(label_id) = self.selected_label_id.as_deref()
                    && !session.label_ids.iter().any(|id| id == label_id)
                {
                    return false;
                }
                if self.only_active && !is_session_active(session) {
                    return false;
                }
                true
            })
            .collect()
    }

    /// Partitions filtered sessions into `pinned`, `active`, and `recent` sorted sections.
    pub fn partitioned_sessions(&self) -> PartitionedSessions<'_> {
        let mut pinned = Vec::new();
        let mut active = Vec::new();
        let mut recent = Vec::new();

        for session in self.filtered_sessions() {
            if session.pinned_at_ms.is_some() {
                pinned.push(session);
            } else if is_session_active(session) {
                active.push(session);
            } else {
                recent.push(session);
            }
        }

        pinned.sort_by(|a, b| {
            b.pinned_at_ms
                .cmp(&a.pinned_at_ms)
                .then_with(|| compare_updated_desc_then_id(a, b))
        });
        active.sort_by(|a, b| compare_updated_desc_then_id(a, b));
        recent.sort_by(|a, b| compare_updated_desc_then_id(a, b));

        PartitionedSessions {
            pinned,
            active,
            recent,
        }
    }

    /// Preserves the active selection if still visible; otherwise selects the top partitioned item.
    pub fn select_default_session(&mut self) {
        if let Some(current_id) = self.selected_session_id.as_deref()
            && self
                .filtered_sessions()
                .iter()
                .any(|session| session.id == current_id)
        {
            return;
        }

        let next_id = {
            let partitioned = self.partitioned_sessions();
            partitioned
                .pinned
                .first()
                .or_else(|| partitioned.active.first())
                .or_else(|| partitioned.recent.first())
                .map(|session| session.id.clone())
        };

        if self.selected_session_id != next_id {
            self.selected_session_id = next_id;
            self.visible_message_limit = DEFAULT_VISIBLE_MESSAGES;
        }
    }

    /// Selects a session by ID and resets the message pagination limit when changing selection.
    pub fn select_session(&mut self, session_id: String) {
        if self.selected_session_id.as_deref() == Some(session_id.as_str()) {
            return;
        }
        self.selected_session_id = Some(session_id);
        self.visible_message_limit = DEFAULT_VISIBLE_MESSAGES;
    }

    /// Returns the currently selected session from the snapshot, if any.
    pub fn active_session(&self) -> Option<&Session> {
        let session_id = self.selected_session_id.as_deref()?;
        self.snapshot
            .sessions
            .iter()
            .find(|session| session.id == session_id)
    }

    /// Caches loaded chat messages for a session ID.
    pub fn set_messages(&mut self, session_id: String, messages: Vec<ChatMessage>) {
        self.messages_by_session.insert(session_id, messages);
    }

    /// Returns `(tail_slice, hidden_older_count)` for the currently selected session.
    pub fn visible_messages(&self) -> (&[ChatMessage], usize) {
        let Some(session_id) = self.selected_session_id.as_deref() else {
            return (&[], 0);
        };
        let Some(messages) = self.messages_by_session.get(session_id) else {
            return (&[], 0);
        };
        let visible_count = self.visible_message_limit.min(messages.len());
        let start = messages.len().saturating_sub(visible_count);
        let tail = &messages[start..];
        let hidden_older = messages.len().saturating_sub(tail.len());
        (tail, hidden_older)
    }

    /// Expands the visible message window by `DEFAULT_VISIBLE_MESSAGES` with saturating addition.
    pub fn load_more_messages(&mut self) {
        self.visible_message_limit = self
            .visible_message_limit
            .saturating_add(DEFAULT_VISIBLE_MESSAGES);
    }

    /// Sets the selected project filter and updates the default session selection.
    pub fn select_project(&mut self, project: Option<String>) {
        self.selected_project = project;
        self.select_default_session();
    }

    /// Toggles a lifecycle filter chip and updates the default session selection.
    pub fn toggle_lifecycle(&mut self, lc: SessionLifecycleState) {
        if self.selected_lifecycle == Some(lc) {
            self.selected_lifecycle = None;
        } else {
            self.selected_lifecycle = Some(lc);
        }
        self.select_default_session();
    }

    /// Toggles a label filter chip and updates the default session selection.
    pub fn toggle_label(&mut self, label_id: String) {
        if self.selected_label_id.as_deref() == Some(label_id.as_str()) {
            self.selected_label_id = None;
        } else {
            self.selected_label_id = Some(label_id);
        }
        self.select_default_session();
    }

    /// Toggles the running/waiting-permission quick filter and reconciles selection.
    pub fn toggle_only_active(&mut self) {
        self.only_active = !self.only_active;
        self.select_default_session();
    }

    /// Toggles sidebar visibility.
    pub fn toggle_sidebar(&mut self) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
    }

    /// Clears all active filters and reconciles the default session selection.
    pub fn clear_filters(&mut self) {
        self.selected_project = None;
        self.selected_lifecycle = None;
        self.selected_label_id = None;
        self.only_active = false;
        self.select_default_session();
    }

    /// Toggles per-message thinking block expansion (acting as an override when global thinking is on).
    pub fn toggle_thinking(&mut self, message_id: &str) {
        toggle_set_entry(&mut self.expanded_thinking, message_id);
    }

    /// Toggles per-message tool argument expansion.
    pub fn toggle_tool(&mut self, message_id: &str) {
        toggle_set_entry(&mut self.expanded_tools, message_id);
    }

    /// Flips global thinking visibility and clears per-message overrides so all blocks match.
    pub fn toggle_all_thinking(&mut self) {
        self.show_all_thinking = !self.show_all_thinking;
        self.expanded_thinking.clear();
    }

    /// Returns whether a message's thinking block should currently be rendered expanded.
    pub fn is_thinking_expanded(&self, message_id: &str) -> bool {
        self.show_all_thinking ^ self.expanded_thinking.contains(message_id)
    }

    /// Returns whether a message's tool call details should currently be rendered expanded.
    pub fn is_tool_expanded(&self, message_id: &str) -> bool {
        self.expanded_tools.contains(message_id)
    }

    /// Flattens the filtered/partitioned inbox into a cached row list for virtualized `gpui::list`.
    pub fn build_inbox_rows(&self) -> Vec<InboxRow> {
        let index_by_id: HashMap<&str, usize> = self
            .snapshot
            .sessions
            .iter()
            .enumerate()
            .map(|(idx, sess)| (sess.id.as_str(), idx))
            .collect();

        let partitioned = self.partitioned_sessions();
        let sections = [
            ("Đã ghim", "pin", &partitioned.pinned),
            ("Đang hoạt động", "act", &partitioned.active),
            ("Gần đây", "rec", &partitioned.recent),
        ];

        let mut rows = Vec::with_capacity(
            partitioned.pinned.len() + partitioned.active.len() + partitioned.recent.len() + 3,
        );
        let mut is_first_section = true;
        for (title, section_prefix, sessions) in sections {
            if sessions.is_empty() {
                continue;
            }
            rows.push(InboxRow::SectionHeader {
                title,
                count: sessions.len(),
                is_first: is_first_section,
            });
            is_first_section = false;
            for sess in sessions {
                if let Some(&session_index) = index_by_id.get(sess.id.as_str()) {
                    rows.push(InboxRow::Session {
                        section_prefix,
                        session_index,
                    });
                }
            }
        }
        rows
    }

    /// Flattens visible messages (plus optional `LoadMore` header) for virtualized `gpui::list`.
    pub fn build_chat_rows(&self) -> Vec<ChatRow> {
        let (visible, hidden_older) = self.visible_messages();
        if visible.is_empty() {
            return Vec::new();
        }
        let mut rows = Vec::with_capacity(visible.len() + usize::from(hidden_older > 0));
        if hidden_older > 0 {
            rows.push(ChatRow::LoadMore { hidden_older });
        }
        for offset in 0..visible.len() {
            rows.push(ChatRow::Message {
                message_index: hidden_older + offset,
            });
        }
        rows
    }

    fn project_scoped_sessions(&self) -> impl Iterator<Item = &Session> {
        let selected_key = self.selected_project.as_deref().map(normalize_project_key);
        self.snapshot.sessions.iter().filter(move |session| {
            selected_key
                .as_ref()
                .is_none_or(|key| normalize_project_key(&session.project_name) == *key)
        })
    }
}

/// Computes the `ListState::splice` range and replacement count when prepending older chat rows.
pub fn chat_load_more_splice(old_len: usize, new_len: usize) -> Option<(Range<usize>, usize)> {
    if old_len == 0 || new_len <= old_len {
        return None;
    }
    let added = new_len - old_len;
    Some((0..1, added.saturating_add(1)))
}

/// Formats a millisecond epoch timestamp relative to `now_ms` in concise Vietnamese units.
pub fn format_relative_time(timestamp_ms: i64, now_ms: i64) -> String {
    if timestamp_ms <= 0 {
        return String::new();
    }
    // Future timestamps clamp to 0 so clock skew renders as "Vừa xong".
    let diff_ms = now_ms.saturating_sub(timestamp_ms).max(0);
    if diff_ms < 60_000 {
        "Vừa xong".to_string()
    } else if diff_ms < 3_600_000 {
        format!("{}p", diff_ms / 60_000)
    } else if diff_ms < 86_400_000 {
        format!("{}g", diff_ms / 3_600_000)
    } else {
        format!("{} ngày", diff_ms / 86_400_000)
    }
}

fn normalize_project_key(name: &str) -> String {
    name.trim().to_lowercase()
}

fn is_session_active(session: &Session) -> bool {
    matches!(
        session.status,
        SessionStatus::Running | SessionStatus::WaitingPermission
    )
}

fn compare_updated_desc_then_id(a: &Session, b: &Session) -> Ordering {
    b.updated_at_ms
        .cmp(&a.updated_at_ms)
        .then_with(|| a.id.cmp(&b.id))
}

fn toggle_set_entry(set: &mut HashSet<String>, key: &str) {
    if !set.remove(key) {
        set.insert(key.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::models::{
        ChatMessage, Project, Session, SessionLabel, SessionLifecycleState, SessionStatus,
        WorkspaceSnapshot,
    };

    fn make_session(id: &str) -> Session {
        Session {
            id: id.to_string(),
            ..Session::default()
        }
    }

    fn make_message(id: &str, session_id: &str, step_index: i64) -> ChatMessage {
        ChatMessage {
            id: id.to_string(),
            session_id: session_id.to_string(),
            step_index,
            role: "assistant".to_string(),
            content: format!("message {step_index}"),
            ..ChatMessage::default()
        }
    }

    #[test]
    fn projects_lifecycle_and_label_counts_scope_to_selected_project() {
        let label_bug = SessionLabel {
            id: "l1".into(),
            name: "Bug".into(),
            color: "red".into(),
        };
        let label_feat = SessionLabel {
            id: "l2".into(),
            name: "Feature".into(),
            color: "blue".into(),
        };

        let mut s1 = make_session("s1");
        s1.project_name = "alpha".into();
        s1.lifecycle_state = SessionLifecycleState::Active;
        s1.label_ids = vec!["l1".into(), "l2".into()];

        let mut s2 = make_session("s2");
        s2.project_name = "Alpha".into();
        s2.lifecycle_state = SessionLifecycleState::OnHold;
        s2.label_ids = vec!["l1".into()];

        let mut s3 = make_session("s3");
        s3.project_name = "Gamma".into();
        s3.lifecycle_state = SessionLifecycleState::Complete;
        s3.label_ids = vec!["l2".into()];

        let mut s4 = make_session("s4");
        s4.project_name = "   ".into();
        s4.lifecycle_state = SessionLifecycleState::Dropped;
        s4.label_ids = vec!["l1".into()];

        let snapshot = WorkspaceSnapshot {
            projects: vec![
                Project {
                    id: "p-beta".into(),
                    name: "Beta".into(),
                    ..Project::default()
                },
                Project {
                    id: "p-alpha".into(),
                    name: "Alpha".into(),
                    ..Project::default()
                },
            ],
            labels: vec![label_bug.clone(), label_feat.clone()],
            groups: Vec::new(),
            sessions: vec![s1, s2, s3, s4],
            warnings: Vec::new(),
        };

        let mut state = WorkspaceState::new(snapshot);
        assert!(!state.has_active_filters());

        assert_eq!(
            state.project_entries(),
            vec![
                ProjectEntry {
                    name: "Alpha".into(),
                    session_count: 2,
                },
                ProjectEntry {
                    name: "Beta".into(),
                    session_count: 0,
                },
                ProjectEntry {
                    name: "Gamma".into(),
                    session_count: 1,
                },
            ]
        );

        assert_eq!(
            state.lifecycle_counts(),
            [
                (SessionLifecycleState::Active, 1),
                (SessionLifecycleState::OnHold, 1),
                (SessionLifecycleState::Complete, 1),
                (SessionLifecycleState::Dropped, 1),
            ]
        );

        assert_eq!(
            state.label_counts(),
            vec![(&label_bug, 3), (&label_feat, 2)]
        );

        state.select_project(Some("ALPHA".into()));
        assert!(state.has_active_filters());
        assert_eq!(
            state.lifecycle_counts(),
            [
                (SessionLifecycleState::Active, 1),
                (SessionLifecycleState::OnHold, 1),
                (SessionLifecycleState::Complete, 0),
                (SessionLifecycleState::Dropped, 0),
            ]
        );
        assert_eq!(
            state.label_counts(),
            vec![(&label_bug, 2), (&label_feat, 1)]
        );
        let filtered_ids: Vec<&str> = state
            .filtered_sessions()
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(filtered_ids, vec!["s1", "s2"]);

        state.select_project(None);
        assert!(!state.has_active_filters());
        assert_eq!(
            state.lifecycle_counts(),
            [
                (SessionLifecycleState::Active, 1),
                (SessionLifecycleState::OnHold, 1),
                (SessionLifecycleState::Complete, 1),
                (SessionLifecycleState::Dropped, 1),
            ]
        );
    }

    #[test]
    fn partitions_pinned_active_and_recent_in_descending_order_and_selects_default() {
        let mut pin_old = make_session("pin-old");
        pin_old.pinned_at_ms = Some(100);
        pin_old.updated_at_ms = 999;
        pin_old.status = SessionStatus::Running;

        let mut pin_new = make_session("pin-new");
        pin_new.pinned_at_ms = Some(200);
        pin_new.updated_at_ms = 100;
        pin_new.status = SessionStatus::Idle;

        let mut pin_tie_b = make_session("b");
        pin_tie_b.pinned_at_ms = Some(150);
        pin_tie_b.updated_at_ms = 500;

        let mut pin_tie_a = make_session("a");
        pin_tie_a.pinned_at_ms = Some(150);
        pin_tie_a.updated_at_ms = 500;

        let mut pin_tie_hi_upd = make_session("pin-tie-hi-upd");
        pin_tie_hi_upd.pinned_at_ms = Some(150);
        pin_tie_hi_upd.updated_at_ms = 600;

        let mut act_run = make_session("act-run");
        act_run.status = SessionStatus::Running;
        act_run.updated_at_ms = 300;

        let mut act_wait = make_session("act-wait");
        act_wait.status = SessionStatus::WaitingPermission;
        act_wait.updated_at_ms = 400;

        let mut rec_idle = make_session("rec-idle");
        rec_idle.status = SessionStatus::Idle;
        rec_idle.updated_at_ms = 250;

        let mut rec_err = make_session("rec-err");
        rec_err.status = SessionStatus::Error;
        rec_err.updated_at_ms = 350;

        let snapshot = WorkspaceSnapshot {
            sessions: vec![
                pin_old,
                rec_idle,
                act_run,
                pin_tie_b,
                rec_err,
                pin_new,
                act_wait,
                pin_tie_a,
                pin_tie_hi_upd,
            ],
            ..WorkspaceSnapshot::default()
        };

        let mut state = WorkspaceState::new(snapshot);
        {
            let part = state.partitioned_sessions();
            let pinned_ids: Vec<&str> = part.pinned.iter().map(|s| s.id.as_str()).collect();
            let active_ids: Vec<&str> = part.active.iter().map(|s| s.id.as_str()).collect();
            let recent_ids: Vec<&str> = part.recent.iter().map(|s| s.id.as_str()).collect();

            assert_eq!(
                pinned_ids,
                vec!["pin-new", "pin-tie-hi-upd", "a", "b", "pin-old"]
            );
            assert_eq!(active_ids, vec!["act-wait", "act-run"]);
            assert_eq!(recent_ids, vec!["rec-err", "rec-idle"]);
        }

        assert_eq!(state.selected_session_id.as_deref(), Some("pin-new"));
        assert_eq!(
            state.active_session().map(|s| s.id.as_str()),
            Some("pin-new")
        );

        state.select_session("act-run".into());
        state.toggle_only_active();
        assert_eq!(state.selected_session_id.as_deref(), Some("act-run"));

        state.clear_filters();
        assert_eq!(state.selected_session_id.as_deref(), Some("act-run"));

        // Replace snapshot without pinned sessions -> picks first active
        let mut s_act = make_session("s-act");
        s_act.status = SessionStatus::WaitingPermission;
        s_act.updated_at_ms = 50;
        let mut s_rec = make_session("s-rec");
        s_rec.status = SessionStatus::Idle;
        s_rec.updated_at_ms = 100;

        state.set_messages("act-run".into(), vec![make_message("m1", "act-run", 1)]);
        state.load_error = Some("stale".into());
        state.replace_snapshot(WorkspaceSnapshot {
            sessions: vec![s_rec.clone(), s_act],
            ..WorkspaceSnapshot::default()
        });
        assert!(state.messages_by_session.is_empty());
        assert!(state.load_error.is_none());
        assert_eq!(state.selected_session_id.as_deref(), Some("s-act"));

        // Replace snapshot with only recent -> picks recent; then empty -> None
        state.replace_snapshot(WorkspaceSnapshot {
            sessions: vec![s_rec],
            ..WorkspaceSnapshot::default()
        });
        assert_eq!(state.selected_session_id.as_deref(), Some("s-rec"));

        state.replace_snapshot(WorkspaceSnapshot::default());
        assert_eq!(state.selected_session_id, None);
        assert!(state.active_session().is_none());

        let err_state = WorkspaceState::from_error("disk error".into());
        assert_eq!(err_state.load_error.as_deref(), Some("disk error"));
        assert!(err_state.snapshot.sessions.is_empty());
        assert_eq!(err_state.selected_session_id, None);
    }

    #[test]
    fn message_pagination_slices_tail_and_loads_more_with_saturation() {
        let s1 = make_session("s1");
        let s2 = make_session("s2");
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1, s2],
            ..WorkspaceSnapshot::default()
        });

        assert_eq!(state.visible_messages(), (&[][..], 0));
        assert_eq!(state.visible_message_limit, DEFAULT_VISIBLE_MESSAGES);

        let msgs: Vec<ChatMessage> = (0..75)
            .map(|i| make_message(&format!("m{i}"), "s1", i))
            .collect();
        state.set_messages("s1".into(), msgs);

        let (slice, hidden) = state.visible_messages();
        assert_eq!(slice.len(), 30);
        assert_eq!(slice[0].id, "m45");
        assert_eq!(slice[29].id, "m74");
        assert_eq!(hidden, 45);

        state.load_more_messages();
        assert_eq!(state.visible_message_limit, 60);
        let (slice, hidden) = state.visible_messages();
        assert_eq!(slice.len(), 60);
        assert_eq!(slice[0].id, "m15");
        assert_eq!(hidden, 15);

        state.load_more_messages();
        assert_eq!(state.visible_message_limit, 90);
        let (slice, hidden) = state.visible_messages();
        assert_eq!(slice.len(), 75);
        assert_eq!(slice[0].id, "m0");
        assert_eq!(hidden, 0);

        // Selecting same session preserves limit; selecting a different one resets to 30
        state.select_session("s1".into());
        assert_eq!(state.visible_message_limit, 90);
        state.select_session("s2".into());
        assert_eq!(state.visible_message_limit, DEFAULT_VISIBLE_MESSAGES);
        assert_eq!(state.visible_messages(), (&[][..], 0));

        // Saturation check at usize::MAX
        state.visible_message_limit = usize::MAX - 5;
        state.load_more_messages();
        assert_eq!(state.visible_message_limit, usize::MAX);
    }

    #[test]
    fn toggles_filters_thinking_tools_and_formats_relative_time() {
        let mut s1 = make_session("s1");
        s1.project_name = "p1".into();
        s1.lifecycle_state = SessionLifecycleState::OnHold;
        s1.label_ids = vec!["lbl-a".into()];
        s1.status = SessionStatus::Running;

        let mut s2 = make_session("s2");
        s2.project_name = "p2".into();
        s2.lifecycle_state = SessionLifecycleState::Complete;
        s2.status = SessionStatus::Idle;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1, s2],
            ..WorkspaceSnapshot::default()
        });

        assert!(!state.sidebar_collapsed);
        state.toggle_sidebar();
        assert!(state.sidebar_collapsed);
        state.toggle_sidebar();
        assert!(!state.sidebar_collapsed);

        state.toggle_lifecycle(SessionLifecycleState::OnHold);
        assert_eq!(
            state.selected_lifecycle,
            Some(SessionLifecycleState::OnHold)
        );
        assert!(state.has_active_filters());
        state.toggle_lifecycle(SessionLifecycleState::Complete);
        assert_eq!(
            state.selected_lifecycle,
            Some(SessionLifecycleState::Complete)
        );
        state.toggle_lifecycle(SessionLifecycleState::Complete);
        assert_eq!(state.selected_lifecycle, None);

        state.toggle_label("lbl-a".into());
        assert_eq!(state.selected_label_id.as_deref(), Some("lbl-a"));
        state.toggle_label("lbl-b".into());
        assert_eq!(state.selected_label_id.as_deref(), Some("lbl-b"));
        state.toggle_label("lbl-b".into());
        assert_eq!(state.selected_label_id, None);
        state.toggle_label("lbl-a".into());
        assert_eq!(state.selected_label_id.as_deref(), Some("lbl-a"));

        state.toggle_only_active();
        assert!(state.only_active);
        state.select_project(Some("p2".into()));
        assert!(state.filtered_sessions().is_empty());
        assert_eq!(state.selected_session_id, None);

        state.clear_filters();
        assert!(!state.has_active_filters());
        assert!(!state.only_active);
        assert_eq!(state.selected_project, None);
        assert_eq!(state.selected_lifecycle, None);
        assert_eq!(state.selected_label_id, None);
        assert_eq!(state.selected_session_id.as_deref(), Some("s1"));

        // Thinking toggles (individual + global XOR override)
        assert!(!state.is_thinking_expanded("m1"));
        state.toggle_thinking("m1");
        assert!(state.is_thinking_expanded("m1"));
        state.toggle_thinking("m1");
        assert!(!state.is_thinking_expanded("m1"));

        state.toggle_thinking("m1");
        state.toggle_all_thinking();
        assert!(state.show_all_thinking);
        assert!(state.expanded_thinking.is_empty());
        assert!(state.is_thinking_expanded("m1"));
        assert!(state.is_thinking_expanded("m2"));

        state.toggle_thinking("m1");
        assert!(!state.is_thinking_expanded("m1"));
        assert!(state.is_thinking_expanded("m2"));

        state.toggle_all_thinking();
        assert!(!state.show_all_thinking);
        assert!(!state.is_thinking_expanded("m1"));
        assert!(!state.is_thinking_expanded("m2"));

        // Tool toggles
        assert!(!state.is_tool_expanded("t1"));
        state.toggle_tool("t1");
        assert!(state.is_tool_expanded("t1"));
        state.toggle_tool("t1");
        assert!(!state.is_tool_expanded("t1"));

        // Relative time formatting
        let now = 1_700_000_000_000_i64;
        assert_eq!(format_relative_time(0, now), "");
        assert_eq!(format_relative_time(-10, now), "");
        assert_eq!(format_relative_time(now + 5_000, now), "Vừa xong");
        assert_eq!(format_relative_time(now - 45_000, now), "Vừa xong");
        assert_eq!(format_relative_time(now - 5 * 60_000, now), "5p");
        assert_eq!(format_relative_time(now - 2 * 3_600_000, now), "2g");
        assert_eq!(format_relative_time(now - 3 * 86_400_000, now), "3 ngày");
    }

    #[test]
    fn builds_flattened_inbox_and_chat_rows_and_load_more_splice() {
        let mut s_pin = make_session("s_pin");
        s_pin.project_name = "Alpha".into();
        s_pin.status = SessionStatus::Idle;
        s_pin.updated_at_ms = 100;
        s_pin.pinned_at_ms = Some(900);

        let mut s_act = make_session("s_act");
        s_act.project_name = "Alpha".into();
        s_act.status = SessionStatus::Running;
        s_act.updated_at_ms = 200;

        let mut s_rec = make_session("s_rec");
        s_rec.project_name = "Alpha".into();
        s_rec.status = SessionStatus::Idle;
        s_rec.updated_at_ms = 300;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s_rec, s_pin, s_act],
            ..WorkspaceSnapshot::default()
        });

        let inbox_rows = state.build_inbox_rows();
        assert_eq!(
            inbox_rows,
            vec![
                InboxRow::SectionHeader {
                    title: "Đã ghim",
                    count: 1,
                    is_first: true,
                },
                InboxRow::Session {
                    section_prefix: "pin",
                    session_index: 1,
                },
                InboxRow::SectionHeader {
                    title: "Đang hoạt động",
                    count: 1,
                    is_first: false,
                },
                InboxRow::Session {
                    section_prefix: "act",
                    session_index: 2,
                },
                InboxRow::SectionHeader {
                    title: "Gần đây",
                    count: 1,
                    is_first: false,
                },
                InboxRow::Session {
                    section_prefix: "rec",
                    session_index: 0,
                },
            ]
        );

        let msgs: Vec<ChatMessage> = (0..40)
            .map(|i| make_message(&format!("m{i}"), "s_pin", i))
            .collect();
        state.set_messages("s_pin".to_string(), msgs);

        let rows_before = state.build_chat_rows();
        assert_eq!(rows_before.len(), 31);
        assert_eq!(rows_before[0], ChatRow::LoadMore { hidden_older: 10 });
        assert_eq!(rows_before[1], ChatRow::Message { message_index: 10 });
        assert_eq!(rows_before[30], ChatRow::Message { message_index: 39 });

        state.load_more_messages();
        let rows_after = state.build_chat_rows();
        assert_eq!(rows_after.len(), 40);
        assert_eq!(rows_after[0], ChatRow::Message { message_index: 0 });
        assert_eq!(rows_after[10], ChatRow::Message { message_index: 10 });

        assert_eq!(chat_load_more_splice(31, 40), Some((0..1, 10)));
        assert_eq!(chat_load_more_splice(31, 61), Some((0..1, 31)));
        assert_eq!(chat_load_more_splice(10, 10), None);
    }
}
