use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;

use agent_desk_core::acp::{AcpEvent, AcpUpdateKind, PendingPermissionInfo};
use agent_desk_core::gitdiff::{DiffFileSummary, SessionDiffSummary, SessionFileDiff};
use agent_desk_core::models::{
    AgentType, ChatMessage, Session, SessionLabel, SessionLifecycleState, SessionStatus,
    WorkspaceSnapshot,
};

/// Default number of most recent messages displayed per session before pagination.
pub const DEFAULT_VISIBLE_MESSAGES: usize = 30;
const SYNTHETIC_TITLE_MAX_CHARS: usize = 80;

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
    StreamingTurn,
}

/// Active display mode for Column 3 (Chat stream vs Git diff viewer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChatViewMode {
    #[default]
    Chat,
    #[allow(dead_code)]
    Diff,
}

/// File scope filter for the session Git diff viewer.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiffFilter {
    #[default]
    Task,
    All,
}

/// Per-session cached Git diff summary, lazy file patches, expansion state, and generation guards.
#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub struct SessionDiffState {
    pub summary: Option<SessionDiffSummary>,
    pub loading: bool,
    pub error: Option<String>,
    pub filter: DiffFilter,
    pub expanded_files: HashSet<String>,
    pub file_loading: HashSet<String>,
    pub file_patches: HashMap<String, SessionFileDiff>,
    pub file_errors: HashMap<String, String>,
    pub summary_generation: u64,
    pub file_generations: HashMap<String, u64>,
}

/// Flattened virtualized row entry for the Git Diff Viewer `gpui::list`.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffRow {
    SummaryBar,
    InlineError(String),
    TruncatedSummary {
        shown: usize,
        total: usize,
    },
    FilterBar {
        task_count: usize,
        all_count: usize,
        active_filter: DiffFilter,
    },
    EmptyState(&'static str),
    FileHeader {
        path: String,
    },
    FileStatus {
        path: String,
        message: String,
        is_error: bool,
    },
    HunkHeader {
        path: String,
        header: String,
    },
    DiffLine {
        path: String,
        hunk_idx: usize,
        line_idx: usize,
    },
    FileTruncated {
        path: String,
    },
}

/// Live local ACP turn being streamed before the disk transcript refreshes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamingTurn {
    pub user_prompt: String,
    pub assistant_text: String,
    pub thinking_text: String,
    pub activity: String,
    pub started_at_ms: i64,
}

/// Draft state for starting a brand-new Antigravity session in Column 3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSessionDraft {
    pub project_name: String,
    pub workspace_path: String,
    pub submitting: bool,
}

/// Composer input eligibility derived from draft mode, active session metadata, and local turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerEligibility {
    Enabled,
    DisabledNonAntigravity,
    DisabledMultiAgent,
    DisabledBusyLocalTurn,
    DisabledNoWorkspacePath,
    DisabledCreatingSession,
}

/// UI invalidation and follow-up effects produced by applying an [`AcpEvent`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpUiEffect {
    pub inbox_changed: bool,
    pub chat_reset: bool,
    pub chat_tail_updated: bool,
    pub reload_workspace: bool,
    pub reload_session_id: Option<String>,
    pub restore_prompt: Option<String>,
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
    pub streaming_turns: HashMap<String, StreamingTurn>,
    pub pending_permissions: HashMap<String, PendingPermissionInfo>,
    pub synthetic_sessions: HashMap<String, Session>,
    pub session_errors: HashMap<String, String>,
    pub new_session_draft: Option<NewSessionDraft>,
    #[allow(dead_code)]
    pub chat_view_mode: ChatViewMode,
    pub diff_by_session: HashMap<String, SessionDiffState>,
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
            streaming_turns: HashMap::new(),
            pending_permissions: HashMap::new(),
            synthetic_sessions: HashMap::new(),
            session_errors: HashMap::new(),
            new_session_draft: None,
            chat_view_mode: ChatViewMode::Chat,
            diff_by_session: HashMap::new(),
        }
    }

    /// Replaces the snapshot, preserves live ACP state and undiscovered synthetic sessions,
    /// clears cached messages and load errors, and reconciles selection.
    pub fn replace_snapshot(&mut self, mut snapshot: WorkspaceSnapshot) {
        let disk_ids: HashSet<String> = snapshot
            .sessions
            .iter()
            .map(|session| session.id.clone())
            .collect();
        self.synthetic_sessions
            .retain(|id, _| !disk_ids.contains(id));

        if !self.synthetic_sessions.is_empty() {
            snapshot
                .sessions
                .extend(self.synthetic_sessions.values().cloned());
            snapshot.sessions.sort_by(compare_updated_desc_then_id);
        }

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
                if self.only_active && !is_status_active(self.effective_session_status(session)) {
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
            } else if is_status_active(self.effective_session_status(session)) {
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

    /// Selects a session by ID, exits any active draft, and resets pagination when changing selection.
    pub fn select_session(&mut self, session_id: String) {
        self.new_session_draft = None;
        if self.selected_session_id.as_deref() == Some(session_id.as_str()) {
            return;
        }
        self.selected_session_id = Some(session_id);
        self.visible_message_limit = DEFAULT_VISIBLE_MESSAGES;
    }

    /// Computes live display status with priority: `WaitingPermission` > local `Running` > `Error` > disk status.
    pub fn effective_session_status(&self, session: &Session) -> SessionStatus {
        if self
            .pending_permissions
            .values()
            .any(|perm| perm.session_id == session.id)
        {
            SessionStatus::WaitingPermission
        } else if self.streaming_turns.contains_key(&session.id) {
            SessionStatus::Running
        } else if self.session_errors.contains_key(&session.id) {
            SessionStatus::Error
        } else {
            session.status
        }
    }

    /// Returns the live streaming turn for the currently displayed session, if any.
    pub fn active_streaming_turn(&self) -> Option<&StreamingTurn> {
        if self.new_session_draft.is_some() {
            return None;
        }
        let session_id = self.selected_session_id.as_deref()?;
        self.streaming_turns.get(session_id)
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

    /// Flattens visible messages (plus optional `LoadMore` header and live `StreamingTurn`) for virtualized `gpui::list`.
    pub fn build_chat_rows(&self) -> Vec<ChatRow> {
        let (visible, hidden_older) = self.visible_messages();
        let has_streaming = self.active_streaming_turn().is_some();
        if visible.is_empty() && !has_streaming {
            return Vec::new();
        }
        let mut rows = Vec::with_capacity(
            visible.len() + usize::from(hidden_older > 0) + usize::from(has_streaming),
        );
        if hidden_older > 0 {
            rows.push(ChatRow::LoadMore { hidden_older });
        }
        for offset in 0..visible.len() {
            rows.push(ChatRow::Message {
                message_index: hidden_older + offset,
            });
        }
        if has_streaming {
            rows.push(ChatRow::StreamingTurn);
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

impl WorkspaceState {
    /// Opens a new-session draft while preserving `selected_session_id` so cancelling returns cleanly.
    /// If a draft is already submitting, preserves it unchanged so Composer stays locked mid-flight.
    pub fn begin_new_session_draft(&mut self) -> Result<(), String> {
        if self
            .new_session_draft
            .as_ref()
            .is_some_and(|draft| draft.submitting)
        {
            return Ok(());
        }

        let resolved = self
            .resolve_selected_project_workspace()
            .or_else(|| self.resolve_active_session_workspace())
            .or_else(|| self.resolve_first_project_workspace());

        let Some((project_name, workspace_path)) = resolved else {
            return Err("Không tìm thấy workspace path hợp lệ để tạo phiên mới.".to_string());
        };

        self.new_session_draft = Some(NewSessionDraft {
            project_name,
            workspace_path,
            submitting: false,
        });
        self.chat_view_mode = ChatViewMode::Chat;
        Ok(())
    }

    /// Cancels the active new-session draft, clears any draft error, and returns Column 3 to the previously selected session.
    pub fn cancel_new_session_draft(&mut self) {
        self.new_session_draft = None;
        self.load_error = None;
    }

    /// Marks the active new-session draft as currently submitting to `AcpManager` and clears any prior error.
    pub fn mark_draft_submitting(&mut self) {
        if let Some(draft) = &mut self.new_session_draft {
            draft.submitting = true;
            self.load_error = None;
        }
    }

    /// Returns `true` when this local `AgentDesk` instance currently owns an active ACP turn for `session_id`.
    pub fn is_local_turn_active(&self, session_id: &str) -> bool {
        self.streaming_turns.contains_key(session_id)
    }

    /// Returns `true` when disk state reports `Running` without a local ACP turn active in this app.
    pub fn has_external_running_status(&self, session: &Session) -> bool {
        !self.is_local_turn_active(&session.id) && session.status == SessionStatus::Running
    }

    /// Evaluates whether the Composer can currently submit a prompt.
    pub fn composer_eligibility(&self) -> ComposerEligibility {
        if let Some(draft) = &self.new_session_draft {
            if draft.submitting {
                ComposerEligibility::DisabledCreatingSession
            } else if draft.workspace_path.trim().is_empty() {
                ComposerEligibility::DisabledNoWorkspacePath
            } else {
                ComposerEligibility::Enabled
            }
        } else if let Some(session) = self.active_session() {
            if session.agent_type != AgentType::Antigravity {
                ComposerEligibility::DisabledNonAntigravity
            } else if session.is_multi_agent {
                ComposerEligibility::DisabledMultiAgent
            } else if self.is_local_turn_active(&session.id) {
                ComposerEligibility::DisabledBusyLocalTurn
            } else if session.workspace_path.trim().is_empty() {
                ComposerEligibility::DisabledNoWorkspacePath
            } else {
                ComposerEligibility::Enabled
            }
        } else {
            ComposerEligibility::DisabledNoWorkspacePath
        }
    }

    /// Returns pending permission requests for the active session, sorted by `created_at_ms` ASC then `id` ASC.
    pub fn pending_permissions_for_active(&self) -> Vec<&PendingPermissionInfo> {
        if self.new_session_draft.is_some() {
            return Vec::new();
        }
        let Some(session_id) = self.selected_session_id.as_deref() else {
            return Vec::new();
        };
        let mut perms: Vec<&PendingPermissionInfo> = self
            .pending_permissions
            .values()
            .filter(|perm| perm.session_id == session_id)
            .collect();
        perms.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        perms
    }

    /// Returns the latest ACP error recorded for the currently displayed session, if any.
    pub fn active_session_error(&self) -> Option<&str> {
        if self.new_session_draft.is_some() {
            return None;
        }
        let session_id = self.selected_session_id.as_deref()?;
        self.session_errors.get(session_id).map(String::as_str)
    }

    /// Applies an [`AcpEvent`] from `AcpManager` and returns which UI surfaces need updating.
    pub fn apply_acp_event(&mut self, event: AcpEvent, now_ms: i64) -> AcpUiEffect {
        let mut effect = AcpUiEffect::default();

        match event {
            AcpEvent::SessionCreated {
                session_id,
                workspace_path,
                project_name,
                prompt,
            } => {
                let resolved_project = {
                    let trimmed = project_name.trim();
                    if trimmed.is_empty() {
                        project_name_from_path(&workspace_path)
                    } else {
                        trimmed.to_string()
                    }
                };
                let synthetic = Session {
                    id: session_id.clone(),
                    agent_type: AgentType::Antigravity,
                    workspace_path,
                    project_name: resolved_project,
                    title: title_from_prompt(&prompt),
                    status: SessionStatus::Running,
                    lifecycle_state: SessionLifecycleState::Active,
                    updated_at_ms: now_ms,
                    ..Session::default()
                };

                self.synthetic_sessions
                    .insert(session_id.clone(), synthetic.clone());
                if !self
                    .snapshot
                    .sessions
                    .iter()
                    .any(|session| session.id == session_id)
                {
                    self.snapshot.sessions.push(synthetic);
                    self.snapshot.sessions.sort_by(compare_updated_desc_then_id);
                }

                self.session_errors.remove(&session_id);
                self.streaming_turns.insert(
                    session_id.clone(),
                    StreamingTurn {
                        user_prompt: prompt,
                        assistant_text: String::new(),
                        thinking_text: String::new(),
                        activity: String::new(),
                        started_at_ms: now_ms,
                    },
                );

                if self.new_session_draft.is_some() {
                    self.new_session_draft = None;
                    self.load_error = None;
                    self.selected_session_id = Some(session_id);
                    self.visible_message_limit = DEFAULT_VISIBLE_MESSAGES;
                    effect.chat_reset = true;
                } else if self.is_active_chat_session(&session_id) {
                    effect.chat_reset = true;
                }
                effect.inbox_changed = true;
            }
            AcpEvent::SessionCreateFailed {
                workspace_path: _,
                prompt,
                error,
            } => {
                if let Some(draft) = &mut self.new_session_draft {
                    draft.submitting = false;
                }
                self.load_error = Some(error);
                effect.restore_prompt = Some(prompt);
            }
            AcpEvent::TurnStarted { session_id, prompt } => {
                self.session_errors.remove(&session_id);
                self.update_synthetic_session_status(&session_id, SessionStatus::Running, now_ms);
                self.streaming_turns.insert(
                    session_id.clone(),
                    StreamingTurn {
                        user_prompt: prompt,
                        assistant_text: String::new(),
                        thinking_text: String::new(),
                        activity: String::new(),
                        started_at_ms: now_ms,
                    },
                );
                effect.inbox_changed = true;
                if self.is_active_chat_session(&session_id) {
                    effect.chat_reset = true;
                }
            }
            AcpEvent::Update {
                session_id,
                kind,
                text,
            } => {
                if let Some(turn) = self.streaming_turns.get_mut(&session_id) {
                    match kind {
                        AcpUpdateKind::AgentMessageChunk => turn.assistant_text.push_str(&text),
                        AcpUpdateKind::AgentThoughtChunk => turn.thinking_text.push_str(&text),
                        AcpUpdateKind::ToolActivity => turn.activity = text,
                        AcpUpdateKind::OtherSummary => {
                            if !text.is_empty() {
                                turn.activity = text;
                            }
                        }
                    }
                    if self.is_active_chat_session(&session_id) {
                        effect.chat_tail_updated = true;
                    }
                }
            }
            AcpEvent::PermissionRequested(info) => {
                self.pending_permissions.insert(info.id.clone(), info);
                effect.inbox_changed = true;
            }
            AcpEvent::PermissionResolved {
                perm_id,
                session_id: _,
            } => {
                self.pending_permissions.remove(&perm_id);
                effect.inbox_changed = true;
            }
            AcpEvent::TurnCompleted {
                session_id,
                cancelled: _,
                error,
            } => {
                self.streaming_turns.remove(&session_id);
                self.pending_permissions
                    .retain(|_, perm| perm.session_id != session_id);
                self.invalidate_session_diff(&session_id);

                let final_synth_status = if error.is_some() {
                    SessionStatus::Error
                } else {
                    SessionStatus::Idle
                };
                self.update_synthetic_session_status(&session_id, final_synth_status, now_ms);

                if let Some(err) = error {
                    self.session_errors.insert(session_id.clone(), err);
                }

                effect.inbox_changed = true;
                effect.reload_workspace = true;
                effect.reload_session_id = Some(session_id.clone());
                if self.is_active_chat_session(&session_id) {
                    effect.chat_reset = true;
                }
            }
            AcpEvent::ProcessExited { reason } => {
                if !self.streaming_turns.is_empty() || !self.pending_permissions.is_empty() {
                    let interrupted_ids: Vec<String> =
                        self.streaming_turns.keys().cloned().collect();
                    for sid in &interrupted_ids {
                        self.session_errors.insert(sid.clone(), reason.clone());
                        self.update_synthetic_session_status(sid, SessionStatus::Error, now_ms);
                    }
                    self.load_error = Some(reason);
                    self.streaming_turns.clear();
                    self.pending_permissions.clear();
                    effect.inbox_changed = true;
                    effect.chat_reset = true;
                    effect.reload_workspace = true;
                }
            }
        }

        effect
    }

    fn is_active_chat_session(&self, session_id: &str) -> bool {
        self.new_session_draft.is_none() && self.selected_session_id.as_deref() == Some(session_id)
    }

    fn update_synthetic_session_status(
        &mut self,
        session_id: &str,
        status: SessionStatus,
        now_ms: i64,
    ) {
        if let Some(synth) = self.synthetic_sessions.get_mut(session_id) {
            synth.status = status;
            synth.updated_at_ms = now_ms;
            if let Some(snap_session) = self
                .snapshot
                .sessions
                .iter_mut()
                .find(|session| session.id == session_id)
            {
                snap_session.status = status;
                snap_session.updated_at_ms = now_ms;
            }
        }
    }

    fn resolve_selected_project_workspace(&self) -> Option<(String, String)> {
        let selected_name = self.selected_project.as_deref()?;
        let selected_key = normalize_project_key(selected_name);
        if selected_key.is_empty() {
            return None;
        }
        if let Some(project) = self.snapshot.projects.iter().find(|project| {
            normalize_project_key(&project.name) == selected_key && !project.path.trim().is_empty()
        }) {
            return Some((
                project.name.trim().to_string(),
                project.path.trim().to_string(),
            ));
        }
        self.snapshot
            .sessions
            .iter()
            .find(|session| {
                normalize_project_key(&session.project_name) == selected_key
                    && !session.workspace_path.trim().is_empty()
            })
            .map(|session| {
                let name = session.project_name.trim();
                let display = if name.is_empty() {
                    selected_name.trim()
                } else {
                    name
                };
                (
                    display.to_string(),
                    session.workspace_path.trim().to_string(),
                )
            })
    }

    fn resolve_active_session_workspace(&self) -> Option<(String, String)> {
        let session = self.active_session()?;
        let workspace_path = session.workspace_path.trim();
        if workspace_path.is_empty() {
            return None;
        }
        let project_name = {
            let trimmed = session.project_name.trim();
            if trimmed.is_empty() {
                project_name_from_path(workspace_path)
            } else {
                trimmed.to_string()
            }
        };
        Some((project_name, workspace_path.to_string()))
    }

    fn resolve_first_project_workspace(&self) -> Option<(String, String)> {
        let project = self
            .snapshot
            .projects
            .iter()
            .find(|project| !project.path.trim().is_empty())?;
        let workspace_path = project.path.trim();
        let project_name = {
            let trimmed = project.name.trim();
            if trimmed.is_empty() {
                project_name_from_path(workspace_path)
            } else {
                trimmed.to_string()
            }
        };
        Some((project_name, workspace_path.to_string()))
    }
}

impl WorkspaceState {
    /// Switches Column 3 between Chat stream and Git diff viewer modes.
    #[allow(dead_code)]
    pub fn set_chat_view_mode(&mut self, mode: ChatViewMode) {
        self.chat_view_mode = mode;
    }

    /// Returns the cached Git diff state for the active session, or `None` when in draft mode or unselected.
    #[allow(dead_code)]
    pub fn active_diff_state(&self) -> Option<&SessionDiffState> {
        if self.new_session_draft.is_some() {
            return None;
        }
        let session_id = self.selected_session_id.as_deref()?;
        self.diff_by_session.get(session_id)
    }

    /// Returns `Some(total_files)` for the active session when its cached diff summary is a Git repo.
    #[allow(dead_code)]
    pub fn active_diff_file_count(&self) -> Option<usize> {
        let summary = self.active_diff_state()?.summary.as_ref()?;
        summary.is_git_repo.then_some(summary.total_files)
    }

    /// Resolves the effective diff filter, falling back to `All` when no task scope is available.
    #[allow(dead_code)]
    pub fn effective_diff_filter(
        summary: &SessionDiffSummary,
        requested: DiffFilter,
    ) -> DiffFilter {
        if !summary.has_task_filter {
            DiffFilter::All
        } else {
            requested
        }
    }

    /// Returns files from `summary` visible under the resolved diff filter.
    #[allow(dead_code)]
    pub fn visible_diff_files(
        summary: &SessionDiffSummary,
        requested: DiffFilter,
    ) -> Vec<&DiffFileSummary> {
        match Self::effective_diff_filter(summary, requested) {
            DiffFilter::Task => summary
                .files
                .iter()
                .filter(|file| file.touched_by_task)
                .collect(),
            DiffFilter::All => summary.files.iter().collect(),
        }
    }

    /// Updates the active session's requested diff filter, returning `true` if the value changed.
    #[allow(dead_code)]
    pub fn set_diff_filter(&mut self, filter: DiffFilter) -> bool {
        if self.new_session_draft.is_some() {
            return false;
        }
        let Some(session_id) = self.selected_session_id.clone() else {
            return false;
        };
        let diff = self.diff_by_session.entry(session_id).or_default();
        if diff.filter == filter {
            return false;
        }
        diff.filter = filter;
        true
    }

    /// Starts a summary load for `session_id`, bumping its generation and preserving any cached summary.
    #[allow(dead_code)]
    pub fn begin_diff_summary_load(&mut self, session_id: &str) -> u64 {
        let diff = self
            .diff_by_session
            .entry(session_id.to_string())
            .or_default();
        diff.summary_generation = diff.summary_generation.saturating_add(1);
        diff.loading = true;
        if diff.summary.is_none() {
            diff.error = None;
        }
        diff.summary_generation
    }

    /// Applies an async diff summary result if `generation` still matches; returns `false` if stale.
    #[allow(dead_code)]
    pub fn apply_diff_summary_result(
        &mut self,
        session_id: &str,
        generation: u64,
        result: Result<SessionDiffSummary, String>,
    ) -> bool {
        let Some(diff) = self.diff_by_session.get_mut(session_id) else {
            return false;
        };
        if diff.summary_generation != generation {
            return false;
        }
        diff.loading = false;
        match result {
            Ok(summary) => {
                let valid_paths: HashSet<&str> = summary
                    .files
                    .iter()
                    .map(|file| file.path.as_str())
                    .collect();
                diff.expanded_files
                    .retain(|path| valid_paths.contains(path.as_str()));
                diff.file_patches.clear();
                diff.file_errors.clear();
                diff.file_loading.clear();
                for file_gen in diff.file_generations.values_mut() {
                    *file_gen = file_gen.saturating_add(1);
                }
                diff.summary = Some(summary);
                diff.error = None;
            }
            Err(err) => {
                diff.error = Some(err);
            }
        }
        true
    }

    /// Toggles file expansion for `path` and returns `true` only when a lazy file diff load is needed.
    #[allow(dead_code)]
    pub fn toggle_diff_file(&mut self, session_id: &str, path: &str) -> bool {
        let diff = self
            .diff_by_session
            .entry(session_id.to_string())
            .or_default();
        if diff.expanded_files.remove(path) {
            return false;
        }
        diff.expanded_files.insert(path.to_string());
        let is_binary = diff
            .summary
            .as_ref()
            .and_then(|summary| summary.files.iter().find(|file| file.path == path))
            .is_some_and(|file| file.is_binary);
        !is_binary && !diff.file_patches.contains_key(path) && !diff.file_loading.contains(path)
    }

    /// Starts a lazy file diff load for `path`, bumping its per-file generation and clearing prior errors.
    #[allow(dead_code)]
    pub fn begin_diff_file_load(&mut self, session_id: &str, path: &str) -> u64 {
        let diff = self
            .diff_by_session
            .entry(session_id.to_string())
            .or_default();
        let generation = diff.file_generations.entry(path.to_string()).or_insert(0);
        *generation = generation.saturating_add(1);
        let current = *generation;
        diff.file_loading.insert(path.to_string());
        diff.file_errors.remove(path);
        current
    }

    /// Applies an async single-file diff result if `generation` still matches; returns `false` if stale.
    #[allow(dead_code)]
    pub fn apply_diff_file_result(
        &mut self,
        session_id: &str,
        path: &str,
        generation: u64,
        result: Result<SessionFileDiff, String>,
    ) -> bool {
        let Some(diff) = self.diff_by_session.get_mut(session_id) else {
            return false;
        };
        if diff.file_generations.get(path).copied() != Some(generation) {
            return false;
        }
        diff.file_loading.remove(path);
        match result {
            Ok(patch) => {
                diff.file_patches.insert(path.to_string(), patch);
                diff.file_errors.remove(path);
            }
            Err(err) => {
                diff.file_errors.insert(path.to_string(), err);
            }
        }
        true
    }

    /// Invalidates cached diff data for `session_id` and bumps generations to reject in-flight loads.
    pub fn invalidate_session_diff(&mut self, session_id: &str) {
        if let Some(diff) = self.diff_by_session.get_mut(session_id) {
            reset_session_diff_cache(diff);
        }
    }

    /// Invalidates cached diff data for every session and bumps generations to reject in-flight loads.
    #[allow(dead_code)]
    pub fn invalidate_all_diffs(&mut self) {
        for diff in self.diff_by_session.values_mut() {
            reset_session_diff_cache(diff);
        }
    }

    /// Flattens the active session's Git diff state into virtualized rows for `gpui::list`.
    #[allow(dead_code)]
    pub fn build_diff_rows(&self) -> Vec<DiffRow> {
        if self.new_session_draft.is_some() || self.selected_session_id.is_none() {
            return Vec::new();
        }
        let Some(diff) = self.active_diff_state() else {
            return vec![DiffRow::EmptyState("Đang chuẩn bị dữ liệu Git diff...")];
        };
        if diff.loading && diff.summary.is_none() {
            return vec![DiffRow::EmptyState("Đang tải thay đổi Git...")];
        }
        let Some(summary) = &diff.summary else {
            return match &diff.error {
                Some(err) => vec![DiffRow::InlineError(err.clone())],
                None => vec![DiffRow::EmptyState("Đang chuẩn bị dữ liệu Git diff...")],
            };
        };

        let mut rows = Vec::new();
        if let Some(err) = &diff.error {
            rows.push(DiffRow::InlineError(err.clone()));
        }
        if !summary.is_git_repo {
            rows.push(DiffRow::EmptyState(
                "Thư mục dự án này không phải là kho Git nên không thể xem diff.",
            ));
            return rows;
        }

        rows.push(DiffRow::SummaryBar);
        if summary.files.is_empty() {
            rows.push(DiffRow::EmptyState(
                "Chưa có thay đổi nào trong thư mục dự án này.",
            ));
            return rows;
        }
        if summary.truncated {
            rows.push(DiffRow::TruncatedSummary {
                shown: summary.files.len(),
                total: summary.total_files,
            });
        }
        if summary.has_task_filter {
            let task_count = summary
                .files
                .iter()
                .filter(|file| file.touched_by_task)
                .count();
            let all_count = summary.files.len();
            let active_filter = Self::effective_diff_filter(summary, diff.filter);
            rows.push(DiffRow::FilterBar {
                task_count,
                all_count,
                active_filter,
            });
        }

        let visible = Self::visible_diff_files(summary, diff.filter);
        if visible.is_empty() {
            rows.push(DiffRow::EmptyState(
                "Không có tệp nào khớp bộ lọc hiện tại.",
            ));
            return rows;
        }

        for file in visible {
            rows.push(DiffRow::FileHeader {
                path: file.path.clone(),
            });
            if !diff.expanded_files.contains(&file.path) {
                continue;
            }
            if diff.file_loading.contains(&file.path) && !diff.file_patches.contains_key(&file.path)
            {
                rows.push(DiffRow::FileStatus {
                    path: file.path.clone(),
                    message: "Đang tải nội dung diff...".to_string(),
                    is_error: false,
                });
            } else if let Some(err) = diff.file_errors.get(&file.path) {
                rows.push(DiffRow::FileStatus {
                    path: file.path.clone(),
                    message: err.clone(),
                    is_error: true,
                });
            } else if file.is_binary
                || diff
                    .file_patches
                    .get(&file.path)
                    .is_some_and(|patch| patch.is_binary)
            {
                rows.push(DiffRow::FileStatus {
                    path: file.path.clone(),
                    message: "Tệp nhị phân — không hỗ trợ hiển thị diff dạng văn bản.".to_string(),
                    is_error: false,
                });
            } else if let Some(patch) = diff.file_patches.get(&file.path) {
                if patch.hunks.is_empty() {
                    rows.push(DiffRow::FileStatus {
                        path: file.path.clone(),
                        message: "Không có thay đổi văn bản để hiển thị.".to_string(),
                        is_error: false,
                    });
                } else {
                    for (hunk_idx, hunk) in patch.hunks.iter().enumerate() {
                        rows.push(DiffRow::HunkHeader {
                            path: file.path.clone(),
                            header: hunk.header.clone(),
                        });
                        for line_idx in 0..hunk.lines.len() {
                            rows.push(DiffRow::DiffLine {
                                path: file.path.clone(),
                                hunk_idx,
                                line_idx,
                            });
                        }
                    }
                }
                if patch.truncated {
                    rows.push(DiffRow::FileTruncated {
                        path: file.path.clone(),
                    });
                }
            } else {
                rows.push(DiffRow::FileStatus {
                    path: file.path.clone(),
                    message: "Đang tải nội dung diff...".to_string(),
                    is_error: false,
                });
            }
        }

        rows
    }
}

fn reset_session_diff_cache(diff: &mut SessionDiffState) {
    diff.summary = None;
    diff.loading = false;
    diff.error = None;
    diff.file_loading.clear();
    diff.file_patches.clear();
    diff.file_errors.clear();
    diff.summary_generation = diff.summary_generation.saturating_add(1);
    for generation in diff.file_generations.values_mut() {
        *generation = generation.saturating_add(1);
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

fn is_status_active(status: SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Running | SessionStatus::WaitingPermission
    )
}

fn title_from_prompt(prompt: &str) -> String {
    let first_line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if first_line.is_empty() {
        return "Phiên mới".to_string();
    }
    let mut chars = first_line.chars();
    let mut out: String = chars.by_ref().take(SYNTHETIC_TITLE_MAX_CHARS).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

fn project_name_from_path(path: &str) -> String {
    Path::new(path.trim())
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("Workspace")
        .to_string()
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

    #[test]
    fn effective_status_and_composer_eligibility_handle_local_external_and_multi_agent() {
        let mut s_ext_run = make_session("s-ext-run");
        s_ext_run.agent_type = AgentType::Antigravity;
        s_ext_run.workspace_path = "/tmp/alpha".into();
        s_ext_run.project_name = "Alpha".into();
        s_ext_run.status = SessionStatus::Running;
        s_ext_run.updated_at_ms = 500;

        let mut s_idle = make_session("s-idle");
        s_idle.agent_type = AgentType::Antigravity;
        s_idle.workspace_path = "/tmp/alpha".into();
        s_idle.project_name = "Alpha".into();
        s_idle.status = SessionStatus::Idle;
        s_idle.updated_at_ms = 400;

        let mut s_multi = make_session("s-multi");
        s_multi.agent_type = AgentType::Antigravity;
        s_multi.workspace_path = "/tmp/alpha".into();
        s_multi.project_name = "Alpha".into();
        s_multi.is_multi_agent = true;
        s_multi.updated_at_ms = 300;

        let mut s_opencode = make_session("s-opencode");
        s_opencode.agent_type = AgentType::OpenCode;
        s_opencode.workspace_path = "/tmp/beta".into();
        s_opencode.project_name = "Beta".into();
        s_opencode.updated_at_ms = 200;

        let mut s_no_ws = make_session("s-no-ws");
        s_no_ws.agent_type = AgentType::Antigravity;
        s_no_ws.workspace_path = "   ".into();
        s_no_ws.project_name = "Alpha".into();
        s_no_ws.updated_at_ms = 100;

        let snapshot = WorkspaceSnapshot {
            projects: vec![
                Project {
                    id: "p-alpha".into(),
                    name: "Alpha".into(),
                    path: "/tmp/alpha".into(),
                    ..Project::default()
                },
                Project {
                    id: "p-beta".into(),
                    name: "Beta".into(),
                    path: "/tmp/beta".into(),
                    ..Project::default()
                },
            ],
            sessions: vec![
                s_ext_run.clone(),
                s_idle.clone(),
                s_multi.clone(),
                s_opencode.clone(),
                s_no_ws.clone(),
            ],
            ..WorkspaceSnapshot::default()
        };

        let mut state = WorkspaceState::new(snapshot);

        // External Running session: not local, does not lock Composer.
        state.select_session("s-ext-run".into());
        assert!(!state.is_local_turn_active("s-ext-run"));
        assert!(state.has_external_running_status(&s_ext_run));
        assert_eq!(
            state.effective_session_status(&s_ext_run),
            SessionStatus::Running
        );
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);

        // Non-Antigravity, multi-agent, and missing workspace path lock Composer.
        state.select_session("s-opencode".into());
        assert_eq!(
            state.composer_eligibility(),
            ComposerEligibility::DisabledNonAntigravity
        );

        state.select_session("s-multi".into());
        assert_eq!(
            state.composer_eligibility(),
            ComposerEligibility::DisabledMultiAgent
        );

        state.select_session("s-no-ws".into());
        assert_eq!(
            state.composer_eligibility(),
            ComposerEligibility::DisabledNoWorkspacePath
        );

        // Effective status priority: WaitingPermission > Running (local) > Error > base status.
        state.select_session("s-idle".into());
        assert_eq!(state.effective_session_status(&s_idle), SessionStatus::Idle);
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);

        state.session_errors.insert("s-idle".into(), "boom".into());
        assert_eq!(
            state.effective_session_status(&s_idle),
            SessionStatus::Error
        );
        assert_eq!(state.active_session_error(), Some("boom"));

        state.streaming_turns.insert(
            "s-idle".into(),
            StreamingTurn {
                user_prompt: "hi".into(),
                assistant_text: String::new(),
                thinking_text: String::new(),
                activity: String::new(),
                started_at_ms: 1000,
            },
        );
        assert!(state.is_local_turn_active("s-idle"));
        assert!(!state.has_external_running_status(&s_idle));
        assert_eq!(
            state.effective_session_status(&s_idle),
            SessionStatus::Running
        );
        assert_eq!(
            state.composer_eligibility(),
            ComposerEligibility::DisabledBusyLocalTurn
        );

        // Live local turn promotes Idle session into Đang hoạt động & only_active filter.
        state.toggle_only_active();
        let active_ids: Vec<&str> = state
            .partitioned_sessions()
            .active
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(active_ids, vec!["s-ext-run", "s-idle"]);
        state.toggle_only_active();

        state.pending_permissions.insert(
            "perm-1".into(),
            PendingPermissionInfo {
                id: "perm-1".into(),
                session_id: "s-idle".into(),
                tool_name: "run_command".into(),
                summary: "cargo test".into(),
                args_json: "{}".into(),
                created_at_ms: 1100,
            },
        );
        assert_eq!(
            state.effective_session_status(&s_idle),
            SessionStatus::WaitingPermission
        );

        // Draft mode takes display precedence, preserves selected_session_id, and locks while submitting.
        state.select_project(Some("Beta".into()));
        assert!(state.begin_new_session_draft().is_ok());
        assert_eq!(
            state.new_session_draft,
            Some(NewSessionDraft {
                project_name: "Beta".into(),
                workspace_path: "/tmp/beta".into(),
                submitting: false,
            })
        );
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);
        assert!(state.active_streaming_turn().is_none());
        assert!(state.pending_permissions_for_active().is_empty());

        state.mark_draft_submitting();
        assert_eq!(
            state.composer_eligibility(),
            ComposerEligibility::DisabledCreatingSession
        );

        // Clicking even the already-selected session cancels the draft.
        let prev_selected = state.selected_session_id.clone().unwrap();
        state.select_session(prev_selected.clone());
        assert!(state.new_session_draft.is_none());
        assert_eq!(
            state.selected_session_id.as_deref(),
            Some(prev_selected.as_str())
        );

        // Draft with cancel returns smoothly and empty workspace fails begin_new_session_draft.
        state.clear_filters();
        state.select_session("s-idle".into());
        assert!(state.begin_new_session_draft().is_ok());
        assert_eq!(
            state
                .new_session_draft
                .as_ref()
                .map(|d| d.workspace_path.as_str()),
            Some("/tmp/alpha")
        );
        state.cancel_new_session_draft();
        assert!(state.new_session_draft.is_none());
        assert_eq!(state.selected_session_id.as_deref(), Some("s-idle"));

        let mut empty_state = WorkspaceState::new(WorkspaceSnapshot::default());
        assert_eq!(
            empty_state.composer_eligibility(),
            ComposerEligibility::DisabledNoWorkspacePath
        );
        assert!(empty_state.begin_new_session_draft().is_err());
    }

    #[test]
    fn acp_event_lifecycle_handles_session_created_updates_permissions_and_completion() {
        let mut s_old = make_session("s-old");
        s_old.agent_type = AgentType::Antigravity;
        s_old.workspace_path = "/tmp/alpha".into();
        s_old.project_name = "Alpha".into();
        s_old.updated_at_ms = 1000;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![Project {
                id: "p-alpha".into(),
                name: "Alpha".into(),
                path: "/tmp/alpha".into(),
                ..Project::default()
            }],
            sessions: vec![s_old],
            ..WorkspaceSnapshot::default()
        });

        state.begin_new_session_draft().expect("draft should start");
        state.mark_draft_submitting();

        // 1. SessionCreated clears draft, selects new synthetic session, and starts StreamingTurn.
        let created_effect = state.apply_acp_event(
            AcpEvent::SessionCreated {
                session_id: "s-live".into(),
                workspace_path: "/tmp/alpha".into(),
                project_name: "Alpha".into(),
                prompt: "\nKiểm tra lỗi biên dịch Rust\nChi tiết dòng 2".into(),
            },
            2000,
        );
        assert_eq!(
            created_effect,
            AcpUiEffect {
                inbox_changed: true,
                chat_reset: true,
                chat_tail_updated: false,
                reload_workspace: false,
                reload_session_id: None,
                restore_prompt: None,
            }
        );
        assert!(state.new_session_draft.is_none());
        assert_eq!(state.selected_session_id.as_deref(), Some("s-live"));
        assert!(state.synthetic_sessions.contains_key("s-live"));
        assert_eq!(
            state.active_session().map(|s| s.title.as_str()),
            Some("Kiểm tra lỗi biên dịch Rust")
        );
        assert_eq!(state.build_chat_rows(), vec![ChatRow::StreamingTurn]);

        // 2. Streaming updates accumulate assistant text, thinking, and activity.
        let eff_msg = state.apply_acp_event(
            AcpEvent::Update {
                session_id: "s-live".into(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "Đang ".into(),
            },
            2100,
        );
        assert!(eff_msg.chat_tail_updated);
        assert!(!eff_msg.chat_reset);
        let _ = state.apply_acp_event(
            AcpEvent::Update {
                session_id: "s-live".into(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "xử lý".into(),
            },
            2150,
        );
        let _ = state.apply_acp_event(
            AcpEvent::Update {
                session_id: "s-live".into(),
                kind: AcpUpdateKind::AgentThoughtChunk,
                text: "Phân tích ".into(),
            },
            2200,
        );
        let _ = state.apply_acp_event(
            AcpEvent::Update {
                session_id: "s-live".into(),
                kind: AcpUpdateKind::AgentThoughtChunk,
                text: "Cargo.toml".into(),
            },
            2210,
        );
        let _ = state.apply_acp_event(
            AcpEvent::Update {
                session_id: "s-live".into(),
                kind: AcpUpdateKind::ToolActivity,
                text: "cargo check".into(),
            },
            2250,
        );
        let _ = state.apply_acp_event(
            AcpEvent::Update {
                session_id: "s-live".into(),
                kind: AcpUpdateKind::OtherSummary,
                text: String::new(),
            },
            2260,
        );

        let turn = state
            .active_streaming_turn()
            .expect("streaming turn should be active");
        assert_eq!(turn.assistant_text, "Đang xử lý");
        assert_eq!(turn.thinking_text, "Phân tích Cargo.toml");
        assert_eq!(turn.activity, "cargo check");

        // 3. Permissions are sorted ASC by created_at_ms then id and only for active session.
        let perm_b = PendingPermissionInfo {
            id: "perm-b".into(),
            session_id: "s-live".into(),
            tool_name: "edit".into(),
            summary: "Edit file B".into(),
            args_json: "{}".into(),
            created_at_ms: 2300,
        };
        let perm_a = PendingPermissionInfo {
            id: "perm-a".into(),
            session_id: "s-live".into(),
            tool_name: "bash".into(),
            summary: "Run test A".into(),
            args_json: "{}".into(),
            created_at_ms: 2300,
        };
        let perm_early = PendingPermissionInfo {
            id: "perm-z".into(),
            session_id: "s-live".into(),
            tool_name: "read".into(),
            summary: "Read file".into(),
            args_json: "{}".into(),
            created_at_ms: 2290,
        };
        let perm_other = PendingPermissionInfo {
            id: "perm-other".into(),
            session_id: "s-old".into(),
            tool_name: "bash".into(),
            summary: "Other".into(),
            args_json: "{}".into(),
            created_at_ms: 2200,
        };

        for perm in [perm_b, perm_a, perm_early, perm_other] {
            let eff = state.apply_acp_event(AcpEvent::PermissionRequested(perm), 2300);
            assert!(eff.inbox_changed);
        }

        let ordered_ids: Vec<&str> = state
            .pending_permissions_for_active()
            .into_iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(ordered_ids, vec!["perm-z", "perm-a", "perm-b"]);

        let eff_res = state.apply_acp_event(
            AcpEvent::PermissionResolved {
                perm_id: "perm-a".into(),
                session_id: "s-live".into(),
            },
            2350,
        );
        assert!(eff_res.inbox_changed);
        let ordered_after: Vec<&str> = state
            .pending_permissions_for_active()
            .into_iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(ordered_after, vec!["perm-z", "perm-b"]);

        // 4. TurnCompleted with error removes streaming turn & session permissions, records error, triggers reload.
        let eff_done_err = state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s-live".into(),
                cancelled: false,
                error: Some("rpc timeout".into()),
            },
            2400,
        );
        assert_eq!(
            eff_done_err,
            AcpUiEffect {
                inbox_changed: true,
                chat_reset: true,
                chat_tail_updated: false,
                reload_workspace: true,
                reload_session_id: Some("s-live".into()),
                restore_prompt: None,
            }
        );
        assert!(state.active_streaming_turn().is_none());
        assert!(state.pending_permissions_for_active().is_empty());
        assert!(state.pending_permissions.contains_key("perm-other"));
        assert_eq!(state.active_session_error(), Some("rpc timeout"));
        assert_eq!(
            state.effective_session_status(state.active_session().unwrap()),
            SessionStatus::Error
        );

        // 5. Next TurnStarted clears previous error and appends StreamingTurn after cached messages.
        state.set_messages("s-live".into(), vec![make_message("m1", "s-live", 1)]);
        let eff_start = state.apply_acp_event(
            AcpEvent::TurnStarted {
                session_id: "s-live".into(),
                prompt: "Thử lại".into(),
            },
            2500,
        );
        assert!(eff_start.inbox_changed);
        assert!(eff_start.chat_reset);
        assert!(state.active_session_error().is_none());
        assert_eq!(
            state.build_chat_rows(),
            vec![
                ChatRow::Message { message_index: 0 },
                ChatRow::StreamingTurn,
            ]
        );

        // 6. Clean TurnCompleted resets synthetic session to Idle (no false external Running).
        let _ = state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s-live".into(),
                cancelled: false,
                error: None,
            },
            2600,
        );
        let live_sess = state.active_session().unwrap();
        assert_eq!(
            state.effective_session_status(live_sess),
            SessionStatus::Idle
        );
        assert!(!state.has_external_running_status(live_sess));

        // 7. ProcessExited while idle is a silent no-op (after clearing other permission).
        let _ = state.apply_acp_event(
            AcpEvent::PermissionResolved {
                perm_id: "perm-other".into(),
                session_id: "s-old".into(),
            },
            2650,
        );
        let eff_idle_exit = state.apply_acp_event(
            AcpEvent::ProcessExited {
                reason: "idle shutdown".into(),
            },
            2700,
        );
        assert_eq!(eff_idle_exit, AcpUiEffect::default());
        assert!(state.load_error.is_none());

        // 8. ProcessExited while a turn is active records error and clears live state.
        let _ = state.apply_acp_event(
            AcpEvent::TurnStarted {
                session_id: "s-live".into(),
                prompt: "Chạy tiếp".into(),
            },
            2800,
        );
        let eff_crash = state.apply_acp_event(
            AcpEvent::ProcessExited {
                reason: "agy exited with code 1".into(),
            },
            2900,
        );
        assert!(eff_crash.inbox_changed);
        assert!(eff_crash.chat_reset);
        assert!(eff_crash.reload_workspace);
        assert!(state.streaming_turns.is_empty());
        assert!(state.pending_permissions.is_empty());
        assert_eq!(state.load_error.as_deref(), Some("agy exited with code 1"));
        assert_eq!(state.active_session_error(), Some("agy exited with code 1"));
    }

    #[test]
    fn session_create_failed_restores_prompt_and_synthetic_session_survives_replace_snapshot() {
        let mut s_disk = make_session("s-disk");
        s_disk.agent_type = AgentType::Antigravity;
        s_disk.workspace_path = "/tmp/alpha".into();
        s_disk.project_name = "Alpha".into();
        s_disk.updated_at_ms = 1000;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![Project {
                id: "p-alpha".into(),
                name: "Alpha".into(),
                path: "/tmp/alpha".into(),
                ..Project::default()
            }],
            sessions: vec![s_disk.clone()],
            ..WorkspaceSnapshot::default()
        });

        state.begin_new_session_draft().expect("draft should start");
        state.mark_draft_submitting();

        // SessionCreateFailed unlocks draft, records error, and returns prompt for restoration.
        let fail_effect = state.apply_acp_event(
            AcpEvent::SessionCreateFailed {
                workspace_path: "/tmp/alpha".into(),
                prompt: "Prompt cần giữ nguyên".into(),
                error: "agy binary not found".into(),
            },
            1500,
        );
        assert_eq!(
            fail_effect.restore_prompt.as_deref(),
            Some("Prompt cần giữ nguyên")
        );
        assert_eq!(state.load_error.as_deref(), Some("agy binary not found"));
        assert_eq!(
            state.new_session_draft.as_ref().map(|d| d.submitting),
            Some(false)
        );
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);

        // Cancelling the draft clears the stale creation failure error.
        state.cancel_new_session_draft();
        assert!(state.load_error.is_none());

        // Starting a fresh draft, failing again, then retrying clears load_error on submit and creation.
        state.begin_new_session_draft().expect("draft should start");
        state.mark_draft_submitting();
        let _ = state.apply_acp_event(
            AcpEvent::SessionCreateFailed {
                workspace_path: "/tmp/alpha".into(),
                prompt: "Prompt cần giữ nguyên".into(),
                error: "agy binary not found".into(),
            },
            1600,
        );
        assert_eq!(state.load_error.as_deref(), Some("agy binary not found"));

        // Retry submitting clears stale load_error immediately.
        state.mark_draft_submitting();
        assert!(state.load_error.is_none());

        // Even if load_error was set prior to SessionCreated, completing creation clears it.
        state.load_error = Some("stale banner".into());
        let _ = state.apply_acp_event(
            AcpEvent::SessionCreated {
                session_id: "s-synth".into(),
                workspace_path: "/tmp/alpha".into(),
                project_name: "Alpha".into(),
                prompt: "Prompt cần giữ nguyên".into(),
            },
            5000,
        );
        assert!(state.load_error.is_none());
        let _ = state.apply_acp_event(
            AcpEvent::PermissionRequested(PendingPermissionInfo {
                id: "perm-keep".into(),
                session_id: "s-synth".into(),
                tool_name: "bash".into(),
                summary: "ls".into(),
                args_json: "{}".into(),
                created_at_ms: 5100,
            }),
            5100,
        );
        state
            .session_errors
            .insert("s-disk".into(), "old error".into());

        // Reload snapshot BEFORE disk discovers s-synth -> synthetic session survives & stays top.
        let mut s_newer_disk = make_session("s-newer");
        s_newer_disk.updated_at_ms = 3000;
        state.replace_snapshot(WorkspaceSnapshot {
            sessions: vec![s_newer_disk.clone(), s_disk.clone()],
            ..WorkspaceSnapshot::default()
        });

        let ids_after_first_reload: Vec<&str> = state
            .snapshot
            .sessions
            .iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(ids_after_first_reload, vec!["s-synth", "s-newer", "s-disk"]);
        assert!(state.synthetic_sessions.contains_key("s-synth"));
        assert_eq!(state.selected_session_id.as_deref(), Some("s-synth"));
        assert!(state.streaming_turns.contains_key("s-synth"));
        assert!(state.pending_permissions.contains_key("perm-keep"));
        assert_eq!(
            state.session_errors.get("s-disk").map(String::as_str),
            Some("old error")
        );

        // Reload snapshot AFTER disk discovers s-synth -> pruned from synthetic_sessions, no duplicate.
        let mut s_synth_disk = make_session("s-synth");
        s_synth_disk.title = "Disk title".into();
        s_synth_disk.updated_at_ms = 6000;
        state.replace_snapshot(WorkspaceSnapshot {
            sessions: vec![s_synth_disk, s_newer_disk, s_disk],
            ..WorkspaceSnapshot::default()
        });

        assert!(!state.synthetic_sessions.contains_key("s-synth"));
        let synth_count = state
            .snapshot
            .sessions
            .iter()
            .filter(|s| s.id == "s-synth")
            .count();
        assert_eq!(synth_count, 1);
        assert_eq!(
            state.active_session().map(|s| s.title.as_str()),
            Some("Disk title")
        );
    }

    #[test]
    fn begin_new_session_draft_preserves_in_flight_submitting_draft() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![
                Project {
                    id: "p1".into(),
                    name: "Alpha".into(),
                    path: "/ws/alpha".into(),
                    ..Project::default()
                },
                Project {
                    id: "p2".into(),
                    name: "Beta".into(),
                    path: "/ws/beta".into(),
                    ..Project::default()
                },
            ],
            ..WorkspaceSnapshot::default()
        });

        state.select_project(Some("Alpha".into()));
        assert_eq!(state.begin_new_session_draft(), Ok(()));
        state.mark_draft_submitting();
        assert_eq!(
            state.composer_eligibility(),
            ComposerEligibility::DisabledCreatingSession
        );

        // Even if the user changes project filter or clicks "+ Mới" again mid-flight,
        // the submitting draft must stay locked and keep its original workspace.
        state.select_project(Some("Beta".into()));
        assert_eq!(state.begin_new_session_draft(), Ok(()));
        let draft = state
            .new_session_draft
            .as_ref()
            .expect("draft should remain active");
        assert!(draft.submitting, "submitting flag must not be reset");
        assert_eq!(draft.workspace_path, "/ws/alpha");
        assert_eq!(
            state.composer_eligibility(),
            ComposerEligibility::DisabledCreatingSession
        );
    }

    fn make_diff_file(
        path: &str,
        status: agent_desk_core::gitdiff::DiffFileStatus,
        touched_by_task: bool,
        is_binary: bool,
    ) -> agent_desk_core::gitdiff::DiffFileSummary {
        agent_desk_core::gitdiff::DiffFileSummary {
            path: path.to_string(),
            old_path: String::new(),
            status,
            additions: if is_binary { 0 } else { 3 },
            deletions: if is_binary { 0 } else { 1 },
            is_binary,
            touched_by_task,
        }
    }

    fn make_diff_summary(
        session_id: &str,
        is_git_repo: bool,
        has_task_filter: bool,
        files: Vec<agent_desk_core::gitdiff::DiffFileSummary>,
    ) -> agent_desk_core::gitdiff::SessionDiffSummary {
        let total_files = files.len();
        let total_additions = files.iter().map(|f| f.additions).sum();
        let total_deletions = files.iter().map(|f| f.deletions).sum();
        agent_desk_core::gitdiff::SessionDiffSummary {
            session_id: session_id.to_string(),
            workspace_path: "/ws/alpha".to_string(),
            repo_root: if is_git_repo {
                "/ws/alpha".to_string()
            } else {
                String::new()
            },
            branch: if is_git_repo {
                "main".to_string()
            } else {
                String::new()
            },
            source: if is_git_repo {
                agent_desk_core::gitdiff::DiffSource::WorkingTree
            } else {
                agent_desk_core::gitdiff::DiffSource::None
            },
            committed_range: None,
            is_git_repo,
            has_task_filter,
            total_files,
            truncated: false,
            total_additions,
            total_deletions,
            files,
        }
    }

    #[test]
    fn diff_filter_and_visible_files_default_to_task_when_available_and_fallback_to_all() {
        use agent_desk_core::gitdiff::DiffFileStatus;

        let mut s1 = make_session("s1");
        s1.workspace_path = "/ws/alpha".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1],
            ..WorkspaceSnapshot::default()
        });

        assert_eq!(state.chat_view_mode, ChatViewMode::Chat);
        assert!(state.active_diff_state().is_none());
        assert_eq!(state.active_diff_file_count(), None);

        state.set_chat_view_mode(ChatViewMode::Diff);
        assert_eq!(state.chat_view_mode, ChatViewMode::Diff);

        let files = vec![
            make_diff_file("src/a.rs", DiffFileStatus::Modified, true, false),
            make_diff_file("src/b.rs", DiffFileStatus::Added, false, false),
        ];

        // When task filter is available, effective filter respects Task (default) and All.
        let mut summary_with_task = make_diff_summary("s1", true, true, files.clone());
        summary_with_task.total_files = 12;
        summary_with_task.truncated = true;
        assert_eq!(
            WorkspaceState::effective_diff_filter(&summary_with_task, DiffFilter::Task),
            DiffFilter::Task
        );
        assert_eq!(
            WorkspaceState::effective_diff_filter(&summary_with_task, DiffFilter::All),
            DiffFilter::All
        );
        let task_paths: Vec<&str> =
            WorkspaceState::visible_diff_files(&summary_with_task, DiffFilter::Task)
                .into_iter()
                .map(|f| f.path.as_str())
                .collect();
        assert_eq!(task_paths, vec!["src/a.rs"]);
        let all_paths: Vec<&str> =
            WorkspaceState::visible_diff_files(&summary_with_task, DiffFilter::All)
                .into_iter()
                .map(|f| f.path.as_str())
                .collect();
        assert_eq!(all_paths, vec!["src/a.rs", "src/b.rs"]);

        // When task filter is NOT available, requested Task falls back to All.
        let summary_no_task = make_diff_summary("s1", true, false, files);
        assert_eq!(
            WorkspaceState::effective_diff_filter(&summary_no_task, DiffFilter::Task),
            DiffFilter::All
        );
        let fallback_paths: Vec<&str> =
            WorkspaceState::visible_diff_files(&summary_no_task, DiffFilter::Task)
                .into_iter()
                .map(|f| f.path.as_str())
                .collect();
        assert_eq!(fallback_paths, vec!["src/a.rs", "src/b.rs"]);

        // set_diff_filter toggles active session filter and reports whether it changed.
        assert!(!state.set_diff_filter(DiffFilter::Task));
        assert!(state.set_diff_filter(DiffFilter::All));
        assert!(!state.set_diff_filter(DiffFilter::All));
        assert_eq!(
            state.active_diff_state().map(|d| d.filter),
            Some(DiffFilter::All)
        );

        // active_diff_file_count reports total_files for git repos and None for non-git repos.
        let gen1 = state.begin_diff_summary_load("s1");
        assert!(state.apply_diff_summary_result("s1", gen1, Ok(summary_with_task)));
        assert_eq!(state.active_diff_file_count(), Some(12));

        let gen2 = state.begin_diff_summary_load("s1");
        let empty_git = make_diff_summary("s1", true, false, Vec::new());
        assert!(state.apply_diff_summary_result("s1", gen2, Ok(empty_git)));
        assert_eq!(state.active_diff_file_count(), Some(0));

        let gen3 = state.begin_diff_summary_load("s1");
        let non_git = make_diff_summary("s1", false, false, Vec::new());
        assert!(state.apply_diff_summary_result("s1", gen3, Ok(non_git)));
        assert_eq!(state.active_diff_file_count(), None);

        // Without an active session, set_diff_filter is a no-op returning false.
        let mut empty_state = WorkspaceState::new(WorkspaceSnapshot::default());
        assert!(!empty_state.set_diff_filter(DiffFilter::All));
    }

    #[test]
    fn diff_summary_and_file_generations_ignore_stale_results_and_reset_patches_on_refresh() {
        use agent_desk_core::gitdiff::{
            DiffFileStatus, DiffHunk, DiffLine, DiffLineType, SessionFileDiff,
        };

        let mut s1 = make_session("s1");
        s1.workspace_path = "/ws/alpha".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1],
            ..WorkspaceSnapshot::default()
        });

        // Summary generation guard: stale gen1 ignored after gen2 begins.
        let gen1 = state.begin_diff_summary_load("s1");
        let gen2 = state.begin_diff_summary_load("s1");
        assert!(gen2 > gen1);

        let stale_summary = make_diff_summary(
            "s1",
            true,
            false,
            vec![make_diff_file(
                "stale.rs",
                DiffFileStatus::Modified,
                false,
                false,
            )],
        );
        assert!(!state.apply_diff_summary_result("s1", gen1, Ok(stale_summary)));
        assert!(state.active_diff_state().expect("diff state").loading);
        assert!(
            state
                .active_diff_state()
                .expect("diff state")
                .summary
                .is_none()
        );

        let fresh_summary = make_diff_summary(
            "s1",
            true,
            false,
            vec![
                make_diff_file("src/keep.rs", DiffFileStatus::Modified, false, false),
                make_diff_file("src/removed.rs", DiffFileStatus::Modified, false, false),
                make_diff_file("assets/logo.png", DiffFileStatus::Added, false, true),
            ],
        );
        assert!(state.apply_diff_summary_result("s1", gen2, Ok(fresh_summary)));
        assert!(!state.active_diff_state().expect("diff state").loading);

        // Toggle expand behavior: text file needs load, binary does not, collapse returns false.
        assert!(state.toggle_diff_file("s1", "src/keep.rs"));
        assert!(state.toggle_diff_file("s1", "src/removed.rs"));
        assert!(!state.toggle_diff_file("s1", "assets/logo.png"));

        // File generation guard: stale file_gen1 ignored after file_gen2 starts.
        let fgen1 = state.begin_diff_file_load("s1", "src/keep.rs");
        // Already loading -> toggling collapse then re-expand while still loading?
        // First verify double-begin bumps generation and rejects fgen1.
        let fgen2 = state.begin_diff_file_load("s1", "src/keep.rs");
        assert!(fgen2 > fgen1);

        let stale_patch = SessionFileDiff {
            path: "src/keep.rs".into(),
            hunks: vec![DiffHunk {
                header: "@@ -1,1 +1,1 @@".into(),
                lines: vec![DiffLine {
                    line_type: DiffLineType::Add,
                    old_line: 0,
                    new_line: 1,
                    content: "stale".into(),
                }],
            }],
            ..SessionFileDiff::default()
        };
        assert!(!state.apply_diff_file_result("s1", "src/keep.rs", fgen1, Ok(stale_patch)));
        assert!(
            state
                .active_diff_state()
                .expect("diff state")
                .file_loading
                .contains("src/keep.rs")
        );

        let valid_patch = SessionFileDiff {
            path: "src/keep.rs".into(),
            hunks: vec![DiffHunk {
                header: "@@ -1,1 +1,2 @@".into(),
                lines: vec![DiffLine {
                    line_type: DiffLineType::Add,
                    old_line: 0,
                    new_line: 2,
                    content: "fresh".into(),
                }],
            }],
            ..SessionFileDiff::default()
        };
        assert!(state.apply_diff_file_result("s1", "src/keep.rs", fgen2, Ok(valid_patch)));
        assert!(
            !state
                .active_diff_state()
                .expect("diff state")
                .file_loading
                .contains("src/keep.rs")
        );

        // Collapsing and re-expanding a cached file does not request another load.
        assert!(!state.toggle_diff_file("s1", "src/keep.rs"));
        assert!(!state.toggle_diff_file("s1", "src/keep.rs"));

        // Start a file load on src/removed.rs before refresh so we can test post-refresh rejection.
        let inflight_before_refresh = state.begin_diff_file_load("s1", "src/removed.rs");
        // Failed refresh preserves existing cached summary and records error.
        let gen3 = state.begin_diff_summary_load("s1");
        assert!(
            state
                .active_diff_state()
                .expect("diff state")
                .summary
                .is_some()
        );
        assert!(state.apply_diff_summary_result("s1", gen3, Err("git timeout".into())));
        let diff_after_err = state.active_diff_state().expect("diff state");
        assert!(diff_after_err.summary.is_some());
        assert_eq!(diff_after_err.error.as_deref(), Some("git timeout"));

        // Successful refresh prunes removed paths, clears patches/errors/loading, and rejects old file loads.
        let gen4 = state.begin_diff_summary_load("s1");
        let refreshed_summary = make_diff_summary(
            "s1",
            true,
            false,
            vec![make_diff_file(
                "src/keep.rs",
                DiffFileStatus::Modified,
                false,
                false,
            )],
        );
        assert!(state.apply_diff_summary_result("s1", gen4, Ok(refreshed_summary)));
        let diff = state.active_diff_state().expect("diff state");
        assert!(diff.error.is_none());
        assert!(diff.expanded_files.contains("src/keep.rs"));
        assert!(!diff.expanded_files.contains("src/removed.rs"));
        assert!(!diff.expanded_files.contains("assets/logo.png"));
        assert!(diff.file_patches.is_empty());
        assert!(diff.file_loading.is_empty());
        assert!(diff.file_errors.is_empty());

        // Pre-refresh file loads must be rejected even if the file still exists or was removed.
        assert!(!state.apply_diff_file_result(
            "s1",
            "src/removed.rs",
            inflight_before_refresh,
            Ok(SessionFileDiff::default())
        ));
        assert!(!state.apply_diff_file_result(
            "s1",
            "src/keep.rs",
            fgen2,
            Ok(SessionFileDiff::default())
        ));
    }

    #[test]
    fn build_diff_rows_flattens_loading_error_non_git_empty_expanded_hunks_binary_and_truncation() {
        use agent_desk_core::gitdiff::{
            DiffFileStatus, DiffHunk, DiffLine, DiffLineType, SessionFileDiff,
        };

        // No active session -> empty rows.
        let empty_state = WorkspaceState::new(WorkspaceSnapshot::default());
        assert!(empty_state.build_diff_rows().is_empty());

        let mut s1 = make_session("s1");
        s1.workspace_path = "/ws/alpha".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1],
            ..WorkspaceSnapshot::default()
        });

        // No diff state yet -> preparing empty state.
        assert_eq!(
            state.build_diff_rows(),
            vec![DiffRow::EmptyState("Đang chuẩn bị dữ liệu Git diff...")]
        );

        // Initial loading without cached summary.
        let gen1 = state.begin_diff_summary_load("s1");
        assert_eq!(
            state.build_diff_rows(),
            vec![DiffRow::EmptyState("Đang tải thay đổi Git...")]
        );

        // Initial error without cached summary.
        assert!(state.apply_diff_summary_result("s1", gen1, Err("git failed".into())));
        assert_eq!(
            state.build_diff_rows(),
            vec![DiffRow::InlineError("git failed".into())]
        );

        // Non-git repository.
        let gen2 = state.begin_diff_summary_load("s1");
        assert!(state.apply_diff_summary_result(
            "s1",
            gen2,
            Ok(make_diff_summary("s1", false, false, Vec::new()))
        ));
        assert_eq!(
            state.build_diff_rows(),
            vec![DiffRow::EmptyState(
                "Thư mục dự án này không phải là kho Git nên không thể xem diff."
            )]
        );

        // Git repo with no changes.
        let gen3 = state.begin_diff_summary_load("s1");
        assert!(state.apply_diff_summary_result(
            "s1",
            gen3,
            Ok(make_diff_summary("s1", true, false, Vec::new()))
        ));
        assert_eq!(
            state.build_diff_rows(),
            vec![
                DiffRow::SummaryBar,
                DiffRow::EmptyState("Chưa có thay đổi nào trong thư mục dự án này."),
            ]
        );

        // Task filter active but 0 files touched by task -> filter bar + empty filter state.
        let gen4 = state.begin_diff_summary_load("s1");
        assert!(state.apply_diff_summary_result(
            "s1",
            gen4,
            Ok(make_diff_summary(
                "s1",
                true,
                true,
                vec![make_diff_file(
                    "other.rs",
                    DiffFileStatus::Modified,
                    false,
                    false
                )]
            ))
        ));
        assert_eq!(
            state.build_diff_rows(),
            vec![
                DiffRow::SummaryBar,
                DiffRow::FilterBar {
                    task_count: 0,
                    all_count: 1,
                    active_filter: DiffFilter::Task,
                },
                DiffRow::EmptyState("Không có tệp nào khớp bộ lọc hiện tại."),
            ]
        );

        // Full layout: refresh error banner + SummaryBar + TruncatedSummary + FilterBar
        // + expanded text with hunks/truncated + loading + error + binary + empty hunks + collapsed.
        let mut rich_summary = make_diff_summary(
            "s1",
            true,
            true,
            vec![
                make_diff_file("src/hunked.rs", DiffFileStatus::Modified, true, false),
                make_diff_file("src/loading.rs", DiffFileStatus::Modified, true, false),
                make_diff_file("src/errored.rs", DiffFileStatus::Modified, true, false),
                make_diff_file("assets/bin.png", DiffFileStatus::Added, true, true),
                make_diff_file("src/empty.rs", DiffFileStatus::Added, true, false),
                make_diff_file("src/collapsed.rs", DiffFileStatus::Modified, true, false),
                make_diff_file("src/untouched.rs", DiffFileStatus::Modified, false, false),
            ],
        );
        rich_summary.total_files = 505;
        rich_summary.truncated = true;

        let gen5 = state.begin_diff_summary_load("s1");
        assert!(state.apply_diff_summary_result("s1", gen5, Ok(rich_summary)));

        // Expand files and populate states.
        assert!(state.toggle_diff_file("s1", "src/hunked.rs"));
        let fh = state.begin_diff_file_load("s1", "src/hunked.rs");
        assert!(state.apply_diff_file_result(
            "s1",
            "src/hunked.rs",
            fh,
            Ok(SessionFileDiff {
                path: "src/hunked.rs".into(),
                truncated: true,
                hunks: vec![DiffHunk {
                    header: "@@ -1,2 +1,3 @@".into(),
                    lines: vec![
                        DiffLine {
                            line_type: DiffLineType::Context,
                            old_line: 1,
                            new_line: 1,
                            content: "fn main() {".into(),
                        },
                        DiffLine {
                            line_type: DiffLineType::Add,
                            old_line: 0,
                            new_line: 2,
                            content: "    println!(\"hi\");".into(),
                        },
                    ],
                }],
                ..SessionFileDiff::default()
            })
        ));

        assert!(state.toggle_diff_file("s1", "src/loading.rs"));
        let _fl = state.begin_diff_file_load("s1", "src/loading.rs");

        assert!(state.toggle_diff_file("s1", "src/errored.rs"));
        let fe = state.begin_diff_file_load("s1", "src/errored.rs");
        assert!(state.apply_diff_file_result(
            "s1",
            "src/errored.rs",
            fe,
            Err("read failed".into())
        ));

        assert!(!state.toggle_diff_file("s1", "assets/bin.png"));

        assert!(state.toggle_diff_file("s1", "src/empty.rs"));
        let fem = state.begin_diff_file_load("s1", "src/empty.rs");
        assert!(state.apply_diff_file_result(
            "s1",
            "src/empty.rs",
            fem,
            Ok(SessionFileDiff {
                path: "src/empty.rs".into(),
                hunks: Vec::new(),
                ..SessionFileDiff::default()
            })
        ));

        // Simulate a failed refresh so InlineError renders above the cached summary.
        let gen6 = state.begin_diff_summary_load("s1");
        assert!(state.apply_diff_summary_result("s1", gen6, Err("refresh failed".into())));

        assert_eq!(
            state.build_diff_rows(),
            vec![
                DiffRow::InlineError("refresh failed".into()),
                DiffRow::SummaryBar,
                DiffRow::TruncatedSummary {
                    shown: 7,
                    total: 505,
                },
                DiffRow::FilterBar {
                    task_count: 6,
                    all_count: 7,
                    active_filter: DiffFilter::Task,
                },
                DiffRow::FileHeader {
                    path: "src/hunked.rs".into(),
                },
                DiffRow::HunkHeader {
                    path: "src/hunked.rs".into(),
                    header: "@@ -1,2 +1,3 @@".into(),
                },
                DiffRow::DiffLine {
                    path: "src/hunked.rs".into(),
                    hunk_idx: 0,
                    line_idx: 0,
                },
                DiffRow::DiffLine {
                    path: "src/hunked.rs".into(),
                    hunk_idx: 0,
                    line_idx: 1,
                },
                DiffRow::FileTruncated {
                    path: "src/hunked.rs".into(),
                },
                DiffRow::FileHeader {
                    path: "src/loading.rs".into(),
                },
                DiffRow::FileStatus {
                    path: "src/loading.rs".into(),
                    message: "Đang tải nội dung diff...".into(),
                    is_error: false,
                },
                DiffRow::FileHeader {
                    path: "src/errored.rs".into(),
                },
                DiffRow::FileStatus {
                    path: "src/errored.rs".into(),
                    message: "read failed".into(),
                    is_error: true,
                },
                DiffRow::FileHeader {
                    path: "assets/bin.png".into(),
                },
                DiffRow::FileStatus {
                    path: "assets/bin.png".into(),
                    message: "Tệp nhị phân — không hỗ trợ hiển thị diff dạng văn bản.".into(),
                    is_error: false,
                },
                DiffRow::FileHeader {
                    path: "src/empty.rs".into(),
                },
                DiffRow::FileStatus {
                    path: "src/empty.rs".into(),
                    message: "Không có thay đổi văn bản để hiển thị.".into(),
                    is_error: false,
                },
                DiffRow::FileHeader {
                    path: "src/collapsed.rs".into(),
                },
            ]
        );

        // Opening a new-session draft yields empty diff rows.
        assert_eq!(state.begin_new_session_draft(), Ok(()));
        assert!(state.build_diff_rows().is_empty());
    }

    #[test]
    fn turn_completed_invalidates_session_diff_cache_and_draft_resets_mode_to_chat() {
        use agent_desk_core::gitdiff::{DiffFileStatus, SessionFileDiff};

        let mut s1 = make_session("s1");
        s1.workspace_path = "/ws/alpha".into();
        s1.updated_at_ms = 200;
        let mut s2 = make_session("s2");
        s2.workspace_path = "/ws/beta".into();
        s2.updated_at_ms = 100;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1.clone(), s2.clone()],
            ..WorkspaceSnapshot::default()
        });

        // Cache diffs for both s1 and s2.
        let s1_gen = state.begin_diff_summary_load("s1");
        assert!(state.apply_diff_summary_result(
            "s1",
            s1_gen,
            Ok(make_diff_summary(
                "s1",
                true,
                false,
                vec![make_diff_file(
                    "a.rs",
                    DiffFileStatus::Modified,
                    false,
                    false
                )]
            ))
        ));
        let s1_inflight_summary = state.begin_diff_summary_load("s1");
        let s1_inflight_file = state.begin_diff_file_load("s1", "a.rs");

        let s2_gen = state.begin_diff_summary_load("s2");
        assert!(state.apply_diff_summary_result(
            "s2",
            s2_gen,
            Ok(make_diff_summary(
                "s2",
                true,
                false,
                vec![make_diff_file("b.rs", DiffFileStatus::Added, false, false)]
            ))
        ));

        // Even while on Chat mode, TurnCompleted invalidates s1's diff cache and bumps generations.
        state.set_chat_view_mode(ChatViewMode::Chat);
        let _effect = state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s1".into(),
                cancelled: false,
                error: None,
            },
            300,
        );
        assert_eq!(state.active_diff_file_count(), None);
        assert!(
            state
                .diff_by_session
                .get("s1")
                .expect("s1 diff entry")
                .summary
                .is_none()
        );
        assert!(
            !state
                .diff_by_session
                .get("s1")
                .expect("s1 diff entry")
                .loading
        );
        // Stale pre-TurnCompleted summary & file responses for s1 must be rejected.
        assert!(!state.apply_diff_summary_result(
            "s1",
            s1_inflight_summary,
            Ok(make_diff_summary("s1", true, false, Vec::new()))
        ));
        assert!(!state.apply_diff_file_result(
            "s1",
            "a.rs",
            s1_inflight_file,
            Ok(SessionFileDiff::default())
        ));
        // s2 remains cached.
        assert!(
            state
                .diff_by_session
                .get("s2")
                .expect("s2 diff entry")
                .summary
                .is_some()
        );

        // replace_snapshot preserves chat_view_mode and diff_by_session.
        state.set_chat_view_mode(ChatViewMode::Diff);
        state.replace_snapshot(WorkspaceSnapshot {
            sessions: vec![s1, s2],
            ..WorkspaceSnapshot::default()
        });
        assert_eq!(state.chat_view_mode, ChatViewMode::Diff);
        assert!(
            state
                .diff_by_session
                .get("s2")
                .expect("s2 diff entry")
                .summary
                .is_some()
        );

        // invalidate_all_diffs clears s2's cached summary too.
        state.invalidate_all_diffs();
        assert!(
            state
                .diff_by_session
                .get("s2")
                .expect("s2 diff entry")
                .summary
                .is_none()
        );

        // begin_new_session_draft resets chat_view_mode back to Chat.
        assert_eq!(state.chat_view_mode, ChatViewMode::Diff);
        assert_eq!(state.begin_new_session_draft(), Ok(()));
        assert_eq!(state.chat_view_mode, ChatViewMode::Chat);
    }

    mod e2e_acp_integration {
        use std::collections::VecDeque;
        use std::io::{self, BufRead, BufReader, Read, Write};
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Condvar, Mutex, mpsc};
        use std::thread;
        use std::time::{Duration, Instant};

        use agent_desk_core::acp::{
            AcpConfig, AcpEvent, AcpManager, AcpStarter, AcpTransport, RpcIncoming, parse_rpc_line,
        };
        use agent_desk_core::models::{
            AgentType, CoreError, Project, SessionStatus, WorkspaceSnapshot,
        };

        use super::super::{AcpUiEffect, ChatRow, ComposerEligibility, WorkspaceState};
        use super::make_session;

        struct MemPipeState {
            buf: VecDeque<u8>,
            closed: bool,
        }

        #[derive(Clone)]
        struct MemPipeControl {
            shared: Arc<(Mutex<MemPipeState>, Condvar)>,
        }

        impl MemPipeControl {
            fn force_close(&self) {
                let (lock, cvar) = &*self.shared;
                let mut state = lock.lock().expect("mempipe lock");
                state.closed = true;
                cvar.notify_all();
            }
        }

        struct MemPipeReader {
            shared: Arc<(Mutex<MemPipeState>, Condvar)>,
        }

        impl Read for MemPipeReader {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                if out.is_empty() {
                    return Ok(0);
                }
                let (lock, cvar) = &*self.shared;
                let mut state = lock.lock().expect("mempipe lock");
                while state.buf.is_empty() && !state.closed {
                    state = cvar.wait(state).expect("mempipe wait");
                }
                if state.buf.is_empty() {
                    return Ok(0);
                }
                let count = out.len().min(state.buf.len());
                for byte in out.iter_mut().take(count) {
                    *byte = state.buf.pop_front().expect("checked non-empty");
                }
                Ok(count)
            }
        }

        struct MemPipeWriter {
            shared: Arc<(Mutex<MemPipeState>, Condvar)>,
        }

        impl Write for MemPipeWriter {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                let (lock, cvar) = &*self.shared;
                let mut state = lock.lock().expect("mempipe lock");
                if state.closed {
                    return Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed"));
                }
                state.buf.extend(data);
                cvar.notify_all();
                Ok(data.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        impl Drop for MemPipeWriter {
            fn drop(&mut self) {
                let (lock, cvar) = &*self.shared;
                let mut state = lock.lock().expect("mempipe lock");
                state.closed = true;
                cvar.notify_all();
            }
        }

        fn mem_pipe() -> (MemPipeReader, MemPipeWriter, MemPipeControl) {
            let shared = Arc::new((
                Mutex::new(MemPipeState {
                    buf: VecDeque::new(),
                    closed: false,
                }),
                Condvar::new(),
            ));
            (
                MemPipeReader {
                    shared: Arc::clone(&shared),
                },
                MemPipeWriter {
                    shared: Arc::clone(&shared),
                },
                MemPipeControl { shared },
            )
        }

        fn write_raw_line(writer: &mut impl Write, line: &str) {
            let _ = writer.write_all(line.as_bytes());
            let _ = writer.write_all(b"\n");
            let _ = writer.flush();
        }

        fn read_rpc_line(reader: &mut BufReader<MemPipeReader>) -> Option<RpcIncoming> {
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => return None,
                    Ok(_) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        return Some(
                            parse_rpc_line(trimmed).expect("valid JSON-RPC line from AcpManager"),
                        );
                    }
                    Err(_) => return None,
                }
            }
        }

        type ServerFn = Box<dyn Fn(BufReader<MemPipeReader>, MemPipeWriter) + Send + Sync>;

        struct ScriptedE2eStarter {
            server_threads: Mutex<Vec<thread::JoinHandle<()>>>,
            handler: Arc<dyn Fn() -> Result<ServerFn, CoreError> + Send + Sync>,
        }

        impl ScriptedE2eStarter {
            fn new(
                handler: impl Fn() -> Result<ServerFn, CoreError> + Send + Sync + 'static,
            ) -> Arc<Self> {
                Arc::new(Self {
                    server_threads: Mutex::new(Vec::new()),
                    handler: Arc::new(handler),
                })
            }

            fn join_servers(&self) {
                let handles =
                    std::mem::take(&mut *self.server_threads.lock().expect("threads lock"));
                for handle in handles {
                    handle.join().expect("scripted ACP server thread panicked");
                }
            }
        }

        impl AcpStarter for ScriptedE2eStarter {
            fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
                let server_fn = (self.handler)()?;
                let (stdin_r, stdin_w, stdin_ctrl) = mem_pipe();
                let (stdout_r, stdout_w, stdout_ctrl) = mem_pipe();

                let handle = thread::spawn(move || {
                    server_fn(BufReader::new(stdin_r), stdout_w);
                });
                self.server_threads
                    .lock()
                    .expect("threads lock")
                    .push(handle);

                Ok(AcpTransport {
                    stdin: Box::new(stdin_w),
                    stdout: Box::new(stdout_r),
                    stderr: None,
                    shutdown: Box::new(move || {
                        stdin_ctrl.force_close();
                        stdout_ctrl.force_close();
                    }),
                })
            }
        }

        fn recv_event(rx: &mpsc::Receiver<AcpEvent>, deadline: Instant) -> AcpEvent {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or(Duration::ZERO);
            assert!(
                !remaining.is_zero(),
                "timed out waiting for next AcpEvent from AcpManager"
            );
            rx.recv_timeout(remaining)
                .expect("expected AcpEvent before timeout")
        }

        #[test]
        fn end_to_end_acp_manager_to_workspace_state_happy_path() {
            let saw_permission_allowed = Arc::new(AtomicBool::new(false));
            let saw_perm_srv = Arc::clone(&saw_permission_allowed);

            let starter = ScriptedE2eStarter::new(move || {
                let saw_perm_srv = Arc::clone(&saw_perm_srv);
                Ok(Box::new(move |mut reader, mut writer| {
                    // 1. initialize
                    let Some(RpcIncoming::Request { id, method, .. }) = read_rpc_line(&mut reader)
                    else {
                        panic!("expected initialize request");
                    };
                    assert_eq!(method, "initialize");
                    write_raw_line(
                        &mut writer,
                        &format!(
                            r#"{{"jsonrpc":"2.0","id":{id},"result":{{"protocolVersion":1}}}}"#
                        ),
                    );

                    // 2. session/new
                    let Some(RpcIncoming::Request { id, method, params }) =
                        read_rpc_line(&mut reader)
                    else {
                        panic!("expected session/new request");
                    };
                    assert_eq!(method, "session/new");
                    assert!(
                        params.to_string().contains("/tmp/alpha"),
                        "unexpected session/new params: {params}"
                    );
                    write_raw_line(
                        &mut writer,
                        &format!(
                            r#"{{"jsonrpc":"2.0","id":{id},"result":{{"sessionId":"sess-e2e-1"}}}}"#
                        ),
                    );

                    // 3. session/prompt
                    let Some(RpcIncoming::Request {
                        id: prompt_id,
                        method,
                        params,
                    }) = read_rpc_line(&mut reader)
                    else {
                        panic!("expected session/prompt request");
                    };
                    assert_eq!(method, "session/prompt");
                    let params_text = params.to_string();
                    assert!(params_text.contains("sess-e2e-1"));
                    assert!(params_text.contains("Kiểm tra tích hợp ACP"));

                    // Emit thought, tool activity, and initial message chunk.
                    write_raw_line(
                        &mut writer,
                        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-e2e-1","update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"Đang đọc workspace..."}}}}"#,
                    );
                    write_raw_line(
                        &mut writer,
                        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-e2e-1","update":{"sessionUpdate":"tool_call_update","title":"cargo test --workspace"}}}"#,
                    );
                    write_raw_line(
                        &mut writer,
                        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-e2e-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Đang kiểm tra..."}}}}"#,
                    );

                    // Request permission and block until client approves.
                    write_raw_line(
                        &mut writer,
                        r#"{"jsonrpc":"2.0","id":701,"method":"session/request_permission","params":{"sessionId":"sess-e2e-1","toolCall":{"toolCallId":"tc-e2e","kind":"run_command","title":"","rawInput":{"CommandLine":"cargo test"}},"options":[{"optionId":"allow-once-e2e","name":"Allow once","kind":"allow_once"},{"optionId":"reject-once-e2e","name":"Reject once","kind":"reject_once"}]}}"#,
                    );

                    let Some(RpcIncoming::Response { id, result, error }) =
                        read_rpc_line(&mut reader)
                    else {
                        panic!("expected permission response");
                    };
                    assert_eq!(id.to_string(), "701");
                    assert!(error.is_none());
                    let result_json = result.expect("permission result payload").to_string();
                    assert!(
                        result_json.contains(r#""outcome":"selected""#)
                            && result_json.contains(r#""optionId":"allow-once-e2e""#),
                        "unexpected permission outcome: {result_json}"
                    );
                    saw_perm_srv.store(true, Ordering::Release);

                    // Stream final chunk with a leading space and finish the turn.
                    write_raw_line(
                        &mut writer,
                        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-e2e-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":" Hoàn tất!"}}}}"#,
                    );
                    write_raw_line(
                        &mut writer,
                        &format!(
                            r#"{{"jsonrpc":"2.0","id":{prompt_id},"result":{{"stopReason":"end_turn"}}}}"#
                        ),
                    );

                    while read_rpc_line(&mut reader).is_some() {}
                }))
            });

            let mut s_old = make_session("s-old");
            s_old.agent_type = AgentType::Antigravity;
            s_old.workspace_path = "/tmp/alpha".into();
            s_old.project_name = "Alpha".into();
            s_old.updated_at_ms = 1_000;

            let mut state = WorkspaceState::new(WorkspaceSnapshot {
                projects: vec![Project {
                    id: "p-alpha".into(),
                    name: "Alpha".into(),
                    path: "/tmp/alpha".into(),
                    ..Project::default()
                }],
                sessions: vec![s_old],
                ..WorkspaceSnapshot::default()
            });

            state.begin_new_session_draft().expect("draft should open");
            state.mark_draft_submitting();
            assert_eq!(
                state.composer_eligibility(),
                ComposerEligibility::DisabledCreatingSession
            );

            let (manager, rx) = AcpManager::new(AcpConfig {
                binary_path: Some(PathBuf::from("/fake/agy")),
                app_data_dir: "antigravity".to_string(),
                disable_sandbox: false,
                starter: starter.clone(),
            });

            let prompt = "Kiểm tra tích hợp ACP\nChi tiết bước 2".to_string();
            manager
                .start_session("/tmp/alpha".to_string(), prompt.clone())
                .expect("start_session dispatches cleanly");

            let deadline = Instant::now() + Duration::from_secs(5);
            let mut now_ms = 2_000_i64;

            // Phase 1: SessionCreated -> synthetic session selected, StreamingTurn active.
            let ev_created = recv_event(&rx, deadline);
            assert!(
                matches!(&ev_created, AcpEvent::SessionCreated { session_id, .. } if session_id == "sess-e2e-1"),
                "expected SessionCreated first, got {ev_created:?}"
            );
            let eff_created = state.apply_acp_event(ev_created, now_ms);
            assert_eq!(
                eff_created,
                AcpUiEffect {
                    inbox_changed: true,
                    chat_reset: true,
                    chat_tail_updated: false,
                    reload_workspace: false,
                    reload_session_id: None,
                    restore_prompt: None,
                }
            );
            assert!(state.new_session_draft.is_none());
            assert_eq!(state.selected_session_id.as_deref(), Some("sess-e2e-1"));
            assert!(state.synthetic_sessions.contains_key("sess-e2e-1"));
            assert_eq!(
                state.active_session().map(|s| s.title.as_str()),
                Some("Kiểm tra tích hợp ACP")
            );
            assert_eq!(
                state.effective_session_status(state.active_session().expect("active session")),
                SessionStatus::Running
            );
            assert_eq!(
                state.composer_eligibility(),
                ComposerEligibility::DisabledBusyLocalTurn
            );
            assert_eq!(state.build_chat_rows(), vec![ChatRow::StreamingTurn]);

            // Phase 2: Streaming updates + PermissionRequested -> WaitingPermission badge & turn content.
            let perm_id = loop {
                now_ms += 50;
                let ev = recv_event(&rx, deadline);
                match &ev {
                    AcpEvent::Update { .. } => {
                        let eff = state.apply_acp_event(ev, now_ms);
                        assert!(eff.chat_tail_updated);
                        assert!(!eff.chat_reset);
                    }
                    AcpEvent::PermissionRequested(info) => {
                        let pid = info.id.clone();
                        let eff = state.apply_acp_event(ev, now_ms);
                        assert!(eff.inbox_changed);
                        break pid;
                    }
                    other => panic!("unexpected event before PermissionRequested: {other:?}"),
                }
            };

            let mid_turn = state
                .active_streaming_turn()
                .expect("streaming turn must remain active while waiting for permission");
            assert_eq!(mid_turn.user_prompt, prompt);
            assert_eq!(mid_turn.thinking_text, "Đang đọc workspace...");
            assert_eq!(mid_turn.activity, "cargo test --workspace");
            assert_eq!(mid_turn.assistant_text, "Đang kiểm tra...");

            let pending = state.pending_permissions_for_active();
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].id, perm_id);
            assert_eq!(pending[0].tool_name, "run_command");
            assert_eq!(pending[0].summary, "cargo test");
            assert_eq!(
                state.effective_session_status(state.active_session().expect("active session")),
                SessionStatus::WaitingPermission
            );
            assert!(
                state
                    .partitioned_sessions()
                    .active
                    .iter()
                    .any(|s| s.id == "sess-e2e-1")
            );

            // Phase 3: Approve permission -> PermissionResolved -> final Update -> TurnCompleted.
            manager
                .decide_permission(&perm_id, true)
                .expect("decide_permission(true) succeeds");

            let mut saw_perm_resolved = false;
            let mut saw_final_chunk = false;
            let final_effect = loop {
                now_ms += 50;
                let ev = recv_event(&rx, deadline);
                match &ev {
                    AcpEvent::PermissionResolved {
                        perm_id: resolved_id,
                        session_id,
                    } => {
                        assert_eq!(resolved_id, &perm_id);
                        assert_eq!(session_id, "sess-e2e-1");
                        let eff = state.apply_acp_event(ev, now_ms);
                        assert!(eff.inbox_changed);
                        assert!(state.pending_permissions_for_active().is_empty());
                        assert_eq!(
                            state.effective_session_status(
                                state.active_session().expect("active session")
                            ),
                            SessionStatus::Running
                        );
                        saw_perm_resolved = true;
                    }
                    AcpEvent::Update { .. } => {
                        let eff = state.apply_acp_event(ev, now_ms);
                        assert!(eff.chat_tail_updated);
                        let turn = state
                            .active_streaming_turn()
                            .expect("streaming turn still active on final chunk");
                        assert_eq!(turn.assistant_text, "Đang kiểm tra... Hoàn tất!");
                        saw_final_chunk = true;
                    }
                    AcpEvent::TurnCompleted {
                        session_id,
                        cancelled,
                        error,
                    } => {
                        assert_eq!(session_id, "sess-e2e-1");
                        assert!(!cancelled);
                        assert_eq!(*error, None);
                        break state.apply_acp_event(ev, now_ms);
                    }
                    other => panic!("unexpected event after permission approval: {other:?}"),
                }
            };

            assert!(saw_perm_resolved, "must observe PermissionResolved");
            assert!(saw_final_chunk, "must observe post-permission Update chunk");
            assert_eq!(
                final_effect,
                AcpUiEffect {
                    inbox_changed: true,
                    chat_reset: true,
                    chat_tail_updated: false,
                    reload_workspace: true,
                    reload_session_id: Some("sess-e2e-1".to_string()),
                    restore_prompt: None,
                }
            );
            assert!(state.active_streaming_turn().is_none());
            assert!(state.pending_permissions_for_active().is_empty());
            assert!(state.active_session_error().is_none());
            let final_session = state.active_session().expect("synthetic session remains");
            assert_eq!(
                state.effective_session_status(final_session),
                SessionStatus::Idle
            );
            assert!(!state.has_external_running_status(final_session));
            assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);

            manager.shutdown();
            starter.join_servers();
            assert!(saw_permission_allowed.load(Ordering::Acquire));
        }

        #[test]
        fn end_to_end_acp_manager_session_create_failed_restores_prompt_and_unlocks_draft() {
            let mut state = WorkspaceState::new(WorkspaceSnapshot {
                projects: vec![Project {
                    id: "p-alpha".into(),
                    name: "Alpha".into(),
                    path: "/tmp/alpha".into(),
                    ..Project::default()
                }],
                ..WorkspaceSnapshot::default()
            });

            // Case 1: AcpStarter::start returns a spawn error before session creation.
            let spawn_fail_starter = ScriptedE2eStarter::new(|| {
                Err(CoreError::Acp(
                    "spawn failed: permission denied".to_string(),
                ))
            });
            let (mgr_spawn_fail, rx_spawn_fail) = AcpManager::new(AcpConfig {
                binary_path: Some(PathBuf::from("/fake/agy")),
                app_data_dir: "antigravity".to_string(),
                disable_sandbox: false,
                starter: spawn_fail_starter.clone(),
            });

            state.begin_new_session_draft().expect("draft opens");
            state.mark_draft_submitting();
            assert_eq!(
                state.composer_eligibility(),
                ComposerEligibility::DisabledCreatingSession
            );

            let prompt_spawn = "  Giữ nguyên prompt khi lỗi spawn  ".to_string();
            mgr_spawn_fail
                .start_session("/tmp/alpha".to_string(), prompt_spawn.clone())
                .expect("start_session queues async startup");

            let deadline = Instant::now() + Duration::from_secs(5);
            let ev_spawn_fail = recv_event(&rx_spawn_fail, deadline);
            assert!(matches!(
                ev_spawn_fail,
                AcpEvent::SessionCreateFailed { .. }
            ));
            let eff_spawn_fail = state.apply_acp_event(ev_spawn_fail, 1_500);
            assert_eq!(eff_spawn_fail.restore_prompt, Some(prompt_spawn));
            assert_eq!(
                state.new_session_draft.as_ref().map(|d| d.submitting),
                Some(false)
            );
            assert!(
                state
                    .load_error
                    .as_deref()
                    .is_some_and(|err| err.contains("spawn failed")),
                "expected spawn error in load_error, got {:?}",
                state.load_error
            );
            assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);
            assert!(state.synthetic_sessions.is_empty());
            assert!(state.streaming_turns.is_empty());

            mgr_spawn_fail.shutdown();
            spawn_fail_starter.join_servers();

            // Case 2: session/new returns a JSON-RPC error -> unlocks draft & restores prompt.
            let rpc_err_starter = ScriptedE2eStarter::new(|| {
                Ok(Box::new(|mut reader, mut writer| {
                    let Some(RpcIncoming::Request { id, method, .. }) = read_rpc_line(&mut reader)
                    else {
                        panic!("expected initialize request");
                    };
                    assert_eq!(method, "initialize");
                    write_raw_line(
                        &mut writer,
                        &format!(
                            r#"{{"jsonrpc":"2.0","id":{id},"result":{{"protocolVersion":1}}}}"#
                        ),
                    );

                    let Some(RpcIncoming::Request { id, method, .. }) = read_rpc_line(&mut reader)
                    else {
                        panic!("expected session/new request");
                    };
                    assert_eq!(method, "session/new");
                    write_raw_line(
                        &mut writer,
                        &format!(
                            r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32000,"message":"workspace unavailable"}}}}"#
                        ),
                    );

                    while read_rpc_line(&mut reader).is_some() {}
                }))
            });
            let (mgr_rpc_err, rx_rpc_err) = AcpManager::new(AcpConfig {
                binary_path: Some(PathBuf::from("/fake/agy")),
                app_data_dir: "antigravity".to_string(),
                disable_sandbox: false,
                starter: rpc_err_starter.clone(),
            });

            state.mark_draft_submitting();
            assert!(state.load_error.is_none());
            assert_eq!(
                state.composer_eligibility(),
                ComposerEligibility::DisabledCreatingSession
            );

            let prompt_rpc = "Prompt lỗi session/new".to_string();
            mgr_rpc_err
                .start_session("/tmp/alpha".to_string(), prompt_rpc.clone())
                .expect("start_session queues async startup");

            let deadline = Instant::now() + Duration::from_secs(5);
            let ev_rpc_fail = recv_event(&rx_rpc_err, deadline);
            assert!(matches!(ev_rpc_fail, AcpEvent::SessionCreateFailed { .. }));
            let eff_rpc_fail = state.apply_acp_event(ev_rpc_fail, 2_500);
            assert_eq!(eff_rpc_fail.restore_prompt, Some(prompt_rpc));
            assert_eq!(
                state.new_session_draft.as_ref().map(|d| d.submitting),
                Some(false)
            );
            assert!(
                state
                    .load_error
                    .as_deref()
                    .is_some_and(|err| err.contains("workspace unavailable")),
                "expected RPC error in load_error, got {:?}",
                state.load_error
            );
            assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);
            assert!(state.synthetic_sessions.is_empty());
            assert!(state.streaming_turns.is_empty());

            mgr_rpc_err.shutdown();
            rpc_err_starter.join_servers();
        }
    }
}
