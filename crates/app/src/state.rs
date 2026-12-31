use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::extensions_state::{ExtensionsTab, ExtensionsUiState, SkillModelHintState};
use crate::git_panel_state::GitPanelState;
use crate::git_workbench_state::{DIFF_GROUP_ORDER, GitWorkbenchState, InlineReviewCommentEntry};
use crate::gitforge_state::GitForgeUiState;
use crate::inbox_state::DEFAULT_VISIBLE_RECENT_THREADS;
use crate::notification_center_state::NotificationCenterState;
use crate::notifications::DesktopNotificationState;
use crate::project_manager_state::ProjectManagerState;
use crate::remote_access_state::RemoteAccessModalState;
use crate::voice_state::DesktopVoiceState;
use agent_desk_core::acp::{AcpEvent, AcpUpdateKind, AgentModelInfo, PendingPermissionInfo};
use agent_desk_core::agent_store::{
    SESSION_STOPPED_SUMMARY, agent_type_from_session_id, format_error_summary,
};
use agent_desk_core::antigravity::clean_session_summary;
use agent_desk_core::attachments::{
    ATTACHMENT_KIND_UPLOAD, ATTACHMENT_KIND_WORKSPACE, EMPTY_ATTACHMENT_PROMPT_FALLBACK,
};
use agent_desk_core::auto_approve::{AutoApproveConfig, AutoApproveScope};
use agent_desk_core::automation::AutomationJob;
use agent_desk_core::branch::strip_nested_handoff_blocks;
use agent_desk_core::coding_agent_install::{
    InstallState as AgentInstallState, detect_available_tools,
};
use agent_desk_core::coding_agent_quota::CodingAgentQuota;
use agent_desk_core::coding_agents::{
    AgentDiscoveryStatus, CodingAgentSettings, INTEGRATED_CODING_AGENTS,
};
use agent_desk_core::feature::{FeatureStatus, FeatureView};
use agent_desk_core::gitdiff::{
    DiffFileGroup, DiffFileSummary, DiffLineType, DiffSource, SessionDiffSummary, SessionFileDiff,
};
use agent_desk_core::metadata::{
    StateOverrides, apply_state_overrides_to_session, is_deleted_in_state_overrides,
    normalize_session_hierarchy_and_groups, resolve_root_session_id, session_belongs_to_project,
};
use agent_desk_core::model_catalog::AgentModelCatalog;
use agent_desk_core::models::{
    AgentType, ChatMessage, EditorsSnapshot, Project, ProjectCloneJob, PromptAttachment, Session,
    SessionBranchOrigin, SessionGroup, SessionLabel, SessionLifecycleState, SessionStatus,
    SubagentInfo, WorkspaceSnapshot,
};
use agent_desk_core::questions::{
    AskQuestionAnswer, AskQuestionItem, format_ask_question_answers_summary,
};
use agent_desk_core::reply_suggestions::{
    ReplySuggestionResult, get_reply_suggestions_for_messages,
};
use agent_desk_core::review_prompt::InlineReviewComment;
use agent_desk_core::skills::{SkillInfo, skills_for_workspace};
use agent_desk_core::spotlight::{normalize_search_text, score_spotlight_match};
use agent_desk_core::streaming::{StreamingBlock, apply_streaming_update};
use agent_desk_core::workflow::{WorkflowRun, WorkflowRunStatus, WorkflowTemplate};
use agent_desk_core::workspace::{
    SUBAGENT_STOP_GUARD_MS, WorkspaceSnapshotWithMeta, apply_live_subagent_overlay,
};
use agent_desk_server::is_external_permission_id;

use crate::attachment_state::AttachmentUiState;
use crate::automation_state::{AutomationUiState, automation_action_summary};
use crate::feature_state::{FeatureUiState, feature_status_label};
use crate::quote_reply::{QuoteReplyState, QuotedSelection, quote_target_key_for_session};
use crate::shell_layout::ShellLayout;
use crate::shortcuts::{ShortcutOverrides, ShortcutsModalState};
use crate::sidebar_view::ProjectAppearance;
use crate::split_layout::{SplitScopeKey, SplitWorkspaceManager};
use crate::theme::ThemeSelection;
use crate::workflow_state::{WorkflowTab, WorkflowUiState, workflow_run_status_label};

/// Default number of most recent messages displayed per session before pagination.
pub const DEFAULT_VISIBLE_MESSAGES: usize = 30;
const SYNTHETIC_TITLE_MAX_CHARS: usize = 80;

/// Window (10 minutes) in which an idle session counts as "Recently finished",
/// matching the Go `RECENTLY_FINISHED_WINDOW_MS`.
pub const RECENTLY_FINISHED_WINDOW_MS: i64 = 10 * 60 * 1000;
/// Tolerated clock skew (60s) for future `last_completed_at_ms` timestamps.
pub const RECENTLY_FINISHED_CLOCK_SKEW_MS: i64 = 60 * 1000;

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
        is_child: bool,
        child_count: usize,
        children_collapsed: bool,
    },
    ShowMore {
        remaining: usize,
    },
}

/// Reference to a runtime subagent rendered inline within a chat timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineSubagentEntry {
    pub id: String,
    pub fallback_name: String,
    pub fallback_role: String,
}

/// Flattened virtualized row entry for the Chat Stream `gpui::list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatRow {
    LoadMore { hidden_older: usize },
    BranchDivider,
    Message { message_index: usize },
    ToolGroup { message_indices: Vec<usize> },
    SubagentGroup { entries: Vec<InlineSubagentEntry> },
    SubagentsFallback { subagent_ids: Vec<String> },
    StreamingTurn,
    InlineScriptRun { run_id: u64 },
}

/// Active display mode for Column 3 (Chat stream, Git diff viewer, read-only runtime subagent transcript, or Workflows).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ChatViewMode {
    #[default]
    Chat,
    Diff,
    Subagent {
        parent_session_id: String,
        subagent_id: String,
    },
    Workflows,
    PullRequests,
    Extensions,
    Features,
}

/// Top-nav status filter for the session list. `Running` and `RecentlyFinished`
/// are mutually exclusive with each other (never both flags set at once).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionStatusFilter {
    #[default]
    All,
    Running,
    RecentlyFinished,
}

/// File scope filter for the session Git diff viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiffFilter {
    #[default]
    Task,
    All,
}

/// Per-session cached Git diff summary, lazy file patches, expansion state, inline comments,
/// workbench controls, and generation guards.
#[derive(Debug, Clone, Default)]
pub struct SessionDiffState {
    pub summary: Option<SessionDiffSummary>,
    pub loading: bool,
    pub error: Option<String>,
    pub filter: DiffFilter,
    pub collapsed_groups: HashSet<DiffFileGroup>,
    pub expanded_files: HashSet<String>,
    pub file_loading: HashSet<String>,
    pub file_patches: HashMap<String, SessionFileDiff>,
    pub file_errors: HashMap<String, String>,
    pub summary_generation: u64,
    pub file_generations: HashMap<String, u64>,
    #[allow(dead_code)]
    pub review_comments: Vec<InlineReviewCommentEntry>,
    #[allow(dead_code)]
    pub next_review_comment_id: u64,
    #[allow(dead_code)]
    pub workbench: GitWorkbenchState,
    pub inspected_commit: Option<agent_desk_core::gitops::commit::CommitLogEntry>,
}

impl SessionDiffState {
    /// Returns the number of staged files in the currently loaded diff summary.
    pub fn staged_file_count(&self) -> usize {
        self.summary
            .as_ref()
            .filter(|s| s.source == DiffSource::WorkingTree)
            .map(|s| {
                s.files
                    .iter()
                    .filter(|f| f.group == DiffFileGroup::Staged)
                    .count()
            })
            .unwrap_or(0)
    }
}

/// Flattened virtualized row entry for the Git Diff Viewer `gpui::list`.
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
    GroupHeader {
        group: DiffFileGroup,
        count: usize,
        collapsed: bool,
    },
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
        hunk_idx: usize,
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
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamingTurn {
    pub user_prompt: String,
    pub assistant_text: String,
    pub thinking_text: String,
    pub activity: String,
    pub blocks: Vec<StreamingBlock>,
    pub next_block_seq: u64,
    pub started_at_ms: i64,
    /// Prompt attachments carried by this turn (empty for text-only prompts).
    pub attachments: Vec<PromptAttachment>,
    /// Number of non-branch-context user messages already present in
    /// `messages_by_session` when this turn started (`None` if messages were
    /// not loaded yet). Used to hide the optimistic streaming user bubble once
    /// the persisted user message appears in `messages_by_session`.
    pub baseline_user_count: Option<usize>,
}

/// Counts non-branch-context user messages in `messages`.
pub fn count_non_branch_user_messages(messages: &[ChatMessage]) -> usize {
    messages
        .iter()
        .filter(|m| m.role.trim().eq_ignore_ascii_case("user") && !m.is_branch_context)
        .count()
}

fn streaming_attachment_key(att: &PromptAttachment) -> String {
    if att.kind == ATTACHMENT_KIND_UPLOAD && !att.id.is_empty() {
        format!("upload:{}", att.id)
    } else if att.kind == ATTACHMENT_KIND_WORKSPACE && !att.rel_path.is_empty() {
        format!("workspace:{}", att.rel_path)
    } else {
        format!(
            "other:{}:{}:{}:{}",
            att.kind, att.id, att.rel_path, att.name
        )
    }
}

fn prompt_attachments_match(a: &[PromptAttachment], b: &[PromptAttachment]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|(lhs, rhs)| streaming_attachment_key(lhs) == streaming_attachment_key(rhs))
}

fn strip_attached_workspace_files_suffix(text: &str) -> &str {
    const MARKER: &str = "\n\nAttached workspace file(s):";
    if let Some((head, tail)) = text.rsplit_once(MARKER)
        && tail
            .lines()
            .filter(|line| !line.trim().is_empty())
            .all(|line| line.trim_start().starts_with("- "))
    {
        head
    } else {
        text
    }
}

fn user_message_matches_streaming_turn(
    msg: &ChatMessage,
    turn: &StreamingTurn,
    allow_unhydrated_attachments: bool,
) -> bool {
    if !msg.role.trim().eq_ignore_ascii_case("user") || msg.is_branch_context {
        return false;
    }
    let msg_text_raw = strip_nested_handoff_blocks(&msg.content);
    let msg_text = msg_text_raw.trim();
    let msg_text_stripped = strip_attached_workspace_files_suffix(msg_text).trim();
    let turn_text_raw = strip_nested_handoff_blocks(&turn.user_prompt);
    let turn_text = turn_text_raw.trim();
    let text_matches = msg_text == turn_text
        || (!turn.attachments.is_empty() && msg_text_stripped == turn_text)
        || (turn_text.is_empty()
            && !turn.attachments.is_empty()
            && msg_text == EMPTY_ATTACHMENT_PROMPT_FALLBACK);
    if !text_matches {
        return false;
    }
    if turn.attachments.is_empty() {
        msg.attachments.is_empty()
    } else {
        prompt_attachments_match(&msg.attachments, &turn.attachments)
            || (allow_unhydrated_attachments && msg.attachments.is_empty())
    }
}

fn baseline_user_count_for_turn_start(
    messages: &[ChatMessage],
    prompt: &str,
    attachments: &[PromptAttachment],
    now_ms: i64,
) -> usize {
    let count = count_non_branch_user_messages(messages);
    if count == 0 {
        return 0;
    }
    let probe = StreamingTurn {
        user_prompt: prompt.to_string(),
        started_at_ms: now_ms,
        attachments: attachments.to_vec(),
        baseline_user_count: None,
        ..StreamingTurn::default()
    };
    if messages
        .last()
        .is_some_and(|last| user_message_matches_streaming_turn(last, &probe, true))
    {
        count.saturating_sub(1)
    } else {
        count
    }
}

fn has_persisted_turn_user_message(messages: &[ChatMessage], turn: &StreamingTurn) -> bool {
    let user_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role.trim().eq_ignore_ascii_case("user") && !m.is_branch_context)
        .map(|(idx, _)| idx)
        .collect();

    if let Some(baseline) = turn.baseline_user_count {
        return user_indices.len() > baseline
            && user_indices[baseline..]
                .iter()
                .any(|&idx| user_message_matches_streaming_turn(&messages[idx], turn, true));
    }

    if let Some(last) = messages.last()
        && user_message_matches_streaming_turn(last, turn, true)
    {
        return true;
    }
    if let Some(&last_user_idx) = user_indices.last() {
        let last_user = &messages[last_user_idx];
        let recent = last_user.created_at_ms > 0
            && last_user.created_at_ms >= turn.started_at_ms.saturating_sub(5_000);
        if recent && user_message_matches_streaming_turn(last_user, turn, true) {
            return true;
        }
    }
    false
}

/// Returns `true` when `render_streaming_turn` should still show the optimistic
/// user bubble for `turn`, and `false` once the matching persisted user message
/// is already present in `messages` (preventing duplicate user bubbles).
pub fn should_render_streaming_user_bubble(messages: &[ChatMessage], turn: &StreamingTurn) -> bool {
    if turn.user_prompt.trim().is_empty() && turn.attachments.is_empty() {
        return false;
    }
    !has_persisted_turn_user_message(messages, turn)
}

fn strip_all_whitespace(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Returns `true` when `all_messages[abs_index]` is the trailing in-progress
/// persisted assistant message written for the active `StreamingTurn` (for
/// example by `agent_store` or `handoff` during a background reload), so
/// `build_chat_rows` suppresses it while `ChatRow::StreamingTurn` is rendering.
fn is_in_progress_streaming_assistant_message(
    all_messages: &[ChatMessage],
    abs_index: usize,
    turn: &StreamingTurn,
) -> bool {
    if abs_index.saturating_add(1) != all_messages.len() {
        return false;
    }
    let msg = &all_messages[abs_index];
    if !msg.role.trim().eq_ignore_ascii_case("assistant")
        || msg.is_branch_context
        || !msg.tool_name.trim().is_empty()
    {
        return false;
    }
    if !has_persisted_turn_user_message(&all_messages[..abs_index], turn) {
        return false;
    }
    let msg_c = strip_all_whitespace(&msg.content);
    let turn_c = strip_all_whitespace(&turn.assistant_text);
    let content_overlaps = !msg_c.is_empty()
        && !turn_c.is_empty()
        && (turn_c.contains(&msg_c) || msg_c.contains(&turn_c));
    let msg_t = strip_all_whitespace(&msg.thinking);
    let turn_t = strip_all_whitespace(&turn.thinking_text);
    let thinking_overlaps = !msg_t.is_empty()
        && !turn_t.is_empty()
        && (turn_t.contains(&msg_t) || msg_t.contains(&turn_t));
    content_overlaps || thinking_overlaps
}

/// Source message snapshot context when drafting a branched Antigravity session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchDraftSource {
    pub session_id: String,
    pub session_title: String,
    pub step_index: i64,
    pub preview_snippet: String,
    pub snapshot_count: usize,
}

/// Optimistic first-turn payload captured when the user submits a
/// [`NewSessionDraft`], rendered immediately while ACP starts the process
/// and creates the session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PendingDraftSubmission {
    pub prompt: String,
    pub attachments: Vec<PromptAttachment>,
    pub started_at_ms: i64,
}

/// Draft state for starting a brand-new Antigravity session in Column 3.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewSessionDraft {
    pub project_name: String,
    pub workspace_path: String,
    pub submitting: bool,
    pub pending_submission: Option<PendingDraftSubmission>,
    pub parent_session_id: Option<String>,
    pub parent_session_title: Option<String>,
    pub group_id: Option<String>,
    pub group_name: Option<String>,
    pub branch_source: Option<BranchDraftSource>,
    /// Coding agent used when creating this new session (Antigravity or Cline).
    pub agent_type: AgentType,
    /// When `true`, launches the new session inside a dedicated git worktree and branch.
    pub isolate_worktree: bool,
    /// Optional custom branch name when `isolate_worktree` is enabled.
    pub worktree_branch_input: String,
    /// Cached git dirty status for `workspace_path` used for the smart-nudge banner.
    pub workspace_git_dirty: bool,
}

/// Objective signals used to suggest isolating a new session into its own git worktree.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionWorktreeNudge {
    pub active_sibling_count: usize,
    pub workspace_dirty: bool,
}

impl SessionWorktreeNudge {
    /// Returns `true` when at least one objective collision signal is present.
    pub fn should_suggest(&self) -> bool {
        self.active_sibling_count > 0 || self.workspace_dirty
    }

    /// Returns a concise single-line English nudge message when isolation is suggested.
    pub fn message(&self) -> Option<String> {
        if !self.should_suggest() {
            return None;
        }
        match (self.active_sibling_count, self.workspace_dirty) {
            (1, true) => Some(
                "1 other session is running with uncommitted changes — consider isolating worktree"
                    .to_string(),
            ),
            (n, true) if n > 1 => Some(format!(
                "{n} other sessions are running with uncommitted changes — consider isolating worktree"
            )),
            (1, false) => Some(
                "1 other session is running on this project — consider isolating worktree"
                    .to_string(),
            ),
            (n, false) if n > 1 => Some(format!(
                "{n} other sessions are running on this project — consider isolating worktree"
            )),
            (0, true) => {
                Some("Project has uncommitted changes — consider isolating worktree".to_string())
            }
            _ => None,
        }
    }

    /// Returns a compact badge-friendly nudge label that fits alongside composer pills.
    pub fn short_message(&self) -> Option<String> {
        if !self.should_suggest() {
            return None;
        }
        match (self.active_sibling_count, self.workspace_dirty) {
            (n, true) if n > 0 => Some(format!("{n} active · dirty")),
            (n, false) if n > 0 => Some(format!("{n} active")),
            (0, true) => Some("Uncommitted changes".to_string()),
            _ => None,
        }
    }
}

impl NewSessionDraft {
    /// Builds an optimistic [`StreamingTurn`] while this draft is submitting so
    /// Column 3 displays the user's first prompt and running indicator
    /// immediately before `AcpEvent::SessionCreated` arrives.
    pub fn optimistic_streaming_turn(&self) -> Option<StreamingTurn> {
        if !self.submitting {
            return None;
        }
        let pending = self.pending_submission.as_ref()?;
        if pending.prompt.trim().is_empty() && pending.attachments.is_empty() {
            return None;
        }
        Some(StreamingTurn {
            user_prompt: pending.prompt.clone(),
            activity: "Starting session...".to_string(),
            started_at_ms: pending.started_at_ms,
            attachments: pending.attachments.clone(),
            baseline_user_count: Some(0),
            ..StreamingTurn::default()
        })
    }
}

/// Queued follow-up prompt waiting for the active local ACP turn to finish cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedPrompt {
    pub id: u64,
    pub prompt: String,
    pub model: Option<String>,
    /// Optional target agent captured when the user queued the prompt mid-turn.
    pub agent_type: Option<AgentType>,
    /// Attachments stay `Draft` until the queued prompt is actually dispatched.
    pub attachments: Vec<PromptAttachment>,
}

/// Composer input eligibility derived from draft mode, active session metadata, workflow locks, and local turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerEligibility {
    Enabled,
    DisabledNonAntigravity,
    DisabledWorkflowLocked,
    QueueWhileBusy,
    DisabledNoWorkspacePath,
    DisabledCreatingSession,
}

impl ComposerEligibility {
    /// Returns `true` when the user can type and submit (either immediately or into the queue).
    pub fn is_editable(&self) -> bool {
        matches!(self, Self::Enabled | Self::QueueWhileBusy)
    }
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
    pub dispatch_next_queued: Option<(String, QueuedPrompt)>,
}

/// Draft selections and custom text tracked per `ask_question` permission card.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuestionWizardDraft {
    pub step_index: usize,
    pub selected_options: HashMap<usize, Vec<String>>,
    pub custom_texts: HashMap<usize, String>,
}

/// Currently open modal dialog in the desktop workspace.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ActiveModal {
    #[default]
    None,
    Spotlight,
    LabelManager,
    GroupManager {
        project_id: String,
    },
    MoveProject {
        session_id: String,
    },
    AttachParent {
        session_id: String,
    },
    DeleteSessionConfirm {
        session_id: String,
    },
    WorkflowTemplateEditor {
        template_id: Option<String>,
    },
    WorkflowRunLauncher {
        template_id: Option<String>,
        attach_session_id: Option<String>,
    },
    WorkflowAttachEditor,
    AutomationJobEditor,
    AutomationDeleteConfirm,
    Settings,
    Shortcuts,
    ProjectManager,
    GitForgeAccounts,
    GitForgeMergeConfirm,
    GitForgeCherryPick,
    #[allow(dead_code)]
    GitForgeAgentReview,
    #[allow(dead_code)]
    GitForgeSubmitReview,
    GitDiscardConfirm,
    GitReviewSession,
    VoiceSettings,
    Scripts,
}

/// Fullscreen image lightbox state, rendered as an overlay independent of
/// [`ActiveModal`] so opening it never closes an open modal or run editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageLightboxState {
    pub path: PathBuf,
    pub name: String,
}

/// Currently open session header popover in Column 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActiveHeaderPopover {
    #[default]
    None,
    Lifecycle,
    Labels,
    Group,
    SessionMenu,
}

/// Quick actions surfaced inside the Spotlight modal (`Cmd+K`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpotlightActionKind {
    NewSession,
    ReloadWorkspace,
    ToggleSidebar,
    ToggleKeepAwake,
    ToggleGlobalAutoApprove,
    OpenRemoteAccess,
    OpenShortcuts,
    OpenProjectManager,
    CleanIdleProjects,
    OpenActiveProjectInEditor,
    OpenActiveProjectInFinder,
    OpenFeatures,
    NewFeature,
    OpenPullRequests,
    OpenGitAccounts,
    RefreshPullRequests,
    OpenExtensionsSubagents,
    OpenExtensionsSkills,
    OpenExtensionsMcp,
    OpenExtensionsScripts,
    RescanExtensions,
    ToggleVoiceMode,
    ToggleVoiceListening,
    OpenVoiceSettings,
    OpenScripts,
    StopVoiceSpeaking,
    ReplayVoiceAnnouncement,
}

/// Typed payload for each selectable row inside Spotlight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpotlightItemKind {
    Session {
        session_id: String,
        is_pinned: bool,
        status: SessionStatus,
        lifecycle_state: Option<SessionLifecycleState>,
        label_ids: Vec<String>,
    },
    Project {
        project_name: String,
        session_count: usize,
    },
    Group {
        group_id: String,
        project_name: String,
    },
    Label {
        label_id: String,
        color: String,
        session_count: usize,
    },
    Action {
        action: SpotlightActionKind,
    },
    WorkflowTemplate {
        template_id: String,
    },
    WorkflowRun {
        run_id: String,
        status: WorkflowRunStatus,
        template_name: String,
    },
    AutomationJob {
        job_id: String,
        enabled: bool,
    },
    Feature {
        feature_id: String,
        status: FeatureStatus,
        done_tasks: usize,
        total_tasks: usize,
    },
}

/// Selectable entry displayed in the Spotlight result list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpotlightItem {
    pub kind: SpotlightItemKind,
    pub title: String,
    pub subtitle: String,
    pub score: u32,
}

impl SpotlightItem {
    /// Returns a stable key identifying the underlying item across list refreshes.
    pub fn identity_key(&self) -> String {
        match &self.kind {
            SpotlightItemKind::Session { session_id, .. } => format!("session:{session_id}"),
            SpotlightItemKind::Project { project_name, .. } => {
                format!("project:{}", normalize_project_key(project_name))
            }
            SpotlightItemKind::Group { group_id, .. } => format!("group:{group_id}"),
            SpotlightItemKind::Label { label_id, .. } => format!("label:{label_id}"),
            SpotlightItemKind::Action { action } => format!("action:{action:?}"),
            SpotlightItemKind::WorkflowTemplate { template_id } => {
                format!("workflow-template:{template_id}")
            }
            SpotlightItemKind::WorkflowRun { run_id, .. } => format!("workflow-run:{run_id}"),
            SpotlightItemKind::AutomationJob { job_id, .. } => format!("automation-job:{job_id}"),
            SpotlightItemKind::Feature { feature_id, .. } => format!("feature:{feature_id}"),
        }
    }
}

/// Flattened row entry for Spotlight (`SectionHeader` is skipped by keyboard navigation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpotlightRow {
    SectionHeader(String),
    Item(SpotlightItem),
}

impl SpotlightRow {
    /// Returns `true` when this row can receive keyboard selection focus.
    pub fn is_selectable(&self) -> bool {
        matches!(self, Self::Item(_))
    }

    /// Returns the inner [`SpotlightItem`] when this row is selectable.
    pub fn as_item(&self) -> Option<&SpotlightItem> {
        match self {
            Self::Item(item) => Some(item),
            Self::SectionHeader(_) => None,
        }
    }
}

/// Category filter chip inside the 2-pane Spotlight modal (`Cmd+K`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpotlightTypeFilter {
    #[default]
    All,
    Sessions,
    Projects,
    Groups,
    Actions,
}

impl SpotlightTypeFilter {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Projects,
        Self::Groups,
        Self::Sessions,
        Self::Actions,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Sessions => "Sessions",
            Self::Projects => "Projects",
            Self::Groups => "Groups",
            Self::Actions => "Actions",
        }
    }

    pub fn matches_item(self, kind: &SpotlightItemKind) -> bool {
        match self {
            Self::All => true,
            Self::Sessions => matches!(kind, SpotlightItemKind::Session { .. }),
            Self::Projects => matches!(kind, SpotlightItemKind::Project { .. }),
            Self::Groups => matches!(
                kind,
                SpotlightItemKind::Group { .. } | SpotlightItemKind::Label { .. }
            ),
            Self::Actions => matches!(
                kind,
                SpotlightItemKind::Action { .. }
                    | SpotlightItemKind::WorkflowTemplate { .. }
                    | SpotlightItemKind::WorkflowRun { .. }
                    | SpotlightItemKind::AutomationJob { .. }
                    | SpotlightItemKind::Feature { .. }
            ),
        }
    }
}

/// Per-category item counts displayed on Spotlight filter chips (matching Go).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SpotlightTypeCounts {
    pub all: usize,
    pub projects: usize,
    pub groups: usize,
    pub sessions: usize,
    pub actions: usize,
}

impl SpotlightTypeCounts {
    pub fn from_rows(rows: &[SpotlightRow]) -> Self {
        let mut counts = Self::default();
        for row in rows {
            if let Some(item) = row.as_item() {
                counts.all = counts.all.saturating_add(1);
                if SpotlightTypeFilter::Projects.matches_item(&item.kind) {
                    counts.projects = counts.projects.saturating_add(1);
                }
                if SpotlightTypeFilter::Groups.matches_item(&item.kind) {
                    counts.groups = counts.groups.saturating_add(1);
                }
                if SpotlightTypeFilter::Sessions.matches_item(&item.kind) {
                    counts.sessions = counts.sessions.saturating_add(1);
                }
                if SpotlightTypeFilter::Actions.matches_item(&item.kind) {
                    counts.actions = counts.actions.saturating_add(1);
                }
            }
        }
        counts
    }

    pub fn count_for(self, filter: SpotlightTypeFilter) -> usize {
        match filter {
            SpotlightTypeFilter::All => self.all,
            SpotlightTypeFilter::Projects => self.projects,
            SpotlightTypeFilter::Groups => self.groups,
            SpotlightTypeFilter::Sessions => self.sessions,
            SpotlightTypeFilter::Actions => self.actions,
        }
    }
}

/// Active keyboard pane inside the 2-pane Spotlight modal (`Tab` switches between panes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpotlightPaneFocus {
    #[default]
    Results,
    Actions,
}

/// Context action identifiers rendered in Spotlight's right-hand detail pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpotlightContextActionId {
    OpenSession,
    OpenInSplit,
    SplitDown,
    OpenInNewWindow,
    TogglePin,
    NewSubSession,
    RenameSession,
    OpenProjectInEditor,
    DeleteSession,
    FilterProject,
    NewSessionInProject,
    ToggleProjectAutoApprove,
    FilterGroup,
    NewSessionInGroup,
    FilterLabel,
    RunPrimary,
}

/// One action entry in Spotlight's right-hand detail pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpotlightContextAction {
    pub id: SpotlightContextActionId,
    pub label: String,
    pub shortcut_hint: Option<&'static str>,
    pub badge: Option<String>,
    pub is_danger: bool,
    pub disabled: bool,
    pub disabled_reason: Option<String>,
}

/// Status dot tone displayed in Spotlight's detail header (matches Go `statusDot`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpotlightStatusDot {
    Run,
    Warn,
    Error,
    Idle,
}

/// Semantic tone for badges rendered in Spotlight's detail header (matches Go).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpotlightBadgeTone {
    Default,
    Accent,
    Positive,
    Warn,
}

/// One badge pill in Spotlight's detail header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpotlightPreviewBadge {
    pub label: String,
    pub tone: SpotlightBadgeTone,
}

/// Preview metadata rendered at the top of Spotlight's right-hand detail pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpotlightPreview {
    pub kind_label: &'static str,
    pub title: String,
    pub subtitle: String,
    pub stats_text: String,
    pub status_dot: Option<SpotlightStatusDot>,
    pub badges: Vec<SpotlightPreviewBadge>,
    pub label_ids: Vec<String>,
    pub lifecycle_state: Option<SessionLifecycleState>,
    pub project_name_for_color: Option<String>,
    pub is_sub_session: bool,
    pub summary_text: Option<String>,
}

/// Pure, GPU-free state for the Spotlight search modal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SpotlightState {
    pub query: String,
    pub rows: Vec<SpotlightRow>,
    pub selected_row_index: Option<usize>,
    pub type_filter: SpotlightTypeFilter,
    pub type_counts: SpotlightTypeCounts,
    pub active_pane: SpotlightPaneFocus,
    pub selected_action_index: usize,
}

impl SpotlightState {
    /// Returns the first selectable row index in `rows`, if any.
    pub fn first_selectable_index(&self) -> Option<usize> {
        self.rows.iter().position(SpotlightRow::is_selectable)
    }

    /// Returns the currently highlighted [`SpotlightItem`], if any.
    pub fn active_item(&self) -> Option<&SpotlightItem> {
        self.selected_row_index
            .and_then(|idx| self.rows.get(idx))
            .and_then(SpotlightRow::as_item)
    }

    /// Switches Spotlight's active category filter and resets focus back to the results list.
    pub fn set_type_filter(&mut self, filter: SpotlightTypeFilter) {
        self.type_filter = filter;
        self.active_pane = SpotlightPaneFocus::Results;
        self.selected_action_index = 0;
    }

    /// Moves keyboard focus into the right-hand actions pane, ensuring selection lands on
    /// an enabled action (first enabled action when the current slot is disabled/out-of-bounds).
    pub fn focus_actions_pane_for(&mut self, actions: &[SpotlightContextAction]) {
        let Some(first_enabled) = actions.iter().position(|act| !act.disabled) else {
            return;
        };
        self.active_pane = SpotlightPaneFocus::Actions;
        let current_valid = actions
            .get(self.selected_action_index)
            .is_some_and(|act| !act.disabled);
        if !current_valid {
            self.selected_action_index = first_enabled;
        }
    }

    /// Returns keyboard focus to the left-hand results list.
    pub fn focus_results_pane(&mut self) {
        self.active_pane = SpotlightPaneFocus::Results;
    }

    /// Highlights a selectable result row (e.g. on mouse hover) and returns `true` when state changed.
    pub fn highlight_row(&mut self, row_index: usize) -> bool {
        if !self
            .rows
            .get(row_index)
            .is_some_and(SpotlightRow::is_selectable)
        {
            return false;
        }
        let changed = self.selected_row_index != Some(row_index)
            || self.active_pane != SpotlightPaneFocus::Results;
        self.active_pane = SpotlightPaneFocus::Results;
        self.selected_row_index = Some(row_index);
        self.selected_action_index = 0;
        changed
    }

    /// Highlights an enabled action row in the detail pane (e.g. on mouse hover).
    pub fn highlight_action(
        &mut self,
        action_index: usize,
        actions: &[SpotlightContextAction],
    ) -> bool {
        if actions.get(action_index).is_none_or(|act| act.disabled) {
            return false;
        }
        let changed = self.active_pane != SpotlightPaneFocus::Actions
            || self.selected_action_index != action_index;
        self.active_pane = SpotlightPaneFocus::Actions;
        self.selected_action_index = action_index;
        changed
    }

    /// Moves selection inside the right-hand actions list, skipping disabled actions and wrapping safely.
    pub fn move_action_selection(&mut self, delta: i32, actions: &[SpotlightContextAction]) {
        let enabled: Vec<usize> = actions
            .iter()
            .enumerate()
            .filter_map(|(idx, act)| (!act.disabled).then_some(idx))
            .collect();
        if enabled.is_empty() {
            self.selected_action_index = 0;
            return;
        }
        let current_pos = enabled
            .iter()
            .position(|&idx| idx == self.selected_action_index);
        let next_pos = match current_pos {
            Some(pos) => {
                let len = enabled.len();
                if delta > 0 {
                    let step = (delta as usize) % len;
                    pos.saturating_add(step) % len
                } else if delta < 0 {
                    let step = (delta.unsigned_abs() as usize) % len;
                    pos.saturating_add(len).saturating_sub(step) % len
                } else {
                    pos
                }
            }
            None => {
                if delta < 0 {
                    enabled.len().saturating_sub(1)
                } else {
                    0
                }
            }
        };
        if let Some(&idx) = enabled.get(next_pos) {
            self.selected_action_index = idx;
        }
    }

    /// Moves selection by `delta`, skipping `SectionHeader` rows and wrapping safely across ends.
    pub fn move_selection(&mut self, delta: i32) {
        let item_indices: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(idx, row)| row.is_selectable().then_some(idx))
            .collect();
        if item_indices.is_empty() {
            self.selected_row_index = None;
            return;
        }

        let current_pos = self
            .selected_row_index
            .and_then(|cur| item_indices.iter().position(|&idx| idx == cur));

        let next_pos = match current_pos {
            Some(pos) => {
                let len = item_indices.len();
                if delta > 0 {
                    let step = (delta as usize) % len;
                    pos.saturating_add(step) % len
                } else if delta < 0 {
                    let step = (delta.unsigned_abs() as usize) % len;
                    pos.saturating_add(len).saturating_sub(step) % len
                } else {
                    pos
                }
            }
            None => {
                if delta < 0 {
                    item_indices.len().saturating_sub(1)
                } else {
                    0
                }
            }
        };

        self.selected_row_index = item_indices.get(next_pos).copied();
    }
}

/// Pure state for inline session title editing in Column 3 header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineRenameState {
    pub session_id: String,
    pub submitting: bool,
}

/// Pure state for creating, editing, and two-step deleting labels inside `LabelManager`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LabelFormState {
    pub editing_label_id: Option<String>,
    pub color: Option<String>,
    pub pending_delete_label_id: Option<String>,
    pub submitting: bool,
}

impl LabelFormState {
    /// Populates the form to edit an existing label and clears any pending deletion confirmation.
    pub fn start_edit(&mut self, label: &SessionLabel) {
        self.editing_label_id = Some(label.id.clone());
        self.color = Some(label.color.clone());
        self.pending_delete_label_id = None;
        self.submitting = false;
    }

    /// Arms two-step delete confirmation for `label_id` without modifying the edit target.
    pub fn request_delete(&mut self, label_id: String) {
        self.pending_delete_label_id = Some(label_id);
    }

    /// Cancels two-step delete confirmation.
    pub fn cancel_delete(&mut self) {
        self.pending_delete_label_id = None;
    }

    /// Resets the form back to create-new mode.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Pure state for creating, editing, assigning members, and two-step deleting groups inside `GroupManager`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GroupFormState {
    pub editing_group_id: Option<String>,
    pub pending_delete_group_id: Option<String>,
    pub member_session_ids: HashSet<String>,
}

impl GroupFormState {
    /// Populates the form to edit an existing group and its current member root session IDs.
    pub fn start_edit(
        &mut self,
        group: &SessionGroup,
        member_session_ids: impl IntoIterator<Item = String>,
    ) {
        self.editing_group_id = Some(group.id.clone());
        self.pending_delete_group_id = None;
        self.member_session_ids = member_session_ids.into_iter().collect();
    }

    /// Toggles a root session ID in `member_session_ids`.
    pub fn toggle_member(&mut self, session_id: &str) {
        toggle_set_entry(&mut self.member_session_ids, session_id);
    }

    /// Arms two-step delete confirmation for `group_id` without modifying the edit target.
    pub fn request_delete(&mut self, group_id: String) {
        self.pending_delete_group_id = Some(group_id);
    }

    /// Cancels two-step delete confirmation.
    pub fn cancel_delete(&mut self) {
        self.pending_delete_group_id = None;
    }

    /// Resets the form back to create-new mode.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Pure, GPU-free UI state for the 3-column desktop workspace.
#[derive(Debug, Clone)]
pub struct WorkspaceState {
    pub snapshot: WorkspaceSnapshot,
    pub messages_by_session: HashMap<String, Vec<ChatMessage>>,
    pub load_error: Option<String>,
    pub sidebar_collapsed: bool,
    pub selected_project: Option<String>,
    pub selected_group_id: Option<String>,
    pub selected_lifecycle: Option<SessionLifecycleState>,
    pub selected_label_id: Option<String>,
    /// Optional coding-agent filter controlled by the Inbox filter popover.
    pub selected_agent: Option<AgentType>,
    pub only_active: bool,
    /// "Recently finished" quick filter; mutually exclusive with `only_active`.
    pub finished_only: bool,
    /// In-memory set of sessions that finished in the background and have not been opened yet.
    pub unread_completed_session_ids: HashSet<String>,
    /// Number of root threads visible in `Recent` / `Recently finished` before `Show more`.
    pub visible_recent_count: usize,
    /// Persisted theme selection (8 schemes × Dark/Light), loaded from `state.db`.
    pub theme: ThemeSelection,
    /// Persisted 3-column shell layout (widths + collapsed sidebar sections).
    pub shell_layout: ShellLayout,
    /// Per-project color/icon overrides for the Sidebar.
    pub project_appearance: ProjectAppearance,
    /// Expanded project keys for the Sidebar group tree (Go `expandedProjectIds`).
    pub expanded_project_ids: HashSet<String>,
    pub collapsed_parent_ids: HashSet<String>,
    pub selected_session_id: Option<String>,
    pub visible_message_limit: usize,
    pub expanded_thinking: HashSet<String>,
    pub expanded_tools: HashSet<String>,
    pub expanded_tool_groups: HashSet<String>,
    pub show_all_thinking: bool,
    pub streaming_turns: HashMap<String, StreamingTurn>,
    /// Manual collapse/expand overrides for live streaming thinking blocks (`"{session_id}\0{block_id}"`).
    streaming_thinking_overrides: HashMap<String, bool>,
    /// Manual collapse/expand overrides for live streaming tool groups (`"{session_id}\0{block_id}"`).
    streaming_tool_group_overrides: HashMap<String, bool>,
    /// Expanded individual tool step drawers inside live streaming turns (`"{session_id}\0{call_id}"`).
    streaming_tool_step_expanded: HashSet<String>,
    /// Tracks active streaming sessions that emitted a tool activity after
    /// assistant text, so the next text chunk starts a fresh paragraph.
    streaming_pending_assistant_break: HashSet<String>,
    /// Tracks active streaming sessions that emitted a tool activity after
    /// thinking text, so the next thought chunk starts a fresh paragraph.
    streaming_pending_thinking_break: HashSet<String>,
    pub pending_permissions: HashMap<String, PendingPermissionInfo>,
    pub question_drafts: HashMap<String, QuestionWizardDraft>,
    /// Per-session dismissed reply-suggestion message key (`session_id -> "{session_id}:{msg_id}:{step_index}"`).
    pub dismissed_reply_suggestion_keys: HashMap<String, String>,
    pub auto_approve: AutoApproveConfig,
    pub synthetic_sessions: HashMap<String, Session>,
    pub session_errors: HashMap<String, String>,
    pub new_session_draft: Option<NewSessionDraft>,
    pub chat_view_mode: ChatViewMode,
    pub base_session_statuses: HashMap<String, SessionStatus>,
    pub waiting_subagents_hints: HashSet<String>,
    pub subagent_messages: HashMap<String, Vec<ChatMessage>>,
    pub subagent_loading: Option<String>,
    pub subagent_error: Option<String>,
    pub subagent_stopping_ids: HashSet<String>,
    pub stopped_subagents: HashMap<String, i64>,
    pub local_completed_at: HashMap<String, i64>,
    pub stopped_sessions: HashMap<String, i64>,
    pub diff_by_session: HashMap<String, SessionDiffState>,
    /// Per-session count of uncommitted working-tree files intersecting `TaskDiffScope`.
    pub session_uncommitted_files: HashMap<String, usize>,
    pub session_uncommitted_scan_generation: u64,
    pub session_uncommitted_scan_in_flight: bool,
    pub queued_prompts: HashMap<String, VecDeque<QueuedPrompt>>,
    /// Session ids with a queued prompt currently being dispatched to ACP
    /// (guards against double-dispatch while resolution is in flight).
    pub dispatching_queued_sessions: HashSet<String>,
    /// Session ids with a manual attachment-carrying prompt currently being
    /// resolved/dispatched to ACP (prevents duplicate submits before `TurnStarted`).
    pub dispatching_manual_sessions: HashSet<String>,
    /// Upload attachment IDs taken from composer draft chips while a manual
    /// prompt dispatch is in flight (kept protected from the orphan sweeper).
    pub in_flight_manual_upload_ids: HashSet<String>,
    /// Composer attachment chips + `@` mention popup state.
    pub attachments: AttachmentUiState,
    next_queue_id: u64,
    pub available_models: Vec<AgentModelInfo>,
    pub default_model_id: Option<String>,
    pub models_catalog: AgentModelCatalog,
    pub coding_agent_settings: CodingAgentSettings,
    pub agent_discovery_statuses: Vec<AgentDiscoveryStatus>,
    pub coding_agent_quotas: BTreeMap<String, CodingAgentQuota>,
    pub available_install_tools: BTreeSet<String>,
    pub agent_install_states: BTreeMap<String, AgentInstallState>,
    pub quotas_refreshing: bool,
    pub refreshing_quota_agent: Option<AgentType>,
    pub refreshing_agent: Option<AgentType>,
    pub models_refreshing: bool,
    pub models_refresh_error: Option<String>,
    pub selected_model_by_session: HashMap<String, String>,
    /// Session IDs whose `selected_model_by_session` entry was auto-populated by
    /// `AcpEvent::ModelsDiscovered` (not an explicit user choice), so a follow-up
    /// `session/set_model` confirmation can safely update it.
    auto_model_sessions: HashSet<String>,
    pub selected_model_by_session_agent: HashMap<(String, AgentType), String>,
    pub selected_agent_by_session: HashMap<String, AgentType>,
    pub draft_selected_model: Option<String>,
    pub installed_skills: Vec<SkillInfo>,
    pub prompt_mention_popup: crate::prompt_mention_picker::PromptMentionPopupState,
    pub agent_picker_open: bool,
    pub model_picker_open: bool,
    pub model_picker_search: String,
    pub skill_picker_open: bool,
    pub active_modal: ActiveModal,
    /// Independent image lightbox overlay (NOT an [`ActiveModal`]); renders
    /// above modals/run editors and dismisses via Escape first.
    pub image_lightbox: Option<ImageLightboxState>,
    pub active_header_popover: ActiveHeaderPopover,
    pub spotlight: SpotlightState,
    pub inline_rename: Option<InlineRenameState>,
    pub label_form: LabelFormState,
    pub group_form: GroupFormState,
    pub workflows: WorkflowUiState,
    pub automations: AutomationUiState,
    pub scripts: crate::scripts_state::ScriptsState,
    pub features: FeatureUiState,
    pub remote_access: RemoteAccessModalState,
    pub project_manager: ProjectManagerState,
    pub git_panel: GitPanelState,
    pub gitforge: GitForgeUiState,
    pub extensions: ExtensionsUiState,
    pub voice: DesktopVoiceState,
    pub desktop_notifications: DesktopNotificationState,
    pub notification_center: NotificationCenterState,
    pub skill_model_hint: Option<SkillModelHintState>,
    pub dismissed_subagent_mention_prompt: Option<String>,
    pub editors: EditorsSnapshot,
    pub project_clone_jobs: Vec<ProjectCloneJob>,
    pub hidden_projects: Vec<String>,
    pub default_workspace_dir: String,
    pub editor_feedback: Option<(bool, String)>,
    pub quote_reply: QuoteReplyState,
    pub shortcut_overrides: ShortcutOverrides,
    pub shortcuts_modal: ShortcutsModalState,
    pub split_workspace: SplitWorkspaceManager,
    pub metadata_error: Option<String>,
    pub metadata_pending: bool,
    synthetic_base_titles: HashMap<String, String>,
    last_overlay_now_ms: i64,
    pre_perm_subagents: HashMap<(String, String), Option<SubagentInfo>>,
    pre_perm_parent_summaries: HashMap<String, String>,
}

impl WorkspaceState {
    /// Creates workspace state from a loaded snapshot and selects a default session.
    pub fn new(snapshot: WorkspaceSnapshot) -> Self {
        let base_session_statuses = snapshot
            .sessions
            .iter()
            .map(|session| (session.id.clone(), session.status))
            .collect();
        let mut state = Self::empty_with(snapshot, None);
        state.base_session_statuses = base_session_statuses;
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
            selected_group_id: None,
            selected_lifecycle: None,
            selected_label_id: None,
            selected_agent: None,
            only_active: false,
            finished_only: false,
            unread_completed_session_ids: HashSet::new(),
            visible_recent_count: DEFAULT_VISIBLE_RECENT_THREADS,
            theme: ThemeSelection::default(),
            shell_layout: ShellLayout::default(),
            project_appearance: ProjectAppearance::default(),
            expanded_project_ids: HashSet::new(),
            collapsed_parent_ids: HashSet::new(),
            selected_session_id: None,
            visible_message_limit: DEFAULT_VISIBLE_MESSAGES,
            expanded_thinking: HashSet::new(),
            expanded_tools: HashSet::new(),
            expanded_tool_groups: HashSet::new(),
            show_all_thinking: false,
            streaming_turns: HashMap::new(),
            streaming_thinking_overrides: HashMap::new(),
            streaming_tool_group_overrides: HashMap::new(),
            streaming_tool_step_expanded: HashSet::new(),
            streaming_pending_assistant_break: HashSet::new(),
            streaming_pending_thinking_break: HashSet::new(),
            pending_permissions: HashMap::new(),
            question_drafts: HashMap::new(),
            dismissed_reply_suggestion_keys: HashMap::new(),
            auto_approve: AutoApproveConfig::default(),
            synthetic_sessions: HashMap::new(),
            session_errors: HashMap::new(),
            new_session_draft: None,
            chat_view_mode: ChatViewMode::Chat,
            base_session_statuses: HashMap::new(),
            waiting_subagents_hints: HashSet::new(),
            subagent_messages: HashMap::new(),
            subagent_loading: None,
            subagent_error: None,
            subagent_stopping_ids: HashSet::new(),
            stopped_subagents: HashMap::new(),
            local_completed_at: HashMap::new(),
            stopped_sessions: HashMap::new(),
            diff_by_session: HashMap::new(),
            session_uncommitted_files: HashMap::new(),
            session_uncommitted_scan_generation: 0,
            session_uncommitted_scan_in_flight: false,
            queued_prompts: HashMap::new(),
            dispatching_queued_sessions: HashSet::new(),
            dispatching_manual_sessions: HashSet::new(),
            in_flight_manual_upload_ids: HashSet::new(),
            attachments: AttachmentUiState::default(),
            next_queue_id: 1,
            available_models: Vec::new(),
            default_model_id: None,
            models_catalog: AgentModelCatalog::default(),
            coding_agent_settings: CodingAgentSettings::default(),
            agent_discovery_statuses: Vec::new(),
            coding_agent_quotas: BTreeMap::new(),
            available_install_tools: BTreeSet::new(),
            agent_install_states: BTreeMap::new(),
            quotas_refreshing: false,
            refreshing_quota_agent: None,
            refreshing_agent: None,
            models_refreshing: false,
            models_refresh_error: None,
            selected_model_by_session: HashMap::new(),
            auto_model_sessions: HashSet::new(),
            selected_model_by_session_agent: HashMap::new(),
            selected_agent_by_session: HashMap::new(),
            draft_selected_model: None,
            installed_skills: Vec::new(),
            prompt_mention_popup: crate::prompt_mention_picker::PromptMentionPopupState::default(),
            agent_picker_open: false,
            model_picker_open: false,
            model_picker_search: String::new(),
            skill_picker_open: false,
            active_modal: ActiveModal::None,
            image_lightbox: None,
            active_header_popover: ActiveHeaderPopover::None,
            spotlight: SpotlightState::default(),
            inline_rename: None,
            label_form: LabelFormState::default(),
            group_form: GroupFormState::default(),
            workflows: WorkflowUiState::default(),
            automations: AutomationUiState::default(),
            scripts: crate::scripts_state::ScriptsState::default(),
            features: FeatureUiState::default(),
            remote_access: RemoteAccessModalState::default(),
            project_manager: ProjectManagerState::default(),
            git_panel: GitPanelState::default(),
            gitforge: GitForgeUiState::default(),
            extensions: ExtensionsUiState::default(),
            voice: DesktopVoiceState::default(),
            desktop_notifications: DesktopNotificationState::default(),
            notification_center: NotificationCenterState::default(),
            skill_model_hint: None,
            dismissed_subagent_mention_prompt: None,
            editors: EditorsSnapshot::default(),
            project_clone_jobs: Vec::new(),
            hidden_projects: Vec::new(),
            default_workspace_dir: String::new(),
            editor_feedback: None,
            quote_reply: QuoteReplyState::default(),
            shortcut_overrides: ShortcutOverrides::new(),
            shortcuts_modal: ShortcutsModalState::default(),
            split_workspace: SplitWorkspaceManager::default(),
            metadata_error: None,
            metadata_pending: false,
            synthetic_base_titles: HashMap::new(),
            last_overlay_now_ms: 0,
            pre_perm_subagents: HashMap::new(),
            pre_perm_parent_summaries: HashMap::new(),
        }
    }

    /// Replaces the snapshot, preserves live ACP state and undiscovered synthetic sessions,
    /// clears stale label/modal state when entities disappear, clears cached messages and load errors,
    /// and reconciles selection.
    #[cfg(test)]
    pub fn replace_snapshot(&mut self, snapshot: WorkspaceSnapshot) {
        self.base_session_statuses = snapshot
            .sessions
            .iter()
            .map(|session| (session.id.clone(), session.status))
            .collect();
        self.waiting_subagents_hints.clear();
        self.replace_snapshot_inner(snapshot);
        self.refresh_pre_perm_baselines_from_snapshot();
        self.apply_subagent_overlays_to_snapshot(self.last_overlay_now_ms);
    }

    fn replace_snapshot_inner(&mut self, mut snapshot: WorkspaceSnapshot) {
        let disk_ids: HashSet<String> = snapshot
            .sessions
            .iter()
            .map(|session| session.id.clone())
            .collect();
        self.synthetic_sessions
            .retain(|id, _| !disk_ids.contains(id));
        self.synthetic_base_titles
            .retain(|id, _| !disk_ids.contains(id));

        if !self.synthetic_sessions.is_empty() {
            snapshot
                .sessions
                .extend(self.synthetic_sessions.values().cloned());
            normalize_session_hierarchy_and_groups(
                &mut snapshot.sessions,
                &snapshot.groups,
                &snapshot.projects,
            );
            for sess in &snapshot.sessions {
                if let Some(synth) = self.synthetic_sessions.get_mut(&sess.id) {
                    *synth = sess.clone();
                }
            }
            snapshot.sessions.sort_by(compare_updated_desc_then_id);
        }

        self.snapshot = snapshot;
        self.messages_by_session.clear();
        self.load_error = None;
        self.reconcile_removed_entities();
        let active_agents_by_id: HashMap<String, AgentType> = self
            .snapshot
            .sessions
            .iter()
            .map(|sess| (sess.id.clone(), sess.agent_type.clone()))
            .collect();
        self.selected_agent_by_session.retain(|sid, chosen| {
            active_agents_by_id
                .get(sid)
                .is_some_and(|current| current != chosen)
        });
        self.selected_model_by_session_agent
            .retain(|(sid, _), _| active_agents_by_id.contains_key(sid));
        self.select_default_session();
    }

    /// Replaces the snapshot while pruning remotely deleted sessions and keeping
    /// `synthetic_sessions` synchronized with optional `StateOverrides`.
    #[cfg(test)]
    pub fn replace_snapshot_with_overrides(
        &mut self,
        snapshot: WorkspaceSnapshot,
        overrides: Option<&StateOverrides>,
    ) {
        let base_statuses = snapshot
            .sessions
            .iter()
            .map(|session| (session.id.clone(), session.status))
            .collect();
        self.replace_snapshot_with_meta(
            WorkspaceSnapshotWithMeta {
                snapshot,
                base_statuses,
                waiting_subagents_hints: HashSet::new(),
            },
            overrides,
            self.last_overlay_now_ms,
        );
    }

    /// Replaces the snapshot with pre-rollup `base_statuses` and `waiting_subagents_hints`,
    /// reconciles `StateOverrides`, and applies live pending-permission and stop-guard overlays.
    pub fn replace_snapshot_with_meta(
        &mut self,
        meta: WorkspaceSnapshotWithMeta,
        overrides: Option<&StateOverrides>,
        now_ms: i64,
    ) {
        let prev_active_ids: HashSet<String> = self
            .snapshot
            .sessions
            .iter()
            .filter(|sess| is_status_active(self.effective_session_status(sess)))
            .map(|sess| sess.id.clone())
            .collect();
        self.base_session_statuses = meta.base_statuses;
        self.waiting_subagents_hints = meta.waiting_subagents_hints;
        self.replace_snapshot_inner(meta.snapshot);
        if let Some(ov) = overrides {
            self.prune_deleted_sessions_from_overrides(ov);
            if !ov.deleted_groups.is_empty() {
                self.snapshot
                    .groups
                    .retain(|grp| !ov.deleted_groups.contains(grp.id.trim()));
            }
            self.apply_state_overrides_to_synthetics(ov);
            if self.synthetic_sessions.is_empty()
                && (!ov.deleted_groups.is_empty() || !ov.session_parents.is_empty())
            {
                normalize_session_hierarchy_and_groups(
                    &mut self.snapshot.sessions,
                    &self.snapshot.groups,
                    &self.snapshot.projects,
                );
            }
            self.reconcile_removed_entities();
            self.select_default_session();
        }
        self.refresh_pre_perm_baselines_from_snapshot();
        self.apply_local_completion_and_stop_guards(now_ms);
        self.apply_subagent_overlays_to_snapshot(now_ms);
        for sess in &self.snapshot.sessions {
            if prev_active_ids.contains(&sess.id)
                && !self.is_active_chat_session(&sess.id)
                && is_recently_finished_session(
                    self.effective_session_status(sess),
                    sess.last_completed_at_ms,
                    now_ms,
                )
            {
                self.unread_completed_session_ids.insert(sess.id.clone());
            }
        }
    }

    /// Applies in-memory local completion timestamps and short stop guards (`< 8_000` ms)
    /// across `self.snapshot.sessions` so a freshly finished or stopped local turn does not
    /// regress back to stale disk `Running` while `conversation_summaries.db` flushes.
    fn apply_local_completion_and_stop_guards(&mut self, now_ms: i64) {
        self.stopped_sessions
            .retain(|_, stopped_at| now_ms.saturating_sub(*stopped_at) < SUBAGENT_STOP_GUARD_MS);
        let mut pruned_completed = Vec::new();
        let mut pruned_stopped = Vec::new();
        for session in &mut self.snapshot.sessions {
            if let Some(&completed_ms) = self.local_completed_at.get(&session.id) {
                if completed_ms >= session.updated_at_ms {
                    let effective = session
                        .last_completed_at_ms
                        .map_or(completed_ms, |existing| existing.max(completed_ms));
                    session.last_completed_at_ms = Some(effective);
                    if self.base_session_statuses.get(&session.id) == Some(&SessionStatus::Running)
                    {
                        self.base_session_statuses
                            .insert(session.id.clone(), SessionStatus::Idle);
                        session.activity.clear();
                    }
                    self.waiting_subagents_hints.remove(&session.id);
                } else {
                    pruned_completed.push(session.id.clone());
                }
            }
            if let Some(&stopped_at) = self.stopped_sessions.get(&session.id) {
                if stopped_at >= session.updated_at_ms {
                    if self.base_session_statuses.get(&session.id) == Some(&SessionStatus::Running)
                    {
                        self.base_session_statuses
                            .insert(session.id.clone(), SessionStatus::Idle);
                        session.activity.clear();
                    }
                    self.waiting_subagents_hints.remove(&session.id);
                } else {
                    pruned_stopped.push(session.id.clone());
                }
            }
        }
        for sid in pruned_completed {
            self.local_completed_at.remove(&sid);
        }
        for sid in pruned_stopped {
            self.stopped_sessions.remove(&sid);
        }
    }

    /// Applies live pending permissions and active `stopped_subagents` stop guards (`< 8_000` ms)
    /// across all sessions in `self.snapshot.sessions`.
    pub fn apply_subagent_overlays_to_snapshot(&mut self, now_ms: i64) {
        self.last_overlay_now_ms = now_ms;
        self.stopped_subagents
            .retain(|_, stopped_at| now_ms.saturating_sub(*stopped_at) < SUBAGENT_STOP_GUARD_MS);
        let pending_refs: Vec<&PendingPermissionInfo> = self.pending_permissions.values().collect();
        for session in &mut self.snapshot.sessions {
            let base_status = self
                .base_session_statuses
                .get(&session.id)
                .copied()
                .unwrap_or_else(|| {
                    self.synthetic_sessions
                        .get(&session.id)
                        .map_or(SessionStatus::Idle, |synth| synth.status)
                });
            let has_waiting_hint = self.waiting_subagents_hints.contains(&session.id);
            apply_live_subagent_overlay(
                session,
                base_status,
                has_waiting_hint,
                &pending_refs,
                &self.stopped_subagents,
                now_ms,
            );
        }
    }

    /// Returns `(title, project_name)` for `session_id`, checking `snapshot.sessions`
    /// then `synthetic_sessions`. Returns empty strings when the session is unknown.
    pub fn session_title_and_project(&self, session_id: &str) -> (String, String) {
        self.snapshot
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .or_else(|| self.synthetic_sessions.get(session_id))
            .map(|session| (session.title.clone(), session.project_name.clone()))
            .unwrap_or_default()
    }

    fn has_cached_session_state(&self, session_id: &str) -> bool {
        self.snapshot
            .sessions
            .iter()
            .any(|session| session.id == session_id)
            || self.synthetic_sessions.contains_key(session_id)
            || self.synthetic_base_titles.contains_key(session_id)
            || self.messages_by_session.contains_key(session_id)
            || self.diff_by_session.contains_key(session_id)
            || self.queued_prompts.contains_key(session_id)
            || self.session_errors.contains_key(session_id)
            || self.selected_model_by_session.contains_key(session_id)
            || self.selected_agent_by_session.contains_key(session_id)
            || self.streaming_turns.contains_key(session_id)
            || self
                .pending_permissions
                .values()
                .any(|perm| perm.belongs_to_session(session_id))
            || self.question_drafts.contains_key(session_id)
            || self.selected_session_id.as_deref() == Some(session_id)
            || self
                .inline_rename
                .as_ref()
                .is_some_and(|rename| rename.session_id == session_id)
            || matches!(
                &self.active_modal,
                ActiveModal::MoveProject { session_id: modal_sid }
                    | ActiveModal::AttachParent { session_id: modal_sid }
                    | ActiveModal::DeleteSessionConfirm { session_id: modal_sid }
                    if modal_sid == session_id
            )
    }

    fn prune_deleted_sessions_from_overrides(&mut self, overrides: &StateOverrides) {
        let deleted_ids: Vec<String> = overrides
            .deleted_sessions
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty() && self.has_cached_session_state(id))
            .map(str::to_string)
            .collect();
        for deleted_id in deleted_ids {
            self.prune_deleted_session(&deleted_id);
        }
    }

    /// Synchronizes live `synthetic_sessions` against `overrides` (applying metadata overrides and
    /// pruning any synthetic session that gained a `deleted_session` tombstone).
    pub fn apply_state_overrides_to_synthetics(&mut self, overrides: &StateOverrides) {
        let deleted_synthetics: Vec<String> = self
            .synthetic_sessions
            .keys()
            .filter(|id| is_deleted_in_state_overrides(overrides, id))
            .cloned()
            .collect();
        for deleted_id in deleted_synthetics {
            self.prune_deleted_session(&deleted_id);
        }

        if self.synthetic_sessions.is_empty() {
            return;
        }

        let mut valid_label_ids: HashSet<String> = self
            .snapshot
            .labels
            .iter()
            .map(|label| label.id.clone())
            .collect();
        for id in overrides.labels.keys() {
            valid_label_ids.insert(id.clone());
        }
        for deleted in &overrides.deleted_labels {
            valid_label_ids.remove(deleted);
        }

        for (id, synth) in &mut self.synthetic_sessions {
            let base_title = self
                .synthetic_base_titles
                .get(id)
                .cloned()
                .unwrap_or_else(|| synth.title.clone());
            apply_state_overrides_to_session(synth, &base_title, overrides, &valid_label_ids);
            if let Some(snap_session) = self
                .snapshot
                .sessions
                .iter_mut()
                .find(|session| session.id == *id)
            {
                *snap_session = synth.clone();
            } else {
                self.snapshot.sessions.push(synth.clone());
            }
        }

        // Restore state.db parent links onto disk sessions whose parent is a live synthetic session
        // (because disk-only snapshot loading ran before synthetic_sessions were merged).
        for sess in &mut self.snapshot.sessions {
            if sess.parent_session_id.trim().is_empty()
                && let Some(Some(pid)) = overrides.session_parents.get(&sess.id)
            {
                let trimmed_pid = pid.trim();
                if !trimmed_pid.is_empty() {
                    sess.parent_session_id = trimmed_pid.to_string();
                }
            }
        }

        normalize_session_hierarchy_and_groups(
            &mut self.snapshot.sessions,
            &self.snapshot.groups,
            &self.snapshot.projects,
        );

        for sess in &self.snapshot.sessions {
            if let Some(synth) = self.synthetic_sessions.get_mut(&sess.id) {
                *synth = sess.clone();
            }
        }

        self.snapshot.sessions.sort_by(compare_updated_desc_then_id);
        self.reconcile_removed_entities();
        self.select_default_session();
    }

    fn reconcile_removed_entities(&mut self) {
        let valid_label_ids: HashSet<&str> = self
            .snapshot
            .labels
            .iter()
            .map(|label| label.id.as_str())
            .collect();
        let valid_group_ids: HashSet<&str> = self
            .snapshot
            .groups
            .iter()
            .map(|group| group.id.as_str())
            .collect();
        let valid_session_ids: HashSet<&str> = self
            .snapshot
            .sessions
            .iter()
            .map(|session| session.id.as_str())
            .collect();

        if let Some(selected_label) = self.selected_label_id.as_deref()
            && !valid_label_ids.contains(selected_label)
        {
            self.selected_label_id = None;
        }
        if let Some(selected_group) = self.selected_group_id.as_deref() {
            let group_exists = valid_group_ids.contains(selected_group);
            let group_matches_project = self.selected_project.as_deref().is_none_or(|proj| {
                self.groups_for_project_name(proj)
                    .into_iter()
                    .any(|grp| grp.id == selected_group)
            });
            if !group_exists || !group_matches_project {
                self.selected_group_id = None;
            }
        }
        if let Some(editing_id) = self.label_form.editing_label_id.as_deref()
            && !valid_label_ids.contains(editing_id)
        {
            self.label_form.editing_label_id = None;
        }
        if let Some(pending_del_id) = self.label_form.pending_delete_label_id.as_deref()
            && !valid_label_ids.contains(pending_del_id)
        {
            self.label_form.pending_delete_label_id = None;
        }
        if let Some(editing_group_id) = self.group_form.editing_group_id.as_deref()
            && !valid_group_ids.contains(editing_group_id)
        {
            self.group_form.editing_group_id = None;
        }
        if let Some(pending_del_group_id) = self.group_form.pending_delete_group_id.as_deref()
            && !valid_group_ids.contains(pending_del_group_id)
        {
            self.group_form.pending_delete_group_id = None;
        }
        self.group_form
            .member_session_ids
            .retain(|id| valid_session_ids.contains(id.as_str()));
        self.unread_completed_session_ids
            .retain(|id| valid_session_ids.contains(id.as_str()));
        self.collapsed_parent_ids
            .retain(|id| valid_session_ids.contains(id.as_str()));

        let close_stale_modal = match &self.active_modal {
            ActiveModal::MoveProject { session_id }
            | ActiveModal::AttachParent { session_id }
            | ActiveModal::DeleteSessionConfirm { session_id } => {
                !valid_session_ids.contains(session_id.as_str())
            }
            ActiveModal::GroupManager { project_id } => !self
                .snapshot
                .projects
                .iter()
                .any(|project| project.id == *project_id),
            _ => false,
        };
        let clear_stale_rename = self.inline_rename.as_ref().is_some_and(|rename| {
            !self
                .snapshot
                .sessions
                .iter()
                .any(|session| session.id == rename.session_id)
        });

        if let Some(draft) = &mut self.new_session_draft
            && !draft.submitting
        {
            if let Some(gid) = draft
                .group_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some(grp) = self
                    .snapshot
                    .groups
                    .iter()
                    .find(|group| group.id.trim() == gid)
                {
                    draft.group_name = Some(grp.name.clone());
                } else {
                    draft.group_id = None;
                    draft.group_name = None;
                }
            }
            if let Some(pid) = draft
                .parent_session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some(root_id) = resolve_root_session_id(&self.snapshot.sessions, pid)
                    && let Some(parent_sess) = self
                        .snapshot
                        .sessions
                        .iter()
                        .find(|session| session.id == root_id)
                {
                    draft.parent_session_id = Some(root_id);
                    draft.parent_session_title = Some(session_display_title(parent_sess));
                } else {
                    draft.parent_session_id = None;
                    draft.parent_session_title = None;
                }
            }
            if let Some(src) = &draft.branch_source
                && !valid_session_ids.contains(src.session_id.as_str())
            {
                draft.branch_source = None;
            }
        }

        let close_stale_subagent = matches!(
            &self.chat_view_mode,
            ChatViewMode::Subagent {
                parent_session_id,
                ..
            } if !valid_session_ids.contains(parent_session_id.as_str())
        );

        if let ActiveModal::WorkflowRunLauncher {
            attach_session_id, ..
        } = &mut self.active_modal
            && attach_session_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|aid| !valid_session_ids.contains(aid))
        {
            *attach_session_id = None;
        }
        if self
            .workflows
            .run_launcher
            .attach_session_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|aid| !valid_session_ids.contains(aid))
        {
            self.workflows.run_launcher.attach_session_id = None;
        }
        if self
            .workflows
            .run_launcher
            .parent_session_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|pid| !valid_session_ids.contains(pid))
        {
            self.workflows.run_launcher.parent_session_id = None;
        }

        if close_stale_modal {
            self.close_modal();
        }
        if clear_stale_rename {
            self.inline_rename = None;
        }
        if close_stale_subagent {
            self.close_subagent();
        }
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
                Some(SessionLifecycleState::Active) => active = active.saturating_add(1),
                Some(SessionLifecycleState::OnHold) => on_hold = on_hold.saturating_add(1),
                Some(SessionLifecycleState::Complete) => complete = complete.saturating_add(1),
                Some(SessionLifecycleState::Dropped) => dropped = dropped.saturating_add(1),
                None => {}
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
            || self.selected_group_id.is_some()
            || self.selected_lifecycle.is_some()
            || self.selected_label_id.is_some()
            || self.selected_agent.is_some()
            || self.only_active
            || self.finished_only
    }

    /// Returns all groups belonging to `project_name` (case-insensitively), sorted by name then ID.
    pub fn groups_for_project_name(&self, project_name: &str) -> Vec<&SessionGroup> {
        let target_key = normalize_project_key(project_name);
        if target_key.is_empty() {
            return Vec::new();
        }

        let matching_project_ids: HashSet<&str> = self
            .snapshot
            .projects
            .iter()
            .filter(|proj| normalize_project_key(&proj.name) == target_key)
            .map(|proj| proj.id.trim())
            .filter(|id| !id.is_empty())
            .collect();
        let inferred_id = format!("inferred:{target_key}");

        let mut groups: Vec<&SessionGroup> = self
            .snapshot
            .groups
            .iter()
            .filter(|grp| {
                let pid = grp.project_id.trim();
                matching_project_ids.contains(pid)
                    || (matching_project_ids.is_empty() && pid == inferred_id)
            })
            .collect();

        sort_session_groups(&mut groups);
        groups
    }

    /// Returns all groups belonging to `sess`'s workspace/project (satisfying `session_belongs_to_project`),
    /// sorted by name then ID.
    pub fn groups_for_session(&self, sess: &Session) -> Vec<&SessionGroup> {
        let matching_project_ids: HashSet<&str> = self
            .snapshot
            .projects
            .iter()
            .filter(|proj| session_belongs_to_project(sess, proj))
            .map(|proj| proj.id.trim())
            .filter(|id| !id.is_empty())
            .collect();

        if !matching_project_ids.is_empty() {
            let mut groups: Vec<&SessionGroup> = self
                .snapshot
                .groups
                .iter()
                .filter(|grp| matching_project_ids.contains(grp.project_id.trim()))
                .collect();
            sort_session_groups(&mut groups);
            return groups;
        }

        let fallback_name = if sess.project_name.trim().is_empty() {
            project_name_from_path(&sess.workspace_path)
        } else {
            sess.project_name.clone()
        };
        if sess.workspace_path.trim().is_empty() {
            return self.groups_for_project_name(&fallback_name);
        }
        let target_key = normalize_project_key(&fallback_name);
        if target_key.is_empty() {
            return Vec::new();
        }
        let inferred_id = format!("inferred:{target_key}");
        let mut groups: Vec<&SessionGroup> = self
            .snapshot
            .groups
            .iter()
            .filter(|grp| grp.project_id.trim() == inferred_id)
            .collect();
        sort_session_groups(&mut groups);
        groups
    }

    /// Resolves the canonical `Project.id` for `project_name`, preferring the active session's
    /// project when multiple projects share the same display name.
    pub fn resolve_project_id_for_name(&self, project_name: &str) -> Option<String> {
        let target_key = normalize_project_key(project_name);
        if target_key.is_empty() {
            return None;
        }

        if let Some(active) = self.active_session()
            && normalize_project_key(&active.project_name) == target_key
            && let Some(proj) =
                self.snapshot.projects.iter().find(|proj| {
                    !proj.id.trim().is_empty() && session_belongs_to_project(active, proj)
                })
        {
            return Some(proj.id.clone());
        }

        self.snapshot
            .projects
            .iter()
            .find(|proj| {
                !proj.id.trim().is_empty() && normalize_project_key(&proj.name) == target_key
            })
            .map(|proj| proj.id.clone())
    }

    /// Returns direct child sessions attached to `parent_id`, sorted by `updated_at_ms` desc then ID.
    pub fn child_sessions_of(&self, parent_id: &str) -> Vec<&Session> {
        let pid = parent_id.trim();
        if pid.is_empty() {
            return Vec::new();
        }
        let mut children: Vec<&Session> = self
            .snapshot
            .sessions
            .iter()
            .filter(|sess| sess.id != pid && sess.parent_session_id.trim() == pid)
            .collect();
        children.sort_by(|a, b| compare_updated_desc_then_id(a, b));
        children
    }

    /// Returns valid root session candidates under which `session_id` can be attached (excluding self and children).
    pub fn valid_parent_candidates_for(&self, session_id: &str) -> Vec<&Session> {
        let sid = session_id.trim();
        if sid.is_empty()
            || !self.snapshot.sessions.iter().any(|sess| sess.id == sid)
            || !self.child_sessions_of(sid).is_empty()
        {
            return Vec::new();
        }

        let mut candidates: Vec<&Session> = self
            .snapshot
            .sessions
            .iter()
            .filter(|sess| sess.id != sid && sess.parent_session_id.trim().is_empty())
            .collect();
        candidates.sort_by(|a, b| compare_updated_desc_then_id(a, b));
        candidates
    }

    /// Returns `true` when `session_id` is an independent root without children and at least one parent candidate exists.
    pub fn can_attach_parent(&self, session_id: &str) -> bool {
        let sid = session_id.trim();
        let Some(sess) = self.snapshot.sessions.iter().find(|sess| sess.id == sid) else {
            return false;
        };
        if !sess.parent_session_id.trim().is_empty() {
            return false;
        }
        !self.valid_parent_candidates_for(sid).is_empty()
    }

    /// Returns sessions matching all active project, group, lifecycle, label, and status filters,
    /// evaluated against the current wall-clock time.
    pub fn filtered_sessions(&self) -> Vec<&Session> {
        self.filtered_sessions_at(now_epoch_ms())
    }

    /// Returns sessions matching project, group, lifecycle, label, and agent filters
    /// while ignoring the top-nav status filter (`only_active`/`finished_only`).
    pub fn filtered_sessions_without_status(&self) -> Vec<&Session> {
        let session_by_id: Option<HashMap<&str, &Session>> =
            self.selected_group_id.as_ref().map(|_| {
                self.snapshot
                    .sessions
                    .iter()
                    .map(|sess| (sess.id.as_str(), sess))
                    .collect()
            });

        self.project_scoped_sessions()
            .filter(|session| {
                if let (Some(gid), Some(by_id)) =
                    (self.selected_group_id.as_deref(), session_by_id.as_ref())
                    && !session_matches_selected_group(session, gid, by_id)
                {
                    return false;
                }
                if let Some(lifecycle) = self.selected_lifecycle
                    && session.lifecycle_state != Some(lifecycle)
                {
                    return false;
                }
                if let Some(label_id) = self.selected_label_id.as_deref()
                    && !session.label_ids.iter().any(|id| id == label_id)
                {
                    return false;
                }
                if let Some(agent) = self.selected_agent.as_ref()
                    && session.agent_type != *agent
                {
                    return false;
                }
                true
            })
            .collect()
    }

    /// [`filtered_sessions`] with an explicit `now_ms` so tests stay deterministic.
    /// When `finished_only` is set it takes precedence over `only_active` (the two flags are
    /// mutually exclusive) and still combines with the project/group/lifecycle/label/agent filters.
    pub fn filtered_sessions_at(&self, now_ms: i64) -> Vec<&Session> {
        self.filtered_sessions_without_status()
            .into_iter()
            .filter(|session| {
                if self.finished_only {
                    is_recently_finished_session(
                        self.effective_session_status(session),
                        session.last_completed_at_ms,
                        now_ms,
                    )
                } else if self.only_active {
                    is_status_active(self.effective_session_status(session))
                } else {
                    true
                }
            })
            .collect()
    }

    fn partitioned_threads(
        &self,
    ) -> (
        Vec<InboxThread<'_>>,
        Vec<InboxThread<'_>>,
        Vec<InboxThread<'_>>,
    ) {
        self.partitioned_threads_at(now_epoch_ms())
    }

    fn partitioned_threads_at(
        &self,
        now_ms: i64,
    ) -> (
        Vec<InboxThread<'_>>,
        Vec<InboxThread<'_>>,
        Vec<InboxThread<'_>>,
    ) {
        let filtered = self.filtered_sessions_at(now_ms);
        let filtered_by_id: HashMap<&str, &Session> = filtered
            .iter()
            .map(|&sess| (sess.id.as_str(), sess))
            .collect();

        let is_attached_child = |sess: &Session| -> bool {
            let pid = sess.parent_session_id.trim();
            if pid.is_empty() || pid == sess.id {
                return false;
            }
            let Some(&parent) = filtered_by_id.get(pid) else {
                return false;
            };
            let gp = parent.parent_session_id.trim();
            gp.is_empty() || gp == parent.id || !filtered_by_id.contains_key(gp)
        };

        let mut children_by_parent: HashMap<&str, Vec<&Session>> = HashMap::new();
        let mut roots: Vec<&Session> = Vec::new();
        for sess in filtered {
            if is_attached_child(sess) {
                children_by_parent
                    .entry(sess.parent_session_id.trim())
                    .or_default()
                    .push(sess);
            } else {
                roots.push(sess);
            }
        }

        let mut pinned = Vec::new();
        let mut active = Vec::new();
        let mut recent = Vec::new();

        for root in roots {
            let mut children = children_by_parent
                .remove(root.id.as_str())
                .unwrap_or_default();
            children.sort_by(|a, b| compare_updated_desc_then_id(a, b));

            let mut latest_pinned_at = root.pinned_at_ms;
            let mut is_active = is_status_active(self.effective_session_status(root));
            let mut latest_updated_at = root.updated_at_ms;

            for &child in &children {
                if let Some(child_pin) = child.pinned_at_ms {
                    latest_pinned_at = Some(match latest_pinned_at {
                        Some(cur) => cur.max(child_pin),
                        None => child_pin,
                    });
                }
                if is_status_active(self.effective_session_status(child)) {
                    is_active = true;
                }
                if child.updated_at_ms > latest_updated_at {
                    latest_updated_at = child.updated_at_ms;
                }
            }

            let thread = InboxThread {
                root,
                children,
                latest_pinned_at,
                latest_updated_at,
            };
            if thread.latest_pinned_at.is_some() {
                pinned.push(thread);
            } else if is_active {
                active.push(thread);
            } else {
                recent.push(thread);
            }
        }

        pinned.sort_by(|a, b| {
            b.latest_pinned_at
                .cmp(&a.latest_pinned_at)
                .then_with(|| b.latest_updated_at.cmp(&a.latest_updated_at))
                .then_with(|| a.root.id.cmp(&b.root.id))
        });
        active.sort_by(|a, b| {
            b.latest_updated_at
                .cmp(&a.latest_updated_at)
                .then_with(|| a.root.id.cmp(&b.root.id))
        });
        recent.sort_by(|a, b| {
            b.latest_updated_at
                .cmp(&a.latest_updated_at)
                .then_with(|| a.root.id.cmp(&b.root.id))
        });

        (pinned, active, recent)
    }

    /// Partitions filtered 1-level threads into `pinned`, `active`, and `recent` sorted sections.
    pub fn partitioned_sessions(&self) -> PartitionedSessions<'_> {
        let (pinned_threads, active_threads, recent_threads) = self.partitioned_threads();
        PartitionedSessions {
            pinned: flatten_inbox_threads(pinned_threads),
            active: flatten_inbox_threads(active_threads),
            recent: flatten_inbox_threads(recent_threads),
        }
    }

    /// Preserves the active selection if still visible; otherwise selects the top partitioned item
    /// and closes any open composer pickers when the selected session changes.
    pub fn select_default_session(&mut self) {
        if let Some(current_id) = self.selected_session_id.as_deref()
            && self
                .filtered_sessions()
                .iter()
                .any(|session| session.id == current_id)
        {
            return;
        }

        let prev = self.selected_session_id.clone();
        let next_id = {
            let partitioned = self.partitioned_sessions();
            partitioned
                .pinned
                .first()
                .or_else(|| partitioned.active.first())
                .or_else(|| partitioned.recent.first())
                .map(|session| session.id.clone())
        };

        if prev != next_id {
            self.selected_session_id = next_id;
            self.workflows.set_attach(None);
            self.visible_message_limit = DEFAULT_VISIBLE_MESSAGES;
            self.close_composer_pickers();
            self.active_header_popover = ActiveHeaderPopover::None;
            self.inline_rename = None;
            self.close_subagent();
        }
    }

    /// Selects a session by ID, exits any active draft or subagent viewer, closes composer pickers,
    /// and resets pagination (and attached workflow draft) when changing selection.
    pub fn select_session(&mut self, session_id: String) {
        let exited_new_session_draft = self.new_session_draft.take().is_some();
        self.acknowledge_completed_session(&session_id);
        self.close_composer_pickers();
        if matches!(
            self.chat_view_mode,
            ChatViewMode::Workflows
                | ChatViewMode::PullRequests
                | ChatViewMode::Extensions
                | ChatViewMode::Features
        ) {
            self.chat_view_mode = ChatViewMode::Chat;
        }
        if self.selected_session_id.as_deref() == Some(session_id.as_str()) {
            if exited_new_session_draft {
                self.workflows.set_attach(None);
            }
            self.close_subagent();
            return;
        }
        self.selected_session_id = Some(session_id);
        self.workflows.set_attach(None);
        self.visible_message_limit = DEFAULT_VISIBLE_MESSAGES;
        self.active_header_popover = ActiveHeaderPopover::None;
        self.inline_rename = None;
        self.metadata_error = None;
        self.close_subagent();
    }

    /// Computes live display status with priority: `WaitingPermission` > local `Running` > `Error` > disk status.
    pub fn effective_session_status(&self, session: &Session) -> SessionStatus {
        if self
            .pending_permissions
            .values()
            .any(|perm| perm.belongs_to_session(&session.id))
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

    /// Returns the active one-line activity text for a running session, preferring live
    /// streaming turn activity over the disk snapshot activity.
    pub fn effective_session_activity<'a>(&'a self, session: &'a Session) -> &'a str {
        if self.effective_session_status(session) != SessionStatus::Running {
            return "";
        }
        if let Some(turn) = self.streaming_turns.get(&session.id) {
            let live = turn.activity.trim();
            if !live.is_empty() {
                return live;
            }
        }
        session.activity.trim()
    }

    /// Returns `true` when `session` is currently waiting on active or permission-blocked subagents.
    pub fn effective_waiting_subagents(&self, session: &Session) -> bool {
        let sid = session.id.trim();
        session.waiting_subagents
            || session.has_active_subagent()
            || (!sid.is_empty()
                && self.pending_permissions.values().any(|perm| {
                    perm.parent_session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|parent| !parent.is_empty())
                        == Some(sid)
                }))
    }

    /// Opens the read-only subagent viewer for `(parent_session_id, subagent_id)` in Column 3.
    pub fn open_subagent(&mut self, parent_session_id: String, subagent_id: String) {
        self.select_session(parent_session_id.clone());
        if self.subagent_loading.as_deref() != Some(subagent_id.as_str()) {
            self.subagent_loading = None;
        }
        self.chat_view_mode = ChatViewMode::Subagent {
            parent_session_id,
            subagent_id,
        };
        self.subagent_error = None;
        self.visible_message_limit = DEFAULT_VISIBLE_MESSAGES;
    }

    /// Exits `ChatViewMode::Subagent` back to `ChatViewMode::Chat` and clears transient subagent viewer state.
    pub fn close_subagent(&mut self) {
        if matches!(self.chat_view_mode, ChatViewMode::Subagent { .. }) {
            self.chat_view_mode = ChatViewMode::Chat;
            self.subagent_loading = None;
            self.subagent_error = None;
            self.visible_message_limit = DEFAULT_VISIBLE_MESSAGES;
        }
    }

    /// Returns `(parent_session, optional_subagent_info)` when Column 3 is in `ChatViewMode::Subagent`.
    pub fn active_subagent_info(&self) -> Option<(&Session, Option<&SubagentInfo>)> {
        if self.new_session_draft.is_some() {
            return None;
        }
        let ChatViewMode::Subagent {
            parent_session_id,
            subagent_id,
        } = &self.chat_view_mode
        else {
            return None;
        };
        let parent = self
            .snapshot
            .sessions
            .iter()
            .find(|sess| sess.id == *parent_session_id)?;
        let subagent = parent.subagents.iter().find(|sub| sub.id == *subagent_id);
        Some((parent, subagent))
    }

    /// Caches loaded transcript messages for a runtime `subagent_id` and clears matching loading state.
    pub fn set_subagent_messages(&mut self, subagent_id: String, messages: Vec<ChatMessage>) {
        if self.subagent_loading.as_deref() == Some(subagent_id.as_str()) {
            self.subagent_loading = None;
        }
        self.subagent_messages.insert(subagent_id, messages);
    }

    /// Returns `true` when background polling should run for active subagents or an open subagent viewer.
    pub fn has_any_active_subagent_for_poll(&self) -> bool {
        matches!(self.chat_view_mode, ChatViewMode::Subagent { .. })
            || self
                .snapshot
                .sessions
                .iter()
                .any(|session| self.effective_waiting_subagents(session))
    }

    /// Returns `true` when any session currently reports `Running` from disk without a local active
    /// turn, so background polling can pick up its transition back to `Idle` automatically.
    pub fn has_any_external_running_session_for_poll(&self) -> bool {
        self.snapshot
            .sessions
            .iter()
            .any(|session| self.has_external_running_status(session))
    }

    /// Returns `true` when `session_id` or any attached subagent is running, awaiting permission,
    /// or bound to an active workflow run, protecting metadata mutations like Move Project and Delete Session.
    pub fn is_session_active_for_mutation(&self, session_id: &str) -> bool {
        let sid = session_id.trim();
        if sid.is_empty() {
            return false;
        }
        if self.has_active_workflow_for_session(sid)
            || self.streaming_turns.contains_key(sid)
            || self
                .pending_permissions
                .values()
                .any(|perm| perm.belongs_to_session(sid))
        {
            return true;
        }
        self.snapshot
            .sessions
            .iter()
            .chain(self.synthetic_sessions.values())
            .any(|sess| {
                sess.id == sid
                    && (sess.has_active_subagent()
                        || sess.waiting_subagents
                        || matches!(
                            self.effective_session_status(sess),
                            SessionStatus::Running | SessionStatus::WaitingPermission
                        ))
            })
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

    /// Returns the selected session from `snapshot.sessions` or `synthetic_sessions`.
    pub fn active_session_or_synthetic(&self) -> Option<&Session> {
        let session_id = self.selected_session_id.as_deref()?;
        self.snapshot
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .or_else(|| self.synthetic_sessions.get(session_id))
    }

    /// Resolves the context usage snapshot for any given session.
    ///
    /// Prefers backend-reported `Exact` usage on the session when present;
    /// otherwise estimates locally from cached [`ChatMessage`] entries.
    pub fn context_usage_for_session(
        &self,
        session: &Session,
    ) -> Option<agent_desk_core::context_usage::SessionContextUsage> {
        if let Some(usage) = session.context_usage.as_ref()
            && usage.total_tokens > 0
        {
            return Some(usage.clone());
        }
        let messages = self.messages_by_session.get(&session.id)?;
        let estimated = agent_desk_core::context_usage::estimate_session_context_usage(
            messages,
            &session.model,
        );
        (estimated.total_tokens > 0).then_some(estimated)
    }

    /// Resolves the context usage snapshot for the currently selected session.
    // Kept while the top-bar context usage pill is temporarily removed.
    #[allow(dead_code)]
    pub fn active_context_usage(
        &self,
    ) -> Option<agent_desk_core::context_usage::SessionContextUsage> {
        if self.new_session_draft.is_some() {
            return None;
        }
        let session = self.active_session_or_synthetic()?;
        self.context_usage_for_session(session)
    }

    /// Formats a concise multi-line breakdown label for a [`SessionContextUsage`] pill.
    // Kept while the top-bar context usage pill is temporarily removed.
    #[allow(dead_code)]
    pub fn format_context_usage_breakdown(
        usage: &agent_desk_core::context_usage::SessionContextUsage,
    ) -> String {
        use agent_desk_core::context_usage::{ContextUsageSource, format_token_count};

        let source_label = match usage.source {
            ContextUsageSource::Exact => "Exact",
            ContextUsageSource::Estimated => "Estimated",
        };
        let mut lines = vec![
            format!("Context ({source_label})"),
            format!("Input: {}", format_token_count(usage.input_tokens)),
            format!("Output: {}", format_token_count(usage.output_tokens)),
        ];
        if usage.reasoning_tokens > 0 {
            lines.push(format!(
                "Reasoning: {}",
                format_token_count(usage.reasoning_tokens)
            ));
        }
        if usage.cache_read_tokens > 0 {
            lines.push(format!(
                "Cache read: {}",
                format_token_count(usage.cache_read_tokens)
            ));
        }
        lines.join("\n")
    }

    /// Caches loaded chat messages for a session ID.
    pub fn set_messages(&mut self, session_id: String, messages: Vec<ChatMessage>) {
        self.messages_by_session.insert(session_id, messages);
    }

    /// Returns `(tail_slice, hidden_older_count)` for the currently displayed chat or subagent stream.
    pub fn visible_messages(&self) -> (&[ChatMessage], usize) {
        let messages = match &self.chat_view_mode {
            ChatViewMode::Subagent { subagent_id, .. } => self.subagent_messages.get(subagent_id),
            ChatViewMode::Chat
            | ChatViewMode::Diff
            | ChatViewMode::Workflows
            | ChatViewMode::PullRequests
            | ChatViewMode::Extensions
            | ChatViewMode::Features => self
                .selected_session_id
                .as_deref()
                .and_then(|session_id| self.messages_by_session.get(session_id)),
        };
        let Some(messages) = messages else {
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

    /// Sets the selected project filter, clears any incompatible group filter, and updates selection.
    pub fn select_project(&mut self, project: Option<String>) {
        if self
            .new_session_draft
            .as_ref()
            .is_some_and(|draft| !draft.submitting)
        {
            self.new_session_draft = None;
            self.close_composer_pickers();
        }
        self.selected_project = project;
        self.selected_group_id = None;
        self.reset_visible_recent_count();
        self.select_default_session();
    }

    /// Sets the selected group filter and updates the default session selection.
    pub fn select_group(&mut self, group_id: Option<String>) {
        if self
            .new_session_draft
            .as_ref()
            .is_some_and(|draft| !draft.submitting)
        {
            self.new_session_draft = None;
            self.close_composer_pickers();
        }
        self.selected_group_id = group_id
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty());
        self.reset_visible_recent_count();
        self.select_default_session();
    }

    /// Sets or clears the Inbox coding-agent filter and resets pagination.
    #[allow(dead_code)]
    pub fn set_agent_filter(&mut self, agent: Option<AgentType>) {
        self.selected_agent = agent;
        self.reset_visible_recent_count();
        self.select_default_session();
    }

    /// Expands the visible root-thread window by one page (`VISIBLE_RECENT_STEP`).
    pub fn load_more_inbox_sessions(&mut self) {
        self.visible_recent_count = self
            .visible_recent_count
            .saturating_add(crate::inbox_state::VISIBLE_RECENT_STEP);
    }

    /// Resets inbox pagination back to `DEFAULT_VISIBLE_RECENT_THREADS`.
    pub fn reset_visible_recent_count(&mut self) {
        self.visible_recent_count = DEFAULT_VISIBLE_RECENT_THREADS;
    }

    /// Clears the unread-completed marker for `session_id`.
    pub fn acknowledge_completed_session(&mut self, session_id: &str) {
        self.unread_completed_session_ids.remove(session_id);
    }

    /// Returns `true` when `session_id` finished in the background and has not been opened yet.
    pub fn is_session_unread_completed(&self, session_id: &str) -> bool {
        self.unread_completed_session_ids.contains(session_id)
    }

    /// Returns `true` when at least one unread-completed session is inside the 10-minute window.
    pub fn has_unread_recently_finished(&self, now_ms: i64) -> bool {
        self.snapshot.sessions.iter().any(|sess| {
            self.unread_completed_session_ids.contains(&sess.id)
                && is_recently_finished_session(
                    self.effective_session_status(sess),
                    sess.last_completed_at_ms,
                    now_ms,
                )
        })
    }

    /// Toggles collapse state for a parent session's sub-conversation rows in Inbox.
    pub fn toggle_parent_collapsed(&mut self, parent_id: &str) {
        let pid = parent_id.trim();
        if pid.is_empty() {
            return;
        }
        toggle_set_entry(&mut self.collapsed_parent_ids, pid);
    }

    /// Sets the selected label filter and updates the default session selection.
    pub fn select_label(&mut self, label_id: Option<String>) {
        self.selected_label_id = label_id;
        self.select_default_session();
    }

    /// Selects a session from Spotlight, clearing incompatible inbox/sidebar filters if needed
    /// so the session remains visible and survives subsequent snapshot reloads.
    pub fn select_session_from_spotlight(&mut self, session_id: &str) {
        if !self
            .filtered_sessions()
            .iter()
            .any(|session| session.id == session_id)
        {
            self.selected_project = None;
            self.selected_group_id = None;
            self.selected_lifecycle = None;
            self.selected_label_id = None;
            self.selected_agent = None;
            self.only_active = false;
            self.finished_only = false;
            self.reset_visible_recent_count();
        }
        self.select_session(session_id.to_string());
    }

    /// Selects a project from Spotlight, clearing competing group, lifecycle, label, agent, and status filters.
    pub fn select_project_from_spotlight(&mut self, project_name: &str) {
        self.selected_group_id = None;
        self.selected_label_id = None;
        self.selected_lifecycle = None;
        self.selected_agent = None;
        self.only_active = false;
        self.finished_only = false;
        self.reset_visible_recent_count();
        self.select_project(Some(project_name.to_string()));
    }

    /// Selects a group from Spotlight, scoping to its project and clearing competing filters.
    pub fn select_group_from_spotlight(&mut self, group_id: &str, project_name: &str) {
        if self
            .new_session_draft
            .as_ref()
            .is_some_and(|draft| !draft.submitting)
        {
            self.new_session_draft = None;
            self.close_composer_pickers();
        }
        self.selected_label_id = None;
        self.selected_lifecycle = None;
        self.selected_agent = None;
        self.only_active = false;
        self.finished_only = false;
        self.reset_visible_recent_count();
        let clean_project = project_name.trim();
        self.selected_project = (!clean_project.is_empty()).then(|| clean_project.to_string());
        self.selected_group_id = Some(group_id.trim().to_string()).filter(|id| !id.is_empty());
        self.select_default_session();
    }

    /// Selects a label from Spotlight, clearing competing project, group, lifecycle, agent, and status filters.
    pub fn select_label_from_spotlight(&mut self, label_id: &str) {
        self.selected_project = None;
        self.selected_group_id = None;
        self.selected_lifecycle = None;
        self.selected_agent = None;
        self.only_active = false;
        self.finished_only = false;
        self.reset_visible_recent_count();
        self.select_label(Some(label_id.to_string()));
    }

    /// Toggles a lifecycle filter chip and updates the default session selection.
    pub fn toggle_lifecycle(&mut self, lc: SessionLifecycleState) {
        if self.selected_lifecycle == Some(lc) {
            self.selected_lifecycle = None;
        } else {
            self.selected_lifecycle = Some(lc);
        }
        self.reset_visible_recent_count();
        self.select_default_session();
    }

    /// Toggles a label filter chip and updates the default session selection.
    pub fn toggle_label(&mut self, label_id: String) {
        if self.selected_label_id.as_deref() == Some(label_id.as_str()) {
            self.selected_label_id = None;
        } else {
            self.selected_label_id = Some(label_id);
        }
        self.reset_visible_recent_count();
        self.select_default_session();
    }

    /// Toggles the running/waiting-permission quick filter and reconciles selection.
    /// Enabling it clears `finished_only` (the two status filters are mutually exclusive).
    pub fn toggle_only_active(&mut self) {
        self.only_active = !self.only_active;
        if self.only_active {
            self.finished_only = false;
        }
        self.reset_visible_recent_count();
        self.select_default_session();
    }

    /// Returns the active top-nav status filter derived from `only_active`/`finished_only`.
    /// Invariant: the two flags are never both `true`, so this is unambiguous.
    pub fn status_filter(&self) -> SessionStatusFilter {
        if self.finished_only {
            SessionStatusFilter::RecentlyFinished
        } else if self.only_active {
            SessionStatusFilter::Running
        } else {
            SessionStatusFilter::All
        }
    }

    /// Sets the top-nav status filter, keeping `only_active`/`finished_only` mutually
    /// exclusive, and reconciles the default session selection.
    pub fn set_status_filter(&mut self, filter: SessionStatusFilter) {
        self.only_active = matches!(filter, SessionStatusFilter::Running);
        self.finished_only = matches!(filter, SessionStatusFilter::RecentlyFinished);
        self.reset_visible_recent_count();
        self.select_default_session();
    }

    /// Counts sessions whose *effective* status is active (`Running`/`WaitingPermission`),
    /// matching the `only_active` branch of [`filtered_sessions`].
    pub fn running_session_count(&self) -> usize {
        self.snapshot
            .sessions
            .iter()
            .filter(|session| is_status_active(self.effective_session_status(session)))
            .count()
    }

    /// Counts sessions matching the "Recently finished" rule at `now_ms`, using the same
    /// effective-status classification as [`filtered_sessions_at`] so badge and list agree.
    pub fn recently_finished_count(&self, now_ms: i64) -> usize {
        self.snapshot
            .sessions
            .iter()
            .filter(|session| {
                is_recently_finished_session(
                    self.effective_session_status(session),
                    session.last_completed_at_ms,
                    now_ms,
                )
            })
            .count()
    }

    /// Toggles sidebar visibility.
    pub fn toggle_sidebar(&mut self) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
    }

    /// Clears all active filters and reconciles the default session selection.
    pub fn clear_filters(&mut self) {
        self.selected_project = None;
        self.selected_group_id = None;
        self.selected_lifecycle = None;
        self.selected_label_id = None;
        self.selected_agent = None;
        self.only_active = false;
        self.finished_only = false;
        self.reset_visible_recent_count();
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

    /// Toggles collapsible tool-group expansion by group key.
    pub fn toggle_tool_group(&mut self, group_key: &str) {
        toggle_set_entry(&mut self.expanded_tool_groups, group_key);
    }

    /// Returns whether a collapsible tool group should currently be rendered expanded.
    pub fn is_tool_group_expanded(&self, group_key: &str) -> bool {
        self.expanded_tool_groups.contains(group_key)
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

    fn streaming_override_key(session_id: &str, item_id: &str) -> String {
        format!("{session_id}\0{item_id}")
    }

    /// Returns whether a live streaming thinking block should currently render expanded.
    /// Defaults to `is_last_block` (open while actively thinking, auto-collapsed once followed
    /// by another block) unless manually overridden by the user.
    pub fn is_streaming_thinking_expanded(
        &self,
        session_id: &str,
        block_id: &str,
        is_last_block: bool,
    ) -> bool {
        let key = Self::streaming_override_key(session_id, block_id);
        self.streaming_thinking_overrides
            .get(&key)
            .copied()
            .unwrap_or(is_last_block)
    }

    /// Toggles a live streaming thinking block's expanded state and records an explicit override.
    pub fn toggle_streaming_thinking(
        &mut self,
        session_id: &str,
        block_id: &str,
        is_last_block: bool,
    ) {
        let currently_expanded =
            self.is_streaming_thinking_expanded(session_id, block_id, is_last_block);
        let key = Self::streaming_override_key(session_id, block_id);
        self.streaming_thinking_overrides
            .insert(key, !currently_expanded);
    }

    /// Returns whether a live streaming tool group should currently render expanded.
    /// Defaults to `true` while streaming unless manually collapsed by the user.
    pub fn is_streaming_tool_group_expanded(&self, session_id: &str, block_id: &str) -> bool {
        let key = Self::streaming_override_key(session_id, block_id);
        self.streaming_tool_group_overrides
            .get(&key)
            .copied()
            .unwrap_or(true)
    }

    /// Toggles a live streaming tool group's expanded state.
    pub fn toggle_streaming_tool_group(&mut self, session_id: &str, block_id: &str) {
        let currently_expanded = self.is_streaming_tool_group_expanded(session_id, block_id);
        let key = Self::streaming_override_key(session_id, block_id);
        self.streaming_tool_group_overrides
            .insert(key, !currently_expanded);
    }

    /// Returns whether an individual tool call step drawer inside a live streaming turn is expanded.
    /// Defaults to `false`.
    pub fn is_streaming_tool_step_expanded(&self, session_id: &str, call_id: &str) -> bool {
        let key = Self::streaming_override_key(session_id, call_id);
        self.streaming_tool_step_expanded.contains(&key)
    }

    /// Toggles an individual tool call step drawer inside a live streaming turn.
    pub fn toggle_streaming_tool_step(&mut self, session_id: &str, call_id: &str) {
        let key = Self::streaming_override_key(session_id, call_id);
        if !self.streaming_tool_step_expanded.remove(&key) {
            self.streaming_tool_step_expanded.insert(key);
        }
    }

    /// Clears all streaming collapse/expand overrides belonging to `session_id`.
    pub fn clear_streaming_ui_overrides(&mut self, session_id: &str) {
        let prefix = format!("{session_id}\0");
        self.streaming_thinking_overrides
            .retain(|k, _| !k.starts_with(&prefix));
        self.streaming_tool_group_overrides
            .retain(|k, _| !k.starts_with(&prefix));
        self.streaming_tool_step_expanded
            .retain(|k| !k.starts_with(&prefix));
    }

    /// Flattens the filtered/partitioned 1-level inbox threads into a cached row list for virtualized `gpui::list`.
    pub fn build_inbox_rows(&self) -> Vec<InboxRow> {
        self.build_inbox_rows_at(now_epoch_ms())
    }

    /// Deterministic version of [`build_inbox_rows`] taking an explicit `now_ms`.
    /// When `finished_only` is active, emits a flat thread list sorted by the latest
    /// `last_completed_at_ms` across each root and its children.
    pub fn build_inbox_rows_at(&self, now_ms: i64) -> Vec<InboxRow> {
        let index_by_id: HashMap<&str, usize> = self
            .snapshot
            .sessions
            .iter()
            .enumerate()
            .map(|(idx, sess)| (sess.id.as_str(), idx))
            .collect();

        let (pinned, active, recent) = self.partitioned_threads_at(now_ms);
        let selected_id = self.selected_session_id.as_deref();
        let push_thread =
            |rows: &mut Vec<InboxRow>, section_prefix: &'static str, thread: &InboxThread<'_>| {
                let Some(&root_index) = index_by_id.get(thread.root.id.as_str()) else {
                    return;
                };
                let child_count = thread.children.len();
                let has_selected_child = selected_id
                    .is_some_and(|sel| thread.children.iter().any(|child| child.id == sel));
                let children_collapsed = child_count > 0
                    && self.collapsed_parent_ids.contains(&thread.root.id)
                    && !has_selected_child;

                rows.push(InboxRow::Session {
                    section_prefix,
                    session_index: root_index,
                    is_child: false,
                    child_count,
                    children_collapsed,
                });

                if !children_collapsed {
                    for child in &thread.children {
                        if let Some(&child_index) = index_by_id.get(child.id.as_str()) {
                            rows.push(InboxRow::Session {
                                section_prefix,
                                session_index: child_index,
                                is_child: true,
                                child_count: 0,
                                children_collapsed: false,
                            });
                        }
                    }
                }
            };

        let mut rows = Vec::new();
        let max_visible = self.visible_recent_count;

        if self.finished_only {
            let mut flat: Vec<InboxThread<'_>> =
                pinned.into_iter().chain(active).chain(recent).collect();
            let latest_completed = |thread: &InboxThread<'_>| -> i64 {
                let mut best = if is_recently_finished_session(
                    self.effective_session_status(thread.root),
                    thread.root.last_completed_at_ms,
                    now_ms,
                ) {
                    thread.root.last_completed_at_ms.unwrap_or(-1)
                } else {
                    -1
                };
                for child in &thread.children {
                    if is_recently_finished_session(
                        self.effective_session_status(child),
                        child.last_completed_at_ms,
                        now_ms,
                    ) {
                        best = best.max(child.last_completed_at_ms.unwrap_or(-1));
                    }
                }
                best
            };
            flat.sort_by(|a, b| {
                latest_completed(b)
                    .cmp(&latest_completed(a))
                    .then_with(|| b.latest_updated_at.cmp(&a.latest_updated_at))
                    .then_with(|| a.root.id.cmp(&b.root.id))
            });
            let total_roots = flat.len();
            let shown_roots = total_roots.min(max_visible);
            for thread in flat.iter().take(shown_roots) {
                push_thread(&mut rows, "fin", thread);
            }
            if total_roots > shown_roots {
                rows.push(InboxRow::ShowMore {
                    remaining: total_roots.saturating_sub(shown_roots),
                });
            }
            return rows;
        }

        let sections = [
            ("Pinned", "pin", pinned, false),
            ("Active", "act", active, false),
            ("Recent", "rec", recent, true),
        ];

        let mut is_first_section = true;
        for (title, section_prefix, threads, paginate) in sections {
            if threads.is_empty() {
                continue;
            }
            let section_session_count: usize = threads
                .iter()
                .map(|thread| 1usize.saturating_add(thread.children.len()))
                .sum();
            rows.push(InboxRow::SectionHeader {
                title,
                count: section_session_count,
                is_first: is_first_section,
            });
            is_first_section = false;

            let total_roots = threads.len();
            let shown_roots = if paginate {
                total_roots.min(max_visible)
            } else {
                total_roots
            };
            for thread in threads.iter().take(shown_roots) {
                push_thread(&mut rows, section_prefix, thread);
            }
            if paginate && total_roots > shown_roots {
                rows.push(InboxRow::ShowMore {
                    remaining: total_roots.saturating_sub(shown_roots),
                });
            }
        }
        rows
    }

    /// Flattens visible messages (plus optional `LoadMore`, inline `BranchDivider`,
    /// grouped `ToolGroup` rows, chronological subagent rows, and live `StreamingTurn`)
    /// for virtualized `gpui::list`.
    pub fn build_chat_rows(&self) -> Vec<ChatRow> {
        let (visible, hidden_older) = self.visible_messages();
        let is_subagent = matches!(self.chat_view_mode, ChatViewMode::Subagent { .. });
        let active_streaming_turn = (!is_subagent)
            .then(|| self.active_streaming_turn())
            .flatten();
        let all_session_messages: &[ChatMessage] = if is_subagent {
            &[]
        } else {
            self.selected_session_id
                .as_deref()
                .and_then(|sid| self.messages_by_session.get(sid))
                .map(Vec::as_slice)
                .unwrap_or(&[])
        };
        let session_subagents: &[SubagentInfo] = if is_subagent {
            &[]
        } else {
            self.active_session()
                .map(|sess| sess.subagents.as_slice())
                .unwrap_or(&[])
        };
        let has_branch_origin = !is_subagent
            && self
                .active_session()
                .is_some_and(|sess| sess.branch_origin.is_some());

        let mut rows = build_chat_rows_with_subagents(
            visible,
            hidden_older,
            all_session_messages,
            session_subagents,
            has_branch_origin,
            active_streaming_turn,
            is_subagent,
        );
        if !is_subagent && let Some(sid) = self.selected_session_id.as_deref() {
            for run in self.scripts.inline_runs_for_session(sid) {
                rows.push(ChatRow::InlineScriptRun { run_id: run.run_id });
            }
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

        let probe_session = Session {
            project_name: project_name.clone(),
            workspace_path: workspace_path.clone(),
            ..Session::default()
        };
        let (group_id, group_name) = if let Some(gid) = self.selected_group_id.as_deref() {
            self.groups_for_session(&probe_session)
                .into_iter()
                .find(|grp| grp.id == gid)
                .map(|grp| (Some(grp.id.clone()), Some(grp.name.clone())))
                .unwrap_or((None, None))
        } else {
            (None, None)
        };

        self.new_session_draft = Some(NewSessionDraft {
            project_name,
            workspace_path,
            submitting: false,
            pending_submission: None,
            parent_session_id: None,
            parent_session_title: None,
            group_id,
            group_name,
            branch_source: None,
            agent_type: self.coding_agent_settings.effective_default_agent(),
            ..NewSessionDraft::default()
        });
        self.chat_view_mode = ChatViewMode::Chat;
        self.subagent_loading = None;
        self.subagent_error = None;
        self.close_composer_pickers();
        self.workflows.set_attach(None);
        self.active_header_popover = ActiveHeaderPopover::None;
        self.inline_rename = None;
        Ok(())
    }

    /// Opens a new-session draft scoped to `project_name` without mutating
    /// the current sidebar project/group filter.
    pub fn begin_new_session_draft_for_project(
        &mut self,
        project_name: &str,
    ) -> Result<(), String> {
        if self
            .new_session_draft
            .as_ref()
            .is_some_and(|draft| draft.submitting)
        {
            return Ok(());
        }

        let Some((resolved_project, workspace_path)) =
            self.resolve_project_workspace_for_name(project_name)
        else {
            return Err("Không tìm thấy workspace path hợp lệ để tạo phiên mới.".to_string());
        };

        self.new_session_draft = Some(NewSessionDraft {
            project_name: resolved_project,
            workspace_path,
            submitting: false,
            pending_submission: None,
            parent_session_id: None,
            parent_session_title: None,
            group_id: None,
            group_name: None,
            branch_source: None,
            agent_type: self.coding_agent_settings.effective_default_agent(),
            ..NewSessionDraft::default()
        });
        self.chat_view_mode = ChatViewMode::Chat;
        self.subagent_loading = None;
        self.subagent_error = None;
        self.close_composer_pickers();
        self.workflows.set_attach(None);
        self.active_header_popover = ActiveHeaderPopover::None;
        self.inline_rename = None;
        Ok(())
    }

    /// Opens a new-session draft scoped to `project_name` and `group_id`
    /// without mutating the current sidebar project/group filter.
    pub fn begin_new_session_draft_for_group(
        &mut self,
        project_name: &str,
        group_id: &str,
    ) -> Result<(), String> {
        if self
            .new_session_draft
            .as_ref()
            .is_some_and(|draft| draft.submitting)
        {
            return Ok(());
        }

        let Some((resolved_project, workspace_path)) =
            self.resolve_project_workspace_for_name(project_name)
        else {
            return Err("Không tìm thấy workspace path hợp lệ để tạo phiên mới.".to_string());
        };

        let target_gid = group_id.trim();
        let Some(group) = self
            .snapshot
            .groups
            .iter()
            .find(|grp| grp.id.trim() == target_gid)
        else {
            return Err("Không tìm thấy nhóm để tạo phiên mới.".to_string());
        };

        self.new_session_draft = Some(NewSessionDraft {
            project_name: resolved_project,
            workspace_path,
            submitting: false,
            pending_submission: None,
            parent_session_id: None,
            parent_session_title: None,
            group_id: Some(group.id.clone()),
            group_name: Some(group.name.clone()),
            branch_source: None,
            agent_type: self.coding_agent_settings.effective_default_agent(),
            ..NewSessionDraft::default()
        });
        self.chat_view_mode = ChatViewMode::Chat;
        self.subagent_loading = None;
        self.subagent_error = None;
        self.close_composer_pickers();
        self.workflows.set_attach(None);
        self.active_header_popover = ActiveHeaderPopover::None;
        self.inline_rename = None;
        Ok(())
    }

    /// Opens a draft for creating a 1-level sub-conversation under `parent_session_id`'s root session.
    pub fn begin_sub_session_draft(&mut self, parent_session_id: &str) -> bool {
        if self
            .new_session_draft
            .as_ref()
            .is_some_and(|draft| draft.submitting)
        {
            return false;
        }
        let clicked_id = parent_session_id.trim();
        let Some(root_id) = resolve_root_session_id(&self.snapshot.sessions, clicked_id) else {
            return false;
        };
        let Some(root_sess) = self
            .snapshot
            .sessions
            .iter()
            .find(|sess| sess.id == root_id)
        else {
            return false;
        };
        if root_sess.agent_type != AgentType::Antigravity {
            return false;
        }
        let clicked_sess = self
            .snapshot
            .sessions
            .iter()
            .find(|sess| sess.id == clicked_id);
        let workspace_path = {
            let root_ws = root_sess.workspace_path.trim();
            if !root_ws.is_empty() {
                root_ws.to_string()
            } else {
                clicked_sess
                    .map(|sess| sess.workspace_path.trim().to_string())
                    .unwrap_or_default()
            }
        };
        if workspace_path.is_empty() {
            return false;
        }
        let project_name = {
            let trimmed = root_sess.project_name.trim();
            if trimmed.is_empty() {
                project_name_from_path(&workspace_path)
            } else {
                trimmed.to_string()
            }
        };

        self.new_session_draft = Some(NewSessionDraft {
            project_name,
            workspace_path,
            submitting: false,
            pending_submission: None,
            parent_session_id: Some(root_id),
            parent_session_title: Some(session_display_title(root_sess)),
            group_id: None,
            group_name: None,
            branch_source: None,
            agent_type: AgentType::Antigravity,
            ..NewSessionDraft::default()
        });
        self.chat_view_mode = ChatViewMode::Chat;
        self.subagent_loading = None;
        self.subagent_error = None;
        self.load_error = None;
        self.close_composer_pickers();
        self.workflows.set_attach(None);
        self.active_header_popover = ActiveHeaderPopover::None;
        self.inline_rename = None;
        true
    }

    /// Opens a draft for branching from `source_session_id` at `step_index`, locking the workspace
    /// and resolving `parent_session_id` to the root session of `source_session_id`.
    pub fn begin_branch_session_draft(
        &mut self,
        source_session_id: &str,
        step_index: i64,
        preview_snippet: String,
        snapshot_count: usize,
    ) -> bool {
        if self
            .new_session_draft
            .as_ref()
            .is_some_and(|draft| draft.submitting)
            || snapshot_count == 0
        {
            return false;
        }
        let sid = source_session_id.trim();
        let Some(source_sess) = self.snapshot.sessions.iter().find(|sess| sess.id == sid) else {
            return false;
        };
        if source_sess.agent_type != AgentType::Antigravity {
            return false;
        }
        let workspace_path = source_sess.workspace_path.trim().to_string();
        if workspace_path.is_empty() {
            return false;
        }
        let Some(root_id) = resolve_root_session_id(&self.snapshot.sessions, sid) else {
            return false;
        };
        let parent_session_title = self
            .snapshot
            .sessions
            .iter()
            .find(|sess| sess.id == root_id)
            .map(session_display_title);
        let project_name = {
            let trimmed = source_sess.project_name.trim();
            if trimmed.is_empty() {
                project_name_from_path(&workspace_path)
            } else {
                trimmed.to_string()
            }
        };

        self.new_session_draft = Some(NewSessionDraft {
            project_name,
            workspace_path,
            submitting: false,
            pending_submission: None,
            parent_session_id: Some(root_id),
            parent_session_title,
            group_id: None,
            group_name: None,
            branch_source: Some(BranchDraftSource {
                session_id: source_sess.id.clone(),
                session_title: session_display_title(source_sess),
                step_index,
                preview_snippet,
                snapshot_count,
            }),
            agent_type: AgentType::Antigravity,
            ..NewSessionDraft::default()
        });
        self.chat_view_mode = ChatViewMode::Chat;
        self.subagent_loading = None;
        self.subagent_error = None;
        self.load_error = None;
        self.close_composer_pickers();
        self.workflows.set_attach(None);
        self.active_header_popover = ActiveHeaderPopover::None;
        self.inline_rename = None;
        true
    }

    /// Returns deduplicated, case-insensitively sorted `(project_name, workspace_path)`
    /// candidates for plain new-session drafts.
    pub fn selectable_draft_projects(&self) -> Vec<(String, String)> {
        let mut by_key: HashMap<String, (String, String)> = HashMap::new();
        for project in &self.snapshot.projects {
            let ws = project.path.trim();
            if ws.is_empty() {
                continue;
            }
            let raw_name = project.name.trim();
            let display = if raw_name.is_empty() {
                project_name_from_path(ws)
            } else {
                raw_name.to_string()
            };
            let key = normalize_project_key(&display);
            if !key.is_empty() {
                by_key.entry(key).or_insert((display, ws.to_string()));
            }
        }
        for session in &self.snapshot.sessions {
            let ws = session.workspace_path.trim();
            if ws.is_empty() {
                continue;
            }
            let raw_name = session.project_name.trim();
            let display = if raw_name.is_empty() {
                project_name_from_path(ws)
            } else {
                raw_name.to_string()
            };
            let key = normalize_project_key(&display);
            if !key.is_empty() {
                by_key.entry(key).or_insert((display, ws.to_string()));
            }
        }
        let mut out: Vec<(String, String)> = by_key.into_values().collect();
        out.sort_by_key(|a| a.0.to_lowercase());
        out
    }

    /// Updates the target project/workspace of a plain, non-submitting new-session draft
    /// and clears any stale group selection from the previous project.
    pub fn set_draft_project(&mut self, project_name: String, workspace_path: String) -> bool {
        let ws = workspace_path.trim();
        if ws.is_empty() {
            return false;
        }
        let Some(draft) = self.new_session_draft.as_mut() else {
            return false;
        };
        if draft.submitting || draft.parent_session_id.is_some() || draft.branch_source.is_some() {
            return false;
        }
        let raw_name = project_name.trim();
        draft.project_name = if raw_name.is_empty() {
            project_name_from_path(ws)
        } else {
            raw_name.to_string()
        };
        draft.workspace_path = ws.to_string();
        draft.group_id = None;
        draft.group_name = None;
        draft.workspace_git_dirty = false;
        true
    }

    /// Clears the assigned group from a plain, non-submitting new-session draft.
    pub fn clear_draft_group(&mut self) -> bool {
        let Some(draft) = self.new_session_draft.as_mut() else {
            return false;
        };
        if draft.submitting || draft.parent_session_id.is_some() || draft.branch_source.is_some() {
            return false;
        }
        if draft.group_id.is_none() && draft.group_name.is_none() {
            return false;
        }
        draft.group_id = None;
        draft.group_name = None;
        true
    }

    /// Selects the agent for the active new-session draft (only for plain new sessions, not sub/branch drafts).
    pub fn set_draft_agent_type(&mut self, agent: AgentType) {
        if let Some(draft) = &mut self.new_session_draft
            && !draft.submitting
            && draft.parent_session_id.is_none()
            && draft.branch_source.is_none()
            && draft.agent_type != agent
        {
            draft.agent_type = agent;
            self.draft_selected_model = None;
            self.model_picker_open = false;
        }
    }

    /// Returns the agent selected for the active new-session draft (Antigravity when none).
    pub fn draft_agent_type(&self) -> AgentType {
        self.new_session_draft
            .as_ref()
            .map(|draft| draft.agent_type.clone())
            .unwrap_or_default()
    }

    /// Returns the coding agent for a session id, falling back to the `cline-` prefix
    /// when the session is not in the snapshot yet.
    pub fn session_agent_type(&self, session_id: &str) -> AgentType {
        self.snapshot
            .sessions
            .iter()
            .chain(self.synthetic_sessions.values())
            .find(|sess| sess.id == session_id)
            .map(|sess| sess.agent_type.clone())
            .unwrap_or_else(|| {
                agent_type_from_session_id(session_id).unwrap_or(AgentType::Antigravity)
            })
    }

    /// Returns objective worktree-isolation nudge signals for the currently open standalone
    /// new-session draft (active sibling sessions sharing the same workspace and cached git dirty).
    pub fn worktree_nudge_for_draft(&self) -> SessionWorktreeNudge {
        let Some(draft) = self.new_session_draft.as_ref() else {
            return SessionWorktreeNudge::default();
        };
        if draft.branch_source.is_some() || draft.parent_session_id.is_some() {
            return SessionWorktreeNudge::default();
        }
        let target_ws = draft.workspace_path.trim();
        let active_sibling_count = if target_ws.is_empty() {
            0
        } else {
            self.snapshot
                .sessions
                .iter()
                .filter(|sess| {
                    sess.workspace_path.trim() == target_ws
                        && matches!(
                            sess.status,
                            SessionStatus::Running | SessionStatus::WaitingPermission
                        )
                })
                .count()
        };
        SessionWorktreeNudge {
            active_sibling_count,
            workspace_dirty: draft.workspace_git_dirty,
        }
    }

    /// Cancels the active new-session draft, closes composer pickers, clears any draft error, and returns Column 3 to the previously selected session.
    pub fn cancel_new_session_draft(&mut self) {
        self.new_session_draft = None;
        self.load_error = None;
        self.metadata_error = None;
        self.close_composer_pickers();
        self.workflows.set_attach(None);
    }

    /// Marks the active new-session draft as currently submitting to `AcpManager` and clears any prior error.
    #[cfg(test)]
    pub fn mark_draft_submitting(&mut self) {
        if let Some(draft) = &mut self.new_session_draft {
            draft.submitting = true;
            self.load_error = None;
            self.metadata_error = None;
        }
    }

    /// Marks the active new-session draft as submitting and stores the optimistic
    /// first-turn payload so the chat pane renders the user's message immediately.
    /// If a submission is already in flight (for example after async attachment
    /// resolution), the original `started_at_ms` timestamp is preserved.
    pub fn begin_draft_submission(
        &mut self,
        prompt: String,
        attachments: Vec<PromptAttachment>,
        started_at_ms: i64,
    ) {
        if let Some(draft) = &mut self.new_session_draft {
            let preserved_started_at = draft
                .pending_submission
                .as_ref()
                .map(|p| p.started_at_ms)
                .unwrap_or(started_at_ms);
            draft.submitting = true;
            draft.pending_submission = Some(PendingDraftSubmission {
                prompt,
                attachments,
                started_at_ms: preserved_started_at,
            });
            self.load_error = None;
            self.metadata_error = None;
        }
    }

    /// Unlocks the active new-session draft after a failed submission and clears
    /// any optimistic pending bubble.
    pub fn clear_draft_submitting(&mut self) {
        if let Some(draft) = &mut self.new_session_draft {
            draft.submitting = false;
            draft.pending_submission = None;
        }
    }

    /// Returns `true` when this local `AgentDesk` instance currently owns an active ACP turn for `session_id`.
    pub fn is_local_turn_active(&self, session_id: &str) -> bool {
        self.streaming_turns.contains_key(session_id)
            || self.dispatching_manual_sessions.contains(session_id)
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
            if !matches!(
                session.agent_type,
                AgentType::Antigravity
                    | AgentType::Cline
                    | AgentType::Cursor
                    | AgentType::Devin
                    | AgentType::OpenCode
                    | AgentType::Codex
            ) {
                ComposerEligibility::DisabledNonAntigravity
            } else if session.workspace_path.trim().is_empty() {
                ComposerEligibility::DisabledNoWorkspacePath
            } else if self.is_session_locked_by_workflow(&session.id) {
                ComposerEligibility::DisabledWorkflowLocked
            } else if self.is_local_turn_active(&session.id) {
                ComposerEligibility::QueueWhileBusy
            } else {
                ComposerEligibility::Enabled
            }
        } else {
            ComposerEligibility::DisabledNoWorkspacePath
        }
    }

    /// Replaces cached workflow templates and runs in `self.workflows`.
    pub fn replace_workflows(&mut self, templates: Vec<WorkflowTemplate>, runs: Vec<WorkflowRun>) {
        self.workflows.replace_workflows(templates, runs);
    }

    /// Returns the number of currently active (`Running | WaitingCheckpoint | Paused`) workflow runs.
    pub fn active_workflow_runs_count(&self) -> usize {
        self.workflows.active_runs_count()
    }

    /// Returns the active workflow run attached to or referencing `session_id`, if any.
    pub fn active_workflow_for_session(&self, session_id: &str) -> Option<&WorkflowRun> {
        self.workflows.active_for_session(session_id)
    }

    /// Returns `true` when any active workflow run references `session_id`.
    pub fn has_active_workflow_for_session(&self, session_id: &str) -> bool {
        self.workflows.has_active_for_session(session_id)
    }

    /// Stable message key for per-message reply-suggestion dismissal.
    pub fn reply_suggestion_message_key(session_id: &str, msg: &ChatMessage) -> String {
        format!("{session_id}:{}:{}", msg.id, msg.step_index)
    }

    /// Marks reply suggestions as dismissed for `message_key` within `session_id`.
    pub fn dismiss_reply_suggestions(&mut self, session_id: &str, message_key: String) {
        self.dismissed_reply_suggestion_keys
            .insert(session_id.to_string(), message_key);
    }

    /// Returns `true` if reply suggestions are dismissed for `message_key`.
    pub fn is_reply_suggestions_dismissed(&self, session_id: &str, message_key: &str) -> bool {
        self.dismissed_reply_suggestion_keys
            .get(session_id)
            .is_some_and(|saved| saved == message_key)
    }

    /// Computes eligible reply suggestions for the active session, enforcing all visibility guards.
    pub fn active_reply_suggestions(
        &self,
        session: &Session,
        messages: &[ChatMessage],
        composer_draft_empty: bool,
    ) -> Option<(String, ReplySuggestionResult)> {
        if matches!(self.chat_view_mode, ChatViewMode::Subagent { .. }) {
            return None;
        }
        if self.new_session_draft.is_some() || !composer_draft_empty {
            return None;
        }
        if self.effective_session_status(session) != SessionStatus::Idle {
            return None;
        }
        if self.waiting_subagents_hints.contains(&session.id)
            || self.effective_waiting_subagents(session)
            || self
                .pending_permissions
                .values()
                .any(|perm| perm.belongs_to_session(&session.id))
            || self.dispatching_manual_sessions.contains(&session.id)
            || self.dispatching_queued_sessions.contains(&session.id)
            || self.prompt_mention_popup.is_open()
            || self.skill_picker_open
            || self.voice.listening
        {
            return None;
        }
        if self.composer_eligibility() != ComposerEligibility::Enabled {
            return None;
        }
        if self
            .active_workflow_for_session(&session.id)
            .is_some_and(|wf| wf.status == WorkflowRunStatus::WaitingCheckpoint)
        {
            return None;
        }
        if self
            .queued_prompts
            .get(&session.id)
            .is_some_and(|q| !q.is_empty())
        {
            return None;
        }
        let last = messages.last()?;
        let key = Self::reply_suggestion_message_key(&session.id, last);
        if self.is_reply_suggestions_dismissed(&session.id, &key) {
            return None;
        }
        let result = get_reply_suggestions_for_messages(messages)?;
        if result.suggestions.is_empty() {
            return None;
        }
        Some((key, result))
    }

    /// Returns `true` when `session_id` is currently executing an active `agent_prompt` workflow step.
    pub fn is_session_locked_by_workflow(&self, session_id: &str) -> bool {
        self.workflows.is_session_locked(session_id)
    }

    /// Returns workflow runs matching the active filter (`Active` or `All`).
    pub fn filtered_workflow_runs(&self) -> Vec<&WorkflowRun> {
        self.workflows.filtered_runs()
    }

    /// Lists valid `(step_index, label)` retry targets preceding the current checkpoint of `run`.
    pub fn checkpoint_retry_targets(run: &WorkflowRun) -> Vec<(usize, String)> {
        crate::workflow_state::checkpoint_retry_targets(run)
    }

    /// Switches Column 3 to the Features view and optionally focuses `feature_id`.
    pub fn open_features(&mut self, feature_id: Option<String>) {
        self.new_session_draft = None;
        self.chat_view_mode = ChatViewMode::Features;
        self.subagent_loading = None;
        self.subagent_error = None;
        self.active_header_popover = ActiveHeaderPopover::None;
        self.inline_rename = None;
        self.metadata_error = None;
        self.close_composer_pickers();
        if let Some(id) = feature_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            self.features.selected_feature_id = Some(id);
            self.features.task_editor = None;
            self.features.pending_delete_feature_id = None;
        }
    }

    /// Switches Column 3 to the Workflows view and focuses `tab` (and optional `run_id`).
    pub fn open_workflows(&mut self, tab: WorkflowTab, run_id: Option<String>) {
        self.new_session_draft = None;
        self.chat_view_mode = ChatViewMode::Workflows;
        self.subagent_loading = None;
        self.subagent_error = None;
        self.active_header_popover = ActiveHeaderPopover::None;
        self.inline_rename = None;
        self.metadata_error = None;
        self.close_composer_pickers();
        self.workflows.open(tab, run_id);
    }

    /// Switches Column 3 to the Extensions workspace focused on `tab`.
    pub fn open_extensions(&mut self, tab: ExtensionsTab) {
        self.new_session_draft = None;
        self.chat_view_mode = ChatViewMode::Extensions;
        self.subagent_loading = None;
        self.subagent_error = None;
        self.active_header_popover = ActiveHeaderPopover::None;
        self.inline_rename = None;
        self.metadata_error = None;
        self.close_composer_pickers();
        self.extensions.active_tab = tab;
        self.extensions.error = None;
        self.extensions.notice = None;
    }

    /// Returns pending permission requests for the active session (or active subagent when in
    /// `ChatViewMode::Subagent`), sorted by `created_at_ms` ASC then `id` ASC.
    pub fn pending_permissions_for_active(&self) -> Vec<&PendingPermissionInfo> {
        if self.new_session_draft.is_some() {
            return Vec::new();
        }
        let Some(session_id) = self.selected_session_id.as_deref() else {
            return Vec::new();
        };
        let mut perms: Vec<&PendingPermissionInfo> = match &self.chat_view_mode {
            ChatViewMode::Subagent { subagent_id, .. } => self
                .pending_permissions
                .values()
                .filter(|perm| perm.session_id == *subagent_id)
                .collect(),
            ChatViewMode::Chat
            | ChatViewMode::Diff
            | ChatViewMode::Workflows
            | ChatViewMode::PullRequests
            | ChatViewMode::Extensions
            | ChatViewMode::Features => self
                .pending_permissions
                .values()
                .filter(|perm| perm.belongs_to_session(session_id))
                .collect(),
        };
        perms.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        perms
    }

    /// Toggles an option for `step_index` in the Question Wizard draft for `perm_id`.
    pub fn toggle_question_option(
        &mut self,
        perm_id: &str,
        step_index: usize,
        option: &str,
        is_multi_select: bool,
    ) {
        let draft = self.question_drafts.entry(perm_id.to_string()).or_default();
        let selected = draft.selected_options.entry(step_index).or_default();
        if is_multi_select {
            if let Some(pos) = selected.iter().position(|item| item == option) {
                selected.remove(pos);
            } else {
                selected.push(option.to_string());
            }
        } else if selected.iter().any(|item| item == option) {
            selected.clear();
        } else {
            *selected = vec![option.to_string()];
        }
    }

    /// Updates free-form custom answer text for `step_index` in the Question Wizard draft for `perm_id`.
    pub fn set_question_custom_text(&mut self, perm_id: &str, step_index: usize, text: String) {
        let draft = self.question_drafts.entry(perm_id.to_string()).or_default();
        draft.custom_texts.insert(step_index, text);
    }

    /// Moves the Question Wizard step for `perm_id` by `delta`, clamped safely to `0..total_steps`.
    pub fn step_question(&mut self, perm_id: &str, delta: isize, total_steps: usize) {
        let max_step = total_steps.saturating_sub(1);
        let draft = self.question_drafts.entry(perm_id.to_string()).or_default();
        let current = draft.step_index.min(max_step);
        let next = if delta >= 0 {
            current.saturating_add(delta.unsigned_abs())
        } else {
            current.saturating_sub(delta.unsigned_abs())
        };
        draft.step_index = next.min(max_step);
    }

    /// Returns `true` when `step_index` has at least one selected option or non-whitespace custom text.
    pub fn is_question_step_answered(&self, perm_id: &str, step_index: usize) -> bool {
        let Some(draft) = self.question_drafts.get(perm_id) else {
            return false;
        };
        let has_selected = draft
            .selected_options
            .get(&step_index)
            .is_some_and(|opts| opts.iter().any(|opt| !opt.trim().is_empty()));
        let has_custom = draft
            .custom_texts
            .get(&step_index)
            .is_some_and(|text| !text.trim().is_empty());
        has_selected || has_custom
    }

    /// Builds structured [`AskQuestionAnswer`] entries and a concise summary for `perm_id`.
    pub fn build_question_submission(
        &self,
        perm_id: &str,
        questions: &[AskQuestionItem],
    ) -> (Vec<AskQuestionAnswer>, String) {
        let draft = self.question_drafts.get(perm_id);
        let answers: Vec<AskQuestionAnswer> = questions
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                let selected_options: Vec<String> = draft
                    .and_then(|d| d.selected_options.get(&idx))
                    .map(|opts| {
                        opts.iter()
                            .filter(|opt| !opt.trim().is_empty())
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                let custom_text = draft
                    .and_then(|d| d.custom_texts.get(&idx))
                    .map(|text| text.trim().to_string())
                    .unwrap_or_default();
                let skipped = selected_options.is_empty() && custom_text.is_empty();
                AskQuestionAnswer {
                    question: item.question.clone(),
                    selected_options,
                    custom_text,
                    skipped,
                }
            })
            .collect();
        let summary = format_ask_question_answers_summary(&answers);
        (answers, summary)
    }

    /// Inserts a hook permission request and returns `true` iff `info.effective_session_id()`
    /// is not yet in `snapshot.sessions` or `synthetic_sessions`.
    pub fn apply_hook_permission_requested(&mut self, info: PendingPermissionInfo) -> bool {
        let target_id = info.effective_session_id().to_string();
        let session_known = self
            .snapshot
            .sessions
            .iter()
            .any(|sess| sess.id == target_id)
            || self.synthetic_sessions.contains_key(&target_id);
        self.snapshot_pre_perm_subagent(&info);
        let overlay_now_ms = self.last_overlay_now_ms.max(info.created_at_ms);
        self.pending_permissions.insert(info.id.clone(), info);
        self.apply_subagent_overlays_to_snapshot(overlay_now_ms);
        !session_known
    }

    /// Removes a resolved hook permission and its Question Wizard draft.
    pub fn apply_hook_permission_resolved(&mut self, perm_id: &str) {
        self.pending_permissions.remove(perm_id);
        self.question_drafts.remove(perm_id);
        self.restore_resolved_subagent_baselines();
        self.apply_subagent_overlays_to_snapshot(self.last_overlay_now_ms);
    }

    /// Returns the most specific active Auto-Approve scope (`Session` > `Project` > `Global`) for a session.
    pub fn effective_auto_approve_source(
        &self,
        session_id: &str,
        project_name: Option<&str>,
    ) -> Option<AutoApproveScope> {
        self.auto_approve.active_source(session_id, project_name)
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
                attachments,
                ..
            } => {
                let draft_agent_type = self
                    .new_session_draft
                    .as_ref()
                    .map(|draft| draft.agent_type.clone());
                let active_draft = self.new_session_draft.take();
                let was_draft = active_draft.is_some();
                let synthetic_agent_type = draft_agent_type.unwrap_or_else(|| {
                    agent_type_from_session_id(&session_id).unwrap_or(AgentType::Antigravity)
                });
                let transferred_model = if was_draft {
                    self.draft_selected_model
                        .take()
                        .map(|m| m.trim().to_string())
                        .filter(|m| !m.is_empty())
                } else {
                    None
                };
                let resolved_project = {
                    let trimmed = project_name.trim();
                    if trimmed.is_empty() {
                        project_name_from_path(&workspace_path)
                    } else {
                        trimmed.to_string()
                    }
                };
                let draft_started_at_ms = active_draft
                    .as_ref()
                    .and_then(|draft| draft.pending_submission.as_ref())
                    .map(|pending| pending.started_at_ms);
                let (draft_parent_id, draft_group_id, draft_branch_origin) = if let Some(draft) =
                    active_draft
                {
                    let parent_id = draft
                        .parent_session_id
                        .as_deref()
                        .and_then(|pid| {
                            resolve_root_session_id(&self.snapshot.sessions, pid).or_else(|| {
                                let trimmed = pid.trim();
                                (!trimmed.is_empty()).then(|| trimmed.to_string())
                            })
                        })
                        .or_else(|| {
                            draft.branch_source.as_ref().and_then(|src| {
                                resolve_root_session_id(&self.snapshot.sessions, &src.session_id)
                            })
                        })
                        .unwrap_or_default();
                    let group_id = if parent_id.is_empty() {
                        draft
                            .group_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|id| !id.is_empty())
                            .map(str::to_string)
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let branch_origin = draft.branch_source.map(|src| SessionBranchOrigin {
                        source_session_id: src.session_id,
                        source_session_title: src.session_title,
                        source_step_index: src.step_index,
                        snapshot_count: src.snapshot_count,
                        created_at_ms: now_ms,
                    });
                    (parent_id, group_id, branch_origin)
                } else {
                    (String::new(), String::new(), None)
                };
                let synthetic = Session {
                    id: session_id.clone(),
                    agent_type: synthetic_agent_type,
                    workspace_path,
                    project_name: resolved_project,
                    title: title_from_prompt(&prompt),
                    summary: clean_session_summary(&prompt),
                    parent_session_id: draft_parent_id.clone(),
                    branch_origin: draft_branch_origin,
                    group_id: draft_group_id,
                    model: transferred_model.clone().unwrap_or_default(),
                    status: SessionStatus::Running,
                    lifecycle_state: None,
                    updated_at_ms: now_ms,
                    ..Session::default()
                };

                if let Some(model_id) = transferred_model {
                    self.selected_model_by_session
                        .insert(session_id.clone(), model_id);
                    self.auto_model_sessions.remove(&session_id);
                }

                if !draft_parent_id.is_empty() {
                    self.collapsed_parent_ids.remove(&draft_parent_id);
                }

                self.synthetic_base_titles
                    .insert(session_id.clone(), synthetic.title.clone());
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
                self.local_completed_at.remove(&session_id);
                self.stopped_sessions.remove(&session_id);
                self.streaming_pending_assistant_break.remove(&session_id);
                self.streaming_pending_thinking_break.remove(&session_id);
                self.clear_streaming_ui_overrides(&session_id);
                self.streaming_turns.insert(
                    session_id.clone(),
                    StreamingTurn {
                        user_prompt: prompt,
                        started_at_ms: draft_started_at_ms.unwrap_or(now_ms),
                        attachments,
                        baseline_user_count: Some(0),
                        ..StreamingTurn::default()
                    },
                );

                if was_draft {
                    self.load_error = None;
                    self.close_composer_pickers();
                    self.close_subagent();
                    self.selected_session_id = Some(session_id);
                    self.visible_message_limit = DEFAULT_VISIBLE_MESSAGES;
                    effect.chat_reset = true;
                } else if self.is_active_chat_session(&session_id) {
                    effect.chat_reset = true;
                }
                self.apply_subagent_overlays_to_snapshot(now_ms);
                effect.inbox_changed = true;
            }
            AcpEvent::SessionCreateFailed {
                workspace_path: _,
                prompt,
                error,
            } => {
                self.clear_draft_submitting();
                self.load_error = Some(error);
                effect.restore_prompt = Some(prompt);
            }
            AcpEvent::TurnStarted {
                session_id,
                prompt,
                attachments,
                ..
            } => {
                self.session_errors.remove(&session_id);
                self.local_completed_at.remove(&session_id);
                self.stopped_sessions.remove(&session_id);
                self.streaming_pending_assistant_break.remove(&session_id);
                self.streaming_pending_thinking_break.remove(&session_id);
                self.clear_streaming_ui_overrides(&session_id);
                self.update_synthetic_session_status(&session_id, SessionStatus::Running, now_ms);
                let baseline_user_count = self.messages_by_session.get(&session_id).map(|msgs| {
                    baseline_user_count_for_turn_start(msgs, &prompt, &attachments, now_ms)
                });
                self.streaming_turns.insert(
                    session_id.clone(),
                    StreamingTurn {
                        user_prompt: prompt,
                        started_at_ms: now_ms,
                        attachments,
                        baseline_user_count,
                        ..StreamingTurn::default()
                    },
                );
                self.apply_subagent_overlays_to_snapshot(now_ms);
                effect.inbox_changed = true;
                if self.is_active_chat_session(&session_id) {
                    effect.chat_reset = true;
                }
            }
            AcpEvent::Update {
                session_id,
                kind,
                text,
                tool,
            } => {
                if let Some(turn) = self.streaming_turns.get_mut(&session_id) {
                    match kind {
                        AcpUpdateKind::AgentMessageChunk => {
                            if self.streaming_pending_assistant_break.remove(&session_id)
                                && !turn.assistant_text.is_empty()
                                && !turn.assistant_text.ends_with('\n')
                                && !text.starts_with('\n')
                            {
                                turn.assistant_text.push_str("\n\n");
                            }
                            turn.assistant_text.push_str(&text);
                        }
                        AcpUpdateKind::AgentThoughtChunk => {
                            if self.streaming_pending_thinking_break.remove(&session_id)
                                && !turn.thinking_text.is_empty()
                                && !turn.thinking_text.ends_with('\n')
                                && !text.starts_with('\n')
                            {
                                turn.thinking_text.push_str("\n\n");
                            }
                            turn.thinking_text.push_str(&text);
                        }
                        AcpUpdateKind::ToolActivity => {
                            if !turn.assistant_text.trim().is_empty() {
                                self.streaming_pending_assistant_break
                                    .insert(session_id.clone());
                            }
                            if !turn.thinking_text.trim().is_empty() {
                                self.streaming_pending_thinking_break
                                    .insert(session_id.clone());
                            }
                            let single_line =
                                crate::inbox_state::format_single_line_activity(&text);
                            if !single_line.is_empty() {
                                turn.activity = single_line;
                            }
                        }
                        AcpUpdateKind::OtherSummary => {
                            let single_line =
                                crate::inbox_state::format_single_line_activity(&text);
                            if !single_line.is_empty() {
                                turn.activity = single_line;
                            }
                        }
                    }
                    apply_streaming_update(
                        &mut turn.blocks,
                        &mut turn.next_block_seq,
                        kind,
                        &text,
                        tool.as_ref(),
                    );
                    if self.is_active_chat_session(&session_id) {
                        effect.chat_tail_updated = true;
                    }
                }
            }
            AcpEvent::PermissionRequested(info) => {
                self.snapshot_pre_perm_subagent(&info);
                self.pending_permissions.insert(info.id.clone(), info);
                self.apply_subagent_overlays_to_snapshot(now_ms);
                effect.inbox_changed = true;
            }
            AcpEvent::PermissionResolved {
                perm_id,
                session_id: _,
            } => {
                self.pending_permissions.remove(&perm_id);
                self.question_drafts.remove(&perm_id);
                self.restore_resolved_subagent_baselines();
                self.apply_subagent_overlays_to_snapshot(now_ms);
                effect.inbox_changed = true;
            }
            AcpEvent::TurnCompleted {
                session_id,
                cancelled,
                error,
            } => {
                let finished_turn = self.streaming_turns.remove(&session_id);
                self.streaming_pending_assistant_break.remove(&session_id);
                self.streaming_pending_thinking_break.remove(&session_id);
                self.clear_streaming_ui_overrides(&session_id);
                self.pending_permissions.retain(|id, perm| {
                    is_external_permission_id(id) || !perm.belongs_to_session(&session_id)
                });
                self.question_drafts
                    .retain(|id, _| self.pending_permissions.contains_key(id));
                self.invalidate_session_diff(&session_id);

                let completed_summary = if let Some(err) = error.as_deref() {
                    Some(format_error_summary(err))
                } else if cancelled {
                    Some(SESSION_STOPPED_SUMMARY.to_string())
                } else if let Some(turn) = finished_turn.as_ref() {
                    let cleaned = clean_session_summary(&turn.assistant_text);
                    (!cleaned.is_empty()).then_some(cleaned)
                } else {
                    None
                };

                let has_error = error.is_some();
                let final_synth_status = if has_error {
                    SessionStatus::Error
                } else {
                    SessionStatus::Idle
                };
                self.update_synthetic_session_status(&session_id, final_synth_status, now_ms);
                if let Some(synth) = self.synthetic_sessions.get_mut(&session_id) {
                    synth.activity.clear();
                    if let Some(ref summary) = completed_summary {
                        synth.summary = summary.clone();
                    }
                }
                if let Some(snap_sess) = self
                    .snapshot
                    .sessions
                    .iter_mut()
                    .find(|session| session.id == session_id)
                {
                    snap_sess.activity.clear();
                    if let Some(ref summary) = completed_summary {
                        snap_sess.summary = summary.clone();
                    }
                }
                if let Some(base_status) = self.base_session_statuses.get_mut(&session_id) {
                    *base_status = final_synth_status;
                }
                self.waiting_subagents_hints.remove(&session_id);

                if !cancelled && !has_error {
                    self.local_completed_at.insert(session_id.clone(), now_ms);
                    self.stopped_sessions.remove(&session_id);
                    if let Some(synth) = self.synthetic_sessions.get_mut(&session_id) {
                        synth.last_completed_at_ms = Some(now_ms);
                    }
                    if let Some(snap_sess) = self
                        .snapshot
                        .sessions
                        .iter_mut()
                        .find(|session| session.id == session_id)
                    {
                        snap_sess.last_completed_at_ms = Some(now_ms);
                    }
                    if !self.is_active_chat_session(&session_id) {
                        self.unread_completed_session_ids.insert(session_id.clone());
                    }
                } else if cancelled && !has_error {
                    self.stopped_sessions.insert(session_id.clone(), now_ms);
                }

                if let Some(err) = error {
                    self.session_errors.insert(session_id.clone(), err);
                }

                self.restore_resolved_subagent_baselines();
                self.apply_subagent_overlays_to_snapshot(now_ms);

                if !cancelled
                    && !has_error
                    && !self.has_active_workflow_for_session(&session_id)
                    && let Some(next_item) = self.pop_next_queued_prompt(&session_id)
                {
                    effect.dispatch_next_queued = Some((session_id.clone(), next_item));
                }

                effect.inbox_changed = true;
                effect.reload_workspace = true;
                effect.reload_session_id = Some(session_id.clone());
                if self.is_active_chat_session(&session_id) {
                    effect.chat_reset = true;
                }
            }
            AcpEvent::ContextUsageUpdated { session_id, usage } => {
                if let Some(session) = self
                    .snapshot
                    .sessions
                    .iter_mut()
                    .find(|s| s.id == session_id)
                {
                    session.context_usage = Some(usage.clone());
                }
                if let Some(synth) = self.synthetic_sessions.get_mut(&session_id) {
                    synth.context_usage = Some(usage);
                }
            }
            AcpEvent::ModelsDiscovered {
                agent_type,
                session_id,
                models,
                current_model_id,
            } => {
                let effective_agent = agent_type
                    .or_else(|| session_id.as_deref().and_then(agent_type_from_session_id))
                    .unwrap_or(AgentType::Antigravity);
                let normalized_current = current_model_id
                    .map(|id| id.trim().to_string())
                    .filter(|id| !id.is_empty());
                let had_models = !models.is_empty();
                if had_models {
                    self.models_catalog.set_models_for(
                        &effective_agent,
                        models,
                        normalized_current.as_deref(),
                        Some(now_ms),
                    );
                }
                if effective_agent == AgentType::Antigravity {
                    if !self.models_catalog.antigravity.is_empty() {
                        self.available_models = self.models_catalog.antigravity.clone();
                    }
                    if session_id.is_none() || had_models {
                        if let Some(cur) = normalized_current.clone() {
                            self.default_model_id = Some(cur);
                        } else if let Some(default_id) = self
                            .available_models
                            .iter()
                            .find(|model| model.is_default)
                            .map(|model| model.id.clone())
                        {
                            self.default_model_id = Some(default_id);
                        }
                    } else if self.default_model_id.is_none()
                        && let Some(default_id) = self
                            .available_models
                            .iter()
                            .find(|model| model.is_default)
                            .map(|model| model.id.clone())
                    {
                        self.default_model_id = Some(default_id);
                    }
                }
                if let Some(sid) = session_id
                    && let Some(cur) = normalized_current
                {
                    let is_auto_or_unset = !self.selected_model_by_session.contains_key(&sid)
                        || self.auto_model_sessions.contains(&sid);
                    if is_auto_or_unset {
                        self.selected_model_by_session
                            .insert(sid.clone(), cur.clone());
                        self.auto_model_sessions.insert(sid.clone());
                        if let Some(synth) = self.synthetic_sessions.get_mut(&sid) {
                            synth.model = cur;
                        }
                    } else if let Some(synth) = self.synthetic_sessions.get_mut(&sid)
                        && synth.model.trim().is_empty()
                    {
                        synth.model = cur;
                    }
                }
            }
            AcpEvent::ProcessExited { reason } => {
                let has_acp_pending = self
                    .pending_permissions
                    .keys()
                    .any(|id| !is_external_permission_id(id));
                if !self.streaming_turns.is_empty() || has_acp_pending {
                    let interrupted_ids: Vec<String> =
                        self.streaming_turns.keys().cloned().collect();
                    for sid in &interrupted_ids {
                        self.session_errors.insert(sid.clone(), reason.clone());
                        self.update_synthetic_session_status(sid, SessionStatus::Error, now_ms);
                    }
                    self.load_error = Some(reason);
                    self.streaming_turns.clear();
                    self.streaming_pending_assistant_break.clear();
                    self.streaming_pending_thinking_break.clear();
                    self.streaming_thinking_overrides.clear();
                    self.streaming_tool_group_overrides.clear();
                    self.streaming_tool_step_expanded.clear();
                    self.pending_permissions
                        .retain(|id, _| is_external_permission_id(id));
                    self.question_drafts
                        .retain(|id, _| self.pending_permissions.contains_key(id));
                    self.restore_resolved_subagent_baselines();
                    self.apply_subagent_overlays_to_snapshot(now_ms);
                    effect.inbox_changed = true;
                    effect.chat_reset = true;
                    effect.reload_workspace = true;
                }
            }
        }

        effect
    }

    fn is_active_chat_session(&self, session_id: &str) -> bool {
        !matches!(self.chat_view_mode, ChatViewMode::Subagent { .. })
            && self.new_session_draft.is_none()
            && self.selected_session_id.as_deref() == Some(session_id)
    }

    fn snapshot_pre_perm_subagent(&mut self, info: &PendingPermissionInfo) {
        let Some(parent_id) = info
            .parent_session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return;
        };
        let parent_id_str = parent_id.to_string();
        let Some(parent_sess) = self
            .snapshot
            .sessions
            .iter()
            .find(|sess| sess.id == parent_id_str)
        else {
            return;
        };
        self.pre_perm_parent_summaries
            .entry(parent_id_str.clone())
            .or_insert_with(|| parent_sess.summary.clone());
        let key = (parent_id_str, info.session_id.clone());
        self.pre_perm_subagents.entry(key).or_insert_with(|| {
            parent_sess
                .subagents
                .iter()
                .find(|sub| sub.id == info.session_id)
                .cloned()
        });
    }

    fn refresh_pre_perm_baselines_from_snapshot(&mut self) {
        self.pre_perm_subagents.clear();
        self.pre_perm_parent_summaries.clear();
        let perms: Vec<PendingPermissionInfo> =
            self.pending_permissions.values().cloned().collect();
        for perm in &perms {
            self.snapshot_pre_perm_subagent(perm);
        }
    }

    fn restore_resolved_subagent_baselines(&mut self) {
        let resolved_keys: Vec<(String, String)> = self
            .pre_perm_subagents
            .keys()
            .filter(|(parent_id, sub_id)| {
                !self.pending_permissions.values().any(|perm| {
                    perm.parent_session_id.as_deref().map(str::trim) == Some(parent_id.as_str())
                        && perm.session_id == *sub_id
                })
            })
            .cloned()
            .collect();

        for key in resolved_keys {
            let Some(baseline) = self.pre_perm_subagents.remove(&key) else {
                continue;
            };
            let (parent_id, sub_id) = key;
            if let Some(parent_sess) = self
                .snapshot
                .sessions
                .iter_mut()
                .find(|sess| sess.id == parent_id)
            {
                match baseline {
                    Some(orig_sub) => {
                        if let Some(slot) = parent_sess
                            .subagents
                            .iter_mut()
                            .find(|sub| sub.id == sub_id)
                        {
                            *slot = orig_sub;
                        } else {
                            parent_sess.subagents.push(orig_sub);
                        }
                    }
                    None => {
                        parent_sess.subagents.retain(|sub| sub.id != sub_id);
                    }
                }
            }
        }

        let resolved_parents: Vec<String> = self
            .pre_perm_parent_summaries
            .keys()
            .filter(|parent_id| {
                !self.pending_permissions.values().any(|perm| {
                    perm.parent_session_id.as_deref().map(str::trim) == Some(parent_id.as_str())
                })
            })
            .cloned()
            .collect();
        for parent_id in resolved_parents {
            if let Some(orig_summary) = self.pre_perm_parent_summaries.remove(&parent_id)
                && let Some(parent_sess) = self
                    .snapshot
                    .sessions
                    .iter_mut()
                    .find(|sess| sess.id == parent_id)
                && orig_summary.trim().is_empty()
                && parent_sess.summary.starts_with("Chờ duyệt")
            {
                parent_sess.summary = orig_summary;
            }
        }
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

    pub fn resolve_project_workspace_for_name(
        &self,
        project_name: &str,
    ) -> Option<(String, String)> {
        let target_key = normalize_project_key(project_name);
        if target_key.is_empty() {
            return None;
        }
        if let Some(project) = self.snapshot.projects.iter().find(|project| {
            normalize_project_key(&project.name) == target_key && !project.path.trim().is_empty()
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
                normalize_project_key(&session.project_name) == target_key
                    && !session.workspace_path.trim().is_empty()
            })
            .map(|session| {
                let name = session.project_name.trim();
                let display = if name.is_empty() {
                    project_name.trim()
                } else {
                    name
                };
                (
                    display.to_string(),
                    session.workspace_path.trim().to_string(),
                )
            })
    }

    fn resolve_selected_project_workspace(&self) -> Option<(String, String)> {
        let selected_name = self.selected_project.as_deref()?;
        self.resolve_project_workspace_for_name(selected_name)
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
    /// Switches Column 3 between Chat stream, Git diff viewer, and read-only subagent viewer modes.
    pub fn set_chat_view_mode(&mut self, mode: ChatViewMode) {
        self.chat_view_mode = mode;
        if !matches!(self.chat_view_mode, ChatViewMode::Subagent { .. }) {
            self.subagent_loading = None;
            self.subagent_error = None;
        }
        self.close_composer_pickers();
    }

    /// Returns the cached Git diff state for the active session, or `None` when in draft mode or unselected.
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

    /// Starts a new background uncommitted-files scan and returns its generation token.
    pub fn begin_uncommitted_files_scan(&mut self) -> u64 {
        self.session_uncommitted_scan_generation =
            self.session_uncommitted_scan_generation.saturating_add(1);
        self.session_uncommitted_scan_in_flight = true;
        self.session_uncommitted_scan_generation
    }

    /// Applies an async uncommitted-files scan result if `generation` matches; returns `false` if stale.
    pub fn apply_uncommitted_files_scan(
        &mut self,
        generation: u64,
        counts: HashMap<String, usize>,
    ) -> bool {
        if self.session_uncommitted_scan_generation != generation {
            return false;
        }
        self.session_uncommitted_scan_in_flight = false;
        for (session_id, count) in counts {
            if count > 0 {
                self.session_uncommitted_files.insert(session_id, count);
            } else {
                self.session_uncommitted_files.remove(&session_id);
            }
        }
        true
    }

    /// Returns the cached uncommitted-file count for `session_id` (0 if clean or unknown).
    pub fn uncommitted_file_count(&self, session_id: &str) -> usize {
        self.session_uncommitted_files
            .get(session_id)
            .copied()
            .unwrap_or(0)
    }

    /// Applies an async diff summary result if `generation` still matches; returns `false` if stale.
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
                diff.workbench
                    .commit_bar
                    .set_branch(if summary.branch.trim().is_empty() {
                        None
                    } else {
                        Some(summary.branch.clone())
                    });
                let uncommitted_count = if summary.source == DiffSource::WorkingTree {
                    summary.files.iter().filter(|f| f.touched_by_task).count()
                } else {
                    0
                };
                diff.summary = Some(summary);
                diff.error = None;
                if uncommitted_count > 0 {
                    self.session_uncommitted_files
                        .insert(session_id.to_string(), uncommitted_count);
                } else {
                    self.session_uncommitted_files.remove(session_id);
                }
            }
            Err(err) => {
                diff.error = Some(err);
            }
        }
        true
    }

    /// Toggles file expansion for `path` and returns `true` only when a lazy file diff load is needed.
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
    pub fn invalidate_all_diffs(&mut self) {
        for diff in self.diff_by_session.values_mut() {
            reset_session_diff_cache(diff);
        }
    }

    /// Toggles collapse state for a working-tree diff group header (`Staged`, `Unstaged`, `Untracked`).
    #[allow(dead_code)]
    pub fn toggle_diff_group(&mut self, session_id: &str, group: DiffFileGroup) -> bool {
        let diff = self
            .diff_by_session
            .entry(session_id.to_string())
            .or_default();
        if diff.collapsed_groups.remove(&group) {
            false
        } else {
            diff.collapsed_groups.insert(group);
            true
        }
    }

    /// Adds a pending inline review comment and returns its stable ID (`None` if `body` is blank).
    #[allow(dead_code)]
    pub fn add_inline_review_comment(
        &mut self,
        session_id: &str,
        file_path: impl Into<String>,
        line: u32,
        line_type: DiffLineType,
        body: impl Into<String>,
    ) -> Option<u64> {
        let body = body.into();
        if body.trim().is_empty() {
            return None;
        }
        let diff = self
            .diff_by_session
            .entry(session_id.to_string())
            .or_default();
        let id = diff.next_review_comment_id;
        diff.next_review_comment_id = diff.next_review_comment_id.saturating_add(1);
        diff.review_comments.push(InlineReviewCommentEntry::new(
            id,
            file_path,
            line,
            line_type,
            body.trim(),
        ));
        Some(id)
    }

    /// Updates an existing inline review comment body; returns `false` if missing or blank.
    #[allow(dead_code)]
    pub fn edit_inline_review_comment(
        &mut self,
        session_id: &str,
        comment_id: u64,
        body: impl Into<String>,
    ) -> bool {
        let body = body.into();
        if body.trim().is_empty() {
            return false;
        }
        let Some(diff) = self.diff_by_session.get_mut(session_id) else {
            return false;
        };
        let Some(entry) = diff
            .review_comments
            .iter_mut()
            .find(|entry| entry.id == comment_id)
        else {
            return false;
        };
        entry.comment.body = body.trim().to_string();
        true
    }

    /// Deletes a pending inline review comment by ID; returns `true` when removed.
    #[allow(dead_code)]
    pub fn delete_inline_review_comment(&mut self, session_id: &str, comment_id: u64) -> bool {
        let Some(diff) = self.diff_by_session.get_mut(session_id) else {
            return false;
        };
        let before = diff.review_comments.len();
        diff.review_comments.retain(|entry| entry.id != comment_id);
        diff.review_comments.len() != before
    }

    /// Removes all pending inline review comments for `session_id` and returns how many were cleared.
    #[allow(dead_code)]
    pub fn clear_inline_review_comments(&mut self, session_id: &str) -> usize {
        let Some(diff) = self.diff_by_session.get_mut(session_id) else {
            return 0;
        };
        let count = diff.review_comments.len();
        diff.review_comments.clear();
        count
    }

    /// Returns the number of pending inline review comments stored for `session_id`.
    #[allow(dead_code)]
    pub fn pending_review_comment_count(&self, session_id: &str) -> usize {
        self.diff_by_session
            .get(session_id)
            .map_or(0, |diff| diff.review_comments.len())
    }

    /// Returns the pending inline review comment count for the active session.
    #[allow(dead_code)]
    pub fn active_pending_review_comment_count(&self) -> usize {
        self.active_diff_state()
            .map_or(0, |diff| diff.review_comments.len())
    }

    /// Returns all pending inline review comments anchored to `file_path` in `session_id`.
    #[allow(dead_code)]
    pub fn inline_review_comments_for_file(
        &self,
        session_id: &str,
        file_path: &str,
    ) -> Vec<&InlineReviewCommentEntry> {
        self.diff_by_session
            .get(session_id)
            .map(|diff| {
                diff.review_comments
                    .iter()
                    .filter(|entry| entry.comment.file_path == file_path)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Clones all pending inline review comments for `session_id` into prompt builder inputs.
    #[allow(dead_code)]
    pub fn inline_review_comments_for_prompt(&self, session_id: &str) -> Vec<InlineReviewComment> {
        self.diff_by_session
            .get(session_id)
            .map(|diff| {
                diff.review_comments
                    .iter()
                    .map(|entry| entry.comment.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Flattens the active session's Git diff state into virtualized rows for `gpui::list`.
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

        let push_file_rows = |rows: &mut Vec<DiffRow>, file: &DiffFileSummary| {
            rows.push(DiffRow::FileHeader {
                path: file.path.clone(),
            });
            if !diff.expanded_files.contains(&file.path) {
                return;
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
                            hunk_idx,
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
        };

        if summary.source == DiffSource::WorkingTree {
            for group in DIFF_GROUP_ORDER {
                let group_files: Vec<&DiffFileSummary> = visible
                    .iter()
                    .copied()
                    .filter(|file| file.group == group)
                    .collect();
                if group_files.is_empty() {
                    continue;
                }
                let collapsed = diff.collapsed_groups.contains(&group);
                rows.push(DiffRow::GroupHeader {
                    group,
                    count: group_files.len(),
                    collapsed,
                });
                if collapsed {
                    continue;
                }
                for file in group_files {
                    push_file_rows(&mut rows, file);
                }
            }
        } else {
            for file in visible {
                push_file_rows(&mut rows, file);
            }
        }

        rows
    }
}

impl WorkspaceState {
    /// Enqueues a follow-up prompt at the back of `session_id`'s queue with a monotonically increasing ID.
    pub fn enqueue_prompt(
        &mut self,
        session_id: &str,
        prompt: String,
        model: Option<String>,
    ) -> QueuedPrompt {
        self.enqueue_prompt_with_attachments(session_id, prompt, model, Vec::new())
    }

    /// Enqueues a follow-up prompt carrying prompt attachments. Upload
    /// attachments intentionally stay `Draft` until the queue item is actually
    /// dispatched to ACP (see `dispatching_queued_sessions`).
    pub fn enqueue_prompt_with_attachments(
        &mut self,
        session_id: &str,
        prompt: String,
        model: Option<String>,
        attachments: Vec<PromptAttachment>,
    ) -> QueuedPrompt {
        let target_agent = self.selected_agent_by_session.get(session_id).cloned();
        self.enqueue_prompt_for_agent_with_attachments(
            session_id,
            prompt,
            target_agent,
            model,
            attachments,
        )
    }

    /// Enqueues a follow-up prompt capturing an explicit target agent and attachments.
    pub fn enqueue_prompt_for_agent_with_attachments(
        &mut self,
        session_id: &str,
        prompt: String,
        agent_type: Option<AgentType>,
        model: Option<String>,
        attachments: Vec<PromptAttachment>,
    ) -> QueuedPrompt {
        let id = self.next_queue_id;
        self.next_queue_id = self.next_queue_id.saturating_add(1);
        let normalized_model = model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        let item = QueuedPrompt {
            id,
            prompt,
            model: normalized_model,
            agent_type,
            attachments,
        };
        self.queued_prompts
            .entry(session_id.to_string())
            .or_default()
            .push_back(item.clone());
        item
    }

    /// Re-inserts a previously popped prompt at the front of `session_id`'s queue (e.g. on dispatch failure).
    pub fn requeue_prompt_front(&mut self, session_id: &str, item: QueuedPrompt) {
        self.queued_prompts
            .entry(session_id.to_string())
            .or_default()
            .push_front(item);
    }

    /// Removes the queued prompt matching `queue_id` from `session_id`, returning `true` if found.
    #[cfg(test)]
    pub fn remove_queued_prompt(&mut self, session_id: &str, queue_id: u64) -> bool {
        self.take_queued_prompt_by_id(session_id, queue_id)
            .is_some()
    }

    /// Extracts and removes the queued prompt matching `queue_id` from `session_id`.
    pub fn take_queued_prompt_by_id(
        &mut self,
        session_id: &str,
        queue_id: u64,
    ) -> Option<QueuedPrompt> {
        let queue = self.queued_prompts.get_mut(session_id)?;
        let idx = queue.iter().position(|item| item.id == queue_id)?;
        let removed = queue.remove(idx);
        if queue.is_empty() {
            self.queued_prompts.remove(session_id);
        }
        removed
    }

    /// Clears all queued prompts for `session_id`.
    pub fn clear_queued_prompts(&mut self, session_id: &str) {
        self.queued_prompts.remove(session_id);
    }

    /// Returns queued prompts for the active session in FIFO order (empty in draft mode or when none selected).
    pub fn queued_prompts_for_active(&self) -> Vec<&QueuedPrompt> {
        if self.new_session_draft.is_some() {
            return Vec::new();
        }
        let Some(session_id) = self.selected_session_id.as_deref() else {
            return Vec::new();
        };
        self.queued_prompts
            .get(session_id)
            .map(|queue| queue.iter().collect())
            .unwrap_or_default()
    }

    /// Merges a queued prompt into existing Composer draft text without losing unsent input.
    pub fn merge_queued_prompt_into_draft(existing: &str, queued_prompt: &str) -> String {
        if existing.trim().is_empty() {
            queued_prompt.to_string()
        } else if queued_prompt.trim().is_empty() {
            existing.to_string()
        } else {
            format!("{}\n{}", existing.trim_end(), queued_prompt)
        }
    }

    fn pop_next_queued_prompt(&mut self, session_id: &str) -> Option<QueuedPrompt> {
        let queue = self.queued_prompts.get_mut(session_id)?;
        let next = queue.pop_front();
        if queue.is_empty() {
            self.queued_prompts.remove(session_id);
        }
        next
    }

    /// Returns the agent owning the active composer target (draft or selected session,
    /// honoring any mid-session agent switch override).
    pub fn active_composer_agent_type(&self) -> AgentType {
        if self.new_session_draft.is_some() {
            self.draft_agent_type()
        } else {
            self.selected_session_id
                .as_deref()
                .map(|sid| {
                    self.selected_agent_by_session
                        .get(sid)
                        .cloned()
                        .unwrap_or_else(|| self.session_agent_type(sid))
                })
                .unwrap_or_default()
        }
    }

    /// Switches the pending target agent for `session_id`'s next prompt, restoring any
    /// remembered model for `(session_id, agent)` without leaking the old agent's model ID.
    pub fn set_session_target_agent(&mut self, session_id: &str, agent: AgentType) {
        let current_agent = self.session_agent_type(session_id);
        let prev_target = self
            .selected_agent_by_session
            .get(session_id)
            .cloned()
            .unwrap_or_else(|| current_agent.clone());
        if prev_target != agent
            && let Some(prev_model) = self.selected_model_by_session.get(session_id).cloned()
        {
            self.selected_model_by_session_agent
                .insert((session_id.to_string(), prev_target), prev_model);
        }
        if agent == current_agent {
            self.selected_agent_by_session.remove(session_id);
        } else {
            self.selected_agent_by_session
                .insert(session_id.to_string(), agent.clone());
        }
        if let Some(remembered) = self
            .selected_model_by_session_agent
            .get(&(session_id.to_string(), agent))
            .cloned()
        {
            self.selected_model_by_session
                .insert(session_id.to_string(), remembered);
        } else {
            self.selected_model_by_session.remove(session_id);
        }
        self.agent_picker_open = false;
        self.model_picker_search.clear();
    }

    /// Returns the discovered model slice for `agent` (falling back to legacy
    /// `available_models` for Antigravity when the catalog slice is empty).
    pub fn models_for_agent(&self, agent: &AgentType) -> &[AgentModelInfo] {
        let slice = self.models_catalog.models_for(agent);
        if *agent == AgentType::Antigravity && slice.is_empty() {
            &self.available_models
        } else {
            slice
        }
    }

    /// Filters `models` by `query` against `id`, `name`, and `provider` (explicit or
    /// derived from `provider/model` prefix), case-insensitively — matching Go's `AgentModelPicker`.
    pub fn filter_agent_models<'a>(
        models: &'a [AgentModelInfo],
        query: &str,
    ) -> Vec<&'a AgentModelInfo> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return models.iter().collect();
        }
        models
            .iter()
            .filter(|m| {
                let id = m.id.to_ascii_lowercase();
                let name = m.name.to_ascii_lowercase();
                let derived_provider = id.split_once('/').map(|(p, _)| p).unwrap_or("");
                let provider = if m.provider.trim().is_empty() {
                    derived_provider.to_string()
                } else {
                    m.provider.to_ascii_lowercase()
                };
                id.contains(&q) || name.contains(&q) || provider.contains(&q)
            })
            .collect()
    }

    /// Returns the default model id for `agent`, prioritizing the user's saved
    /// override in `coding_agent_settings` over the catalog default and legacy fallback.
    pub fn default_model_id_for_agent(&self, agent: &AgentType) -> Option<String> {
        self.coding_agent_settings
            .resolve_effective_default_model(&self.models_catalog, agent)
            .or_else(|| {
                if *agent == AgentType::Antigravity {
                    self.default_model_id.clone()
                } else {
                    None
                }
            })
    }

    /// Returns whether `agent` is enabled in `coding_agent_settings`.
    pub fn is_agent_enabled(&self, agent: &AgentType) -> bool {
        self.coding_agent_settings.is_enabled(agent)
    }

    /// Returns the integrated coding agents currently enabled in Settings.
    pub fn enabled_agents(&self) -> Vec<AgentType> {
        INTEGRATED_CODING_AGENTS
            .iter()
            .filter(|agent| self.coding_agent_settings.is_enabled(agent))
            .cloned()
            .collect()
    }

    /// Counts active runs for `agent` (running / waiting_permission sessions, plus
    /// active Workflow and dispatching Automation runs for Antigravity).
    pub fn active_session_count_for_agent(&self, agent: &AgentType) -> usize {
        let session_count = self
            .snapshot
            .sessions
            .iter()
            .filter(|sess| {
                &sess.agent_type == agent
                    && matches!(
                        sess.status,
                        SessionStatus::Running | SessionStatus::WaitingPermission
                    )
            })
            .count();
        if *agent == AgentType::Antigravity {
            let wf_active = self
                .workflows
                .runs
                .iter()
                .filter(|run| run.status.is_active())
                .count();
            let auto_active = self
                .automations
                .runs
                .iter()
                .filter(|run| {
                    run.status == agent_desk_core::automation::AutomationRunStatus::Dispatching
                })
                .count();
            session_count
                .saturating_add(wf_active)
                .saturating_add(auto_active)
        } else {
            session_count
        }
    }

    /// Checks whether `agent` can be disabled right now, returning a clear reason if not.
    pub fn can_disable_agent(&self, agent: &AgentType) -> Result<(), String> {
        let mut trial = self.coding_agent_settings.clone();
        let active = self.active_session_count_for_agent(agent);
        trial
            .set_agent_enabled(agent.clone(), false, active)
            .map_err(|err| err.to_string())
    }

    /// Looks up the latest binary & model discovery status for `agent`.
    pub fn discovery_status_for(&self, agent: &AgentType) -> Option<&AgentDiscoveryStatus> {
        self.agent_discovery_statuses
            .iter()
            .find(|status| &status.agent_type == agent)
    }

    /// Replaces user coding agent settings and recomputes the legacy Antigravity default model id.
    pub fn apply_coding_agent_settings(&mut self, mut settings: CodingAgentSettings) {
        settings.normalize();
        self.coding_agent_settings = settings;
        self.recompute_legacy_default_model_id();
    }

    /// Merges updated coding agent quota snapshots into desktop state.
    pub fn apply_coding_agent_quotas(&mut self, quotas: BTreeMap<String, CodingAgentQuota>) {
        for (key, quota) in quotas {
            self.coding_agent_quotas.insert(key, quota);
        }
    }

    /// Returns the latest quota/usage snapshot for `agent`, if available.
    pub fn quota_for(&self, agent: &AgentType) -> Option<&CodingAgentQuota> {
        self.coding_agent_quotas.get(agent.as_str())
    }

    /// Replaces the detected host package-manager/installer tool set.
    pub fn apply_available_install_tools(&mut self, tools: BTreeSet<String>) {
        self.available_install_tools = tools;
    }

    /// Detects host install tools synchronously from the current environment.
    pub fn refresh_available_install_tools_sync(&mut self) {
        self.available_install_tools = detect_available_tools();
    }

    /// Returns the current CLI installation state for `agent`, if any.
    pub fn install_state_for(&self, agent: &AgentType) -> Option<&AgentInstallState> {
        self.agent_install_states.get(agent.as_str())
    }

    /// Returns `true` when `agent` currently has a CLI install job in progress.
    pub fn is_agent_installing(&self, agent: &AgentType) -> bool {
        self.install_state_for(agent)
            .is_some_and(AgentInstallState::is_installing)
    }

    /// Stores the updated CLI installation state for `agent`.
    pub fn apply_install_state(&mut self, agent: &AgentType, state: AgentInstallState) {
        self.agent_install_states
            .insert(agent.as_str().to_string(), state);
    }

    fn recompute_legacy_default_model_id(&mut self) {
        if let Some(default_id) = self
            .coding_agent_settings
            .resolve_effective_default_model(&self.models_catalog, &AgentType::Antigravity)
        {
            self.default_model_id = Some(default_id);
        } else if self
            .default_model_id
            .as_deref()
            .is_some_and(|id| !self.available_models.iter().any(|m| m.id == id))
        {
            self.default_model_id = None;
        }
    }

    /// Replaces the per-agent model catalog and mirrors Antigravity's slice into
    /// legacy `available_models` / `default_model_id` (respecting user overrides).
    pub fn apply_models_catalog(&mut self, catalog: AgentModelCatalog) {
        self.models_catalog = catalog;
        self.available_models = self.models_catalog.antigravity.clone();
        self.recompute_legacy_default_model_id();
    }

    /// Replaces both the model catalog and per-agent discovery statuses.
    pub fn apply_models_catalog_with_statuses(
        &mut self,
        catalog: AgentModelCatalog,
        statuses: Vec<AgentDiscoveryStatus>,
    ) {
        self.agent_discovery_statuses = statuses;
        self.apply_models_catalog(catalog);
    }

    /// Returns only an explicit user-selected model override for the active draft or
    /// session (excluding Settings/catalog defaults so handoff preserves `model_by_agent`).
    pub fn explicit_model_for_active(&self) -> Option<String> {
        if self.new_session_draft.is_some() {
            return self
                .draft_selected_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        let session = self.active_session()?;
        self.selected_model_by_session
            .get(&session.id)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    /// Resolves the effective model ID for the active draft or session.
    pub fn effective_model_for_active(&self) -> Option<String> {
        if let Some(draft) = &self.new_session_draft {
            return self
                .draft_selected_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| self.default_model_id_for_agent(&draft.agent_type));
        }
        let session = self.active_session()?;
        let target_agent = self
            .selected_agent_by_session
            .get(&session.id)
            .cloned()
            .unwrap_or_else(|| session.agent_type.clone());
        if let Some(selected) = self
            .selected_model_by_session
            .get(&session.id)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(selected.to_string());
        }
        if target_agent == session.agent_type {
            let session_model = session.model.trim();
            if !session_model.is_empty() {
                return Some(session_model.to_string());
            }
        }
        self.default_model_id_for_agent(&target_agent)
    }

    /// Sets or clears the selected model for the active draft or session and closes the model picker.
    pub fn set_model_for_active(&mut self, model_id: Option<String>) {
        let normalized = model_id
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        if self.new_session_draft.is_some() {
            self.draft_selected_model = normalized;
        } else if let Some(session_id) = self.selected_session_id.clone() {
            let target_agent = self.active_composer_agent_type();
            if let Some(id) = normalized {
                self.selected_model_by_session
                    .insert(session_id.clone(), id.clone());
                self.auto_model_sessions.remove(&session_id);
                self.selected_model_by_session_agent
                    .insert((session_id, target_agent), id);
            } else {
                self.selected_model_by_session.remove(&session_id);
                self.auto_model_sessions.remove(&session_id);
                self.selected_model_by_session_agent
                    .remove(&(session_id, target_agent));
            }
        }
        self.agent_picker_open = false;
        self.model_picker_open = false;
        self.model_picker_search.clear();
    }

    /// Resolves a user-facing display label for `model_id` scoped to `agent`.
    pub fn model_display_label_for_agent(
        &self,
        agent: &AgentType,
        model_id: Option<&str>,
    ) -> String {
        let Some(id) = model_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return if *agent == AgentType::Antigravity {
                "Mặc định (ACP)".to_string()
            } else {
                format!("Mặc định ({})", agent.display_name())
            };
        };
        self.models_for_agent(agent)
            .iter()
            .find(|model| model.id == id)
            .map(|model| model.name.trim())
            .filter(|name| !name.is_empty())
            .unwrap_or(id)
            .to_string()
    }

    /// Resolves a user-facing display label for `model_id` from discovered Antigravity models.
    pub fn model_display_label(&self, model_id: Option<&str>) -> String {
        self.model_display_label_for_agent(&AgentType::Antigravity, model_id)
    }

    /// Replaces the cached list of installed skills discovered in the background.
    pub fn set_installed_skills(&mut self, skills: Vec<SkillInfo>) {
        self.installed_skills = skills;
    }

    /// Returns global and workspace-scoped skills relevant to the active draft or session.
    pub fn active_skills(&self) -> Vec<&SkillInfo> {
        let workspace_path = if let Some(draft) = &self.new_session_draft {
            draft.workspace_path.as_str()
        } else if let Some(session) = self.active_session_or_synthetic() {
            session.workspace_path.as_str()
        } else {
            ""
        };
        skills_for_workspace(&self.installed_skills, workspace_path)
    }

    /// Builds the grouped sections for the active unified prompt mention popup (`/`, `@`, `#`, `$`).
    pub fn build_prompt_mention_sections_for_composer(
        &self,
        prompt_text: &str,
    ) -> crate::prompt_mention_picker::PromptMentionSectionsResult {
        let Some(query) = self.prompt_mention_popup.query.as_ref() else {
            return crate::prompt_mention_picker::PromptMentionSectionsResult::default();
        };
        let ws_path = self
            .new_session_draft
            .as_ref()
            .map(|d| d.workspace_path.as_str())
            .or_else(|| {
                self.active_session_or_synthetic()
                    .map(|s| s.workspace_path.as_str())
            })
            .unwrap_or("");
        let proj_name = self
            .new_session_draft
            .as_ref()
            .map(|d| d.project_name.as_str())
            .or_else(|| {
                self.active_session_or_synthetic()
                    .map(|s| s.project_name.as_str())
            })
            .unwrap_or("");
        let active_agent = self.active_composer_agent_type();
        let enabled_agents = self.enabled_agents();
        let scoped_subagents = agent_desk_core::extensions::get_scoped_subagents(
            &self.extensions.summary.subagents,
            ws_path,
            "",
        );
        let skill_target_agent = crate::prompt_mention_picker::resolve_mention_skill_target_agent(
            prompt_text,
            query.start_byte,
            &active_agent,
            &scoped_subagents,
        );
        let available_skills = self.active_skills();
        let scoped_templates = crate::workflow_state::filter_workflow_templates_for_project(
            &self.workflows.templates,
            (!proj_name.trim().is_empty()).then_some(proj_name),
            (!ws_path.trim().is_empty()).then_some(ws_path),
        );
        let workspace_files =
            if query.trigger == crate::prompt_mention_picker::PromptMentionTrigger::At {
                self.attachments.at_mention.items.as_slice()
            } else {
                &[]
            };
        let visible_scripts = self.scripts.visible_scripts(ws_path);
        let allow_workflows = self.composer_eligibility().is_editable();
        let allow_files = !ws_path.trim().is_empty();

        crate::prompt_mention_picker::build_prompt_mention_sections(
            &crate::prompt_mention_picker::BuildPromptMentionSectionsParams {
                trigger: query.trigger,
                query: &query.query,
                filter_tab: self.prompt_mention_popup.filter_tab,
                enabled_agents: &enabled_agents,
                active_agent: &active_agent,
                skill_target_agent: &skill_target_agent,
                custom_subagents: &scoped_subagents,
                workflow_templates: &scoped_templates,
                project_name: proj_name,
                available_skills: &available_skills,
                workspace_files,
                scripts: &visible_scripts,
                allow_workflows,
                allow_files,
            },
        )
    }

    /// Toggles the agent picker popover, closing overlapping composer and header popovers when opening.
    pub fn toggle_agent_picker(&mut self) {
        self.agent_picker_open = !self.agent_picker_open;
        self.model_picker_search.clear();
        if self.agent_picker_open {
            self.model_picker_open = false;
            self.skill_picker_open = false;
            self.workflows.attach_popover_open = false;
            self.active_header_popover = ActiveHeaderPopover::None;
        }
    }

    /// Toggles the model picker popover, closing the agent/skill/attach pickers and header popovers when opening.
    pub fn toggle_model_picker(&mut self) {
        self.model_picker_open = !self.model_picker_open;
        self.model_picker_search.clear();
        if self.model_picker_open {
            self.agent_picker_open = false;
            self.skill_picker_open = false;
            self.workflows.attach_popover_open = false;
            self.active_header_popover = ActiveHeaderPopover::None;
        }
    }

    /// Toggles the skill picker popover, closing the agent/model/attach pickers and header popovers when opening.
    pub fn toggle_skill_picker(&mut self) {
        self.skill_picker_open = !self.skill_picker_open;
        if self.skill_picker_open {
            self.agent_picker_open = false;
            self.model_picker_open = false;
            self.workflows.attach_popover_open = false;
            self.active_header_popover = ActiveHeaderPopover::None;
        }
    }

    /// Toggles the workflow attach popover, closing the agent/model/skill pickers and header popovers when opening.
    pub fn toggle_workflow_attach_popover(&mut self) {
        self.workflows.toggle_attach_popover();
        if self.workflows.attach_popover_open {
            self.agent_picker_open = false;
            self.model_picker_open = false;
            self.skill_picker_open = false;
            self.active_header_popover = ActiveHeaderPopover::None;
        }
    }

    /// Closes all composer popovers (agent, model, skill, and workflow attach).
    pub fn close_composer_pickers(&mut self) {
        self.agent_picker_open = false;
        self.model_picker_open = false;
        self.model_picker_search.clear();
        self.skill_picker_open = false;
        self.prompt_mention_popup.reset();
        self.workflows.attach_popover_open = false;
        self.workflows.attach_popover_search_query.clear();
    }

    /// Opens a modal dialog and closes overlapping composer pickers, header popovers, and inline rename.
    pub fn open_modal(&mut self, modal: ActiveModal) {
        if matches!(modal, ActiveModal::None) {
            self.close_modal();
            return;
        }
        if matches!(self.active_modal, ActiveModal::WorkflowAttachEditor)
            && !matches!(modal, ActiveModal::WorkflowAttachEditor)
        {
            self.workflows.cancel_attach_editor();
        }
        self.active_modal = modal;
        self.notification_center.close();
        self.close_composer_pickers();
        self.active_header_popover = ActiveHeaderPopover::None;
        self.inline_rename = None;
        self.metadata_error = None;
        self.metadata_pending = false;
        self.workflows.close_run_editor();
        if matches!(self.active_modal, ActiveModal::LabelManager) {
            self.label_form.reset();
        }
        if matches!(self.active_modal, ActiveModal::GroupManager { .. }) {
            self.group_form.reset();
        }
        if !matches!(self.active_modal, ActiveModal::AutomationJobEditor) {
            self.automations.editor = None;
        }
        if !matches!(self.active_modal, ActiveModal::AutomationDeleteConfirm) {
            self.automations.confirm_delete_job = None;
        }
        if !matches!(self.active_modal, ActiveModal::GitForgeAgentReview) {
            self.gitforge.close_agent_review_modal();
        } else if self.gitforge.agent_review_modal.is_none() {
            self.gitforge.open_agent_review_modal(None, None);
        }
        if !matches!(self.active_modal, ActiveModal::GitForgeSubmitReview) {
            self.gitforge.close_submit_review_modal();
        } else if self.gitforge.submit_review_modal.is_none() {
            self.gitforge.open_submit_review_modal();
        }
        if !matches!(
            self.active_modal,
            ActiveModal::Shortcuts | ActiveModal::Settings
        ) {
            self.shortcuts_modal.cancel_recording();
        }
    }

    /// Opens the independent image lightbox overlay without touching
    /// `active_modal` / run editors.
    pub fn open_image_lightbox(&mut self, path: PathBuf, name: String) {
        self.image_lightbox = Some(ImageLightboxState { path, name });
    }

    /// Closes only the image lightbox overlay.
    pub fn close_image_lightbox(&mut self) {
        self.image_lightbox = None;
    }

    /// Upload attachment IDs referenced by live attachment holders only:
    /// composer draft chips, queued prompts, and workflow step drafts
    /// (template / attach / run launcher / run editor). Excludes the
    /// `created_draft_upload_ids` tracking set and `in_flight_upload_ids` so
    /// callers can tell whether a tracked draft ID is still held somewhere.
    pub fn referenced_attachment_upload_ids(&self) -> HashSet<String> {
        let mut extra: Vec<&PromptAttachment> = Vec::new();
        for queued in self.queued_prompts.values() {
            for prompt in queued.iter() {
                extra.extend(prompt.attachments.iter());
            }
        }
        let workflows = &self.workflows;
        for step in workflows.template_editor.steps.iter() {
            extra.extend(step.attachments.iter());
        }
        if let Some(attach) = workflows.attach.as_ref() {
            for step in &attach.steps {
                extra.extend(step.attachments.iter());
            }
        }
        for step in &workflows.run_launcher.custom_steps {
            extra.extend(step.attachments.iter());
        }
        if let Some(editor) = workflows.run_editor.as_ref() {
            for step in editor.locked_steps.iter().chain(editor.steps.iter()) {
                extra.extend(step.attachments.iter());
            }
        }
        self.attachments.collect_protected_upload_ids(extra)
    }

    /// Upload attachment IDs that must stay protected from the orphan-draft
    /// sweeper: composer draft chips, queued prompts, workflow step drafts
    /// (attach / run launcher / run editor), and in-flight workflow submits.
    pub fn protected_attachment_upload_ids(&self) -> HashSet<String> {
        let workflows = &self.workflows;
        let mut ids = self.referenced_attachment_upload_ids();
        // Draft uploads created inside workflow step editors stay protected too.
        ids.extend(
            workflows
                .step_attachment_ui
                .created_draft_upload_ids
                .iter()
                .filter(|id| !id.is_empty())
                .cloned(),
        );
        ids.extend(
            workflows
                .in_flight_upload_ids
                .iter()
                .filter(|id| !id.is_empty())
                .cloned(),
        );
        ids.extend(
            self.in_flight_manual_upload_ids
                .iter()
                .filter(|id| !id.is_empty())
                .cloned(),
        );
        ids
    }

    /// Closes the active modal dialog and clears transient modal form/error state.
    pub fn close_modal(&mut self) {
        if matches!(self.active_modal, ActiveModal::WorkflowAttachEditor) {
            self.workflows.cancel_attach_editor();
        }
        self.active_modal = ActiveModal::None;
        self.spotlight = SpotlightState::default();
        self.label_form.reset();
        self.group_form.reset();
        self.metadata_error = None;
        self.metadata_pending = false;
        self.workflows.close_run_editor();
        self.workflows.clear_step_attachment_ui_transient();
        self.automations.editor = None;
        self.automations.confirm_delete_job = None;
        self.gitforge.close_agent_review_modal();
        self.gitforge.close_submit_review_modal();
        self.shortcuts_modal.cancel_recording();
    }

    /// Toggles a header popover (`Lifecycle` or `Labels`), closing overlapping composer pickers and inline rename.
    pub fn toggle_header_popover(&mut self, popover: ActiveHeaderPopover) {
        if popover == ActiveHeaderPopover::None || self.active_header_popover == popover {
            self.active_header_popover = ActiveHeaderPopover::None;
            self.metadata_error = None;
        } else {
            self.active_header_popover = popover;
            self.close_composer_pickers();
            self.inline_rename = None;
            self.metadata_error = None;
        }
    }

    /// Closes any open Column 3 header popover.
    pub fn close_header_popover(&mut self) {
        self.active_header_popover = ActiveHeaderPopover::None;
        self.metadata_error = None;
    }

    /// Key identifying the active quote reply target (`"draft"` or `"session:<id>"`).
    pub fn current_quote_target_key(&self) -> Option<String> {
        if self.new_session_draft.is_some() {
            Some("draft".to_string())
        } else {
            self.selected_session_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(quote_target_key_for_session)
        }
    }

    /// Returns the pending quote reply attached to the active composer target, if any.
    pub fn active_pending_quote(&self) -> Option<&QuotedSelection> {
        let key = self.current_quote_target_key()?;
        self.quote_reply.get(&key)
    }

    /// Removes and returns the pending quote reply attached to the active composer target.
    pub fn take_active_pending_quote(&mut self) -> Option<QuotedSelection> {
        let key = self.current_quote_target_key()?;
        self.quote_reply.take(&key)
    }

    /// Returns the active split-pane persistence scope (`inbox` or `project:<name>`).
    pub fn active_split_scope(&self) -> SplitScopeKey {
        SplitScopeKey::from_selected_project(self.selected_project.as_deref())
    }

    /// Prunes deleted sessions from persisted split layouts and ensures the active
    /// scope tracks `selected_session_id`.
    pub fn sync_split_layout_with_selection(&mut self, now_ms: i64) {
        let valid_ids: HashSet<String> = self
            .snapshot
            .sessions
            .iter()
            .map(|sess| sess.id.clone())
            .collect();
        self.split_workspace.prune_all(&valid_ids);
        let scope = self.active_split_scope();
        let fallback_sid = self.selected_session_id.clone();
        if let Some(layout) =
            self.split_workspace
                .ensure_scope_layout(&scope, fallback_sid.as_deref(), now_ms)
            && let Some(sid) = fallback_sid
            && valid_ids.contains(&sid)
            && layout.focused_session_id().as_deref() != Some(sid.as_str())
        {
            layout.open_or_focus_session(sid);
        }
    }

    /// Recomputes `spotlight.rows` for `query`, keeping selection on a valid `SpotlightRow::Item`.
    pub fn refresh_spotlight(
        &mut self,
        keep_awake: bool,
        global_auto_approve: bool,
        query: impl Into<String>,
    ) {
        let next_query = query.into();
        let query_changed =
            normalize_search_text(&self.spotlight.query) != normalize_search_text(&next_query);
        let prev_identity_for_pane = self
            .spotlight
            .active_item()
            .map(SpotlightItem::identity_key);
        let prev_identity = if !query_changed {
            prev_identity_for_pane.clone()
        } else {
            None
        };

        self.spotlight.query = next_query;
        let unfiltered =
            build_spotlight_rows(self, keep_awake, global_auto_approve, &self.spotlight.query);
        self.spotlight.type_counts = SpotlightTypeCounts::from_rows(&unfiltered);
        self.spotlight.rows = filter_spotlight_rows_by_type(unfiltered, self.spotlight.type_filter);
        self.spotlight.selected_row_index = prev_identity
            .and_then(|key| {
                self.spotlight
                    .rows
                    .iter()
                    .position(|row| row.as_item().is_some_and(|item| item.identity_key() == key))
            })
            .or_else(|| self.spotlight.first_selectable_index());
        let next_identity = self
            .spotlight
            .active_item()
            .map(SpotlightItem::identity_key);
        if query_changed || next_identity.is_none() || next_identity != prev_identity_for_pane {
            self.spotlight.active_pane = SpotlightPaneFocus::Results;
            self.spotlight.selected_action_index = 0;
        }
    }

    /// Moves Spotlight keyboard selection by `delta`, skipping headers and wrapping safely.
    pub fn move_spotlight_selection(&mut self, delta: i32) {
        self.spotlight.move_selection(delta);
    }

    /// Returns the currently highlighted Spotlight item, if any.
    pub fn active_spotlight_item(&self) -> Option<&SpotlightItem> {
        self.spotlight.active_item()
    }

    /// Returns the set of session IDs that currently have at least one queued follow-up prompt.
    pub fn queued_session_ids(&self) -> HashSet<String> {
        self.queued_prompts
            .iter()
            .filter(|(_, queue)| !queue.is_empty())
            .map(|(session_id, _)| session_id.clone())
            .collect()
    }

    /// Removes `session_id` from the in-memory workspace snapshot and clears all per-session caches,
    /// re-selecting the next valid session if the deleted session was active.
    pub fn prune_deleted_session(&mut self, session_id: &str) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return;
        }

        let deleted_sub_ids: Vec<String> = self
            .snapshot
            .sessions
            .iter()
            .filter(|session| session.id == sid)
            .flat_map(|session| session.subagents.iter().map(|sub| sub.id.clone()))
            .collect();
        for sub_id in &deleted_sub_ids {
            self.subagent_messages.remove(sub_id);
            self.subagent_stopping_ids.remove(sub_id);
            self.stopped_subagents.remove(sub_id);
        }
        self.base_session_statuses.remove(sid);
        self.waiting_subagents_hints.remove(sid);
        self.local_completed_at.remove(sid);
        self.stopped_sessions.remove(sid);
        self.pre_perm_subagents
            .retain(|(parent_id, _), _| parent_id != sid);
        self.pre_perm_parent_summaries.remove(sid);

        self.snapshot.sessions.retain(|session| session.id != sid);
        for session in &mut self.snapshot.sessions {
            if session.parent_session_id.trim() == sid {
                session.parent_session_id.clear();
            }
        }
        self.synthetic_sessions.remove(sid);
        for synth in self.synthetic_sessions.values_mut() {
            if synth.parent_session_id.trim() == sid {
                synth.parent_session_id.clear();
            }
        }
        self.synthetic_base_titles.remove(sid);
        self.messages_by_session.remove(sid);
        self.diff_by_session.remove(sid);
        self.queued_prompts.remove(sid);
        self.session_errors.remove(sid);
        self.selected_model_by_session.remove(sid);
        self.auto_model_sessions.remove(sid);
        self.selected_agent_by_session.remove(sid);
        self.selected_model_by_session_agent
            .retain(|(id, _), _| id != sid);
        self.streaming_turns.remove(sid);
        self.collapsed_parent_ids.remove(sid);
        self.group_form.member_session_ids.remove(sid);
        if let Some(draft) = &mut self.new_session_draft
            && !draft.submitting
        {
            if draft.parent_session_id.as_deref() == Some(sid) {
                draft.parent_session_id = None;
                draft.parent_session_title = None;
            }
            if draft
                .branch_source
                .as_ref()
                .is_some_and(|src| src.session_id == sid)
            {
                draft.branch_source = None;
            }
        }

        let perm_ids: Vec<String> = self
            .pending_permissions
            .iter()
            .filter(|(_, perm)| perm.belongs_to_session(sid))
            .map(|(perm_id, _)| perm_id.clone())
            .collect();
        for perm_id in perm_ids {
            self.pending_permissions.remove(&perm_id);
            self.question_drafts.remove(&perm_id);
        }
        self.question_drafts.remove(sid);

        if self
            .inline_rename
            .as_ref()
            .is_some_and(|rename| rename.session_id == sid)
        {
            self.inline_rename = None;
        }
        if let ActiveModal::WorkflowRunLauncher {
            attach_session_id, ..
        } = &mut self.active_modal
            && attach_session_id.as_deref().map(str::trim) == Some(sid)
        {
            *attach_session_id = None;
        }
        if self
            .workflows
            .run_launcher
            .attach_session_id
            .as_deref()
            .map(str::trim)
            == Some(sid)
        {
            self.workflows.run_launcher.attach_session_id = None;
        }
        if self
            .workflows
            .run_launcher
            .parent_session_id
            .as_deref()
            .map(str::trim)
            == Some(sid)
        {
            self.workflows.run_launcher.parent_session_id = None;
        }
        if matches!(
            &self.active_modal,
            ActiveModal::MoveProject { session_id: modal_sid }
                | ActiveModal::AttachParent { session_id: modal_sid }
                | ActiveModal::DeleteSessionConfirm { session_id: modal_sid }
                if modal_sid == sid
        ) {
            self.close_modal();
        }
        if matches!(
            &self.chat_view_mode,
            ChatViewMode::Subagent {
                parent_session_id,
                ..
            } if parent_session_id == sid
        ) {
            self.close_subagent();
        }
        if self.selected_session_id.as_deref() == Some(sid) {
            self.selected_session_id = None;
            self.workflows.set_attach(None);
            self.active_header_popover = ActiveHeaderPopover::None;
            self.metadata_error = None;
        }
        self.select_default_session();
    }
}

const SPOTLIGHT_EMPTY_BUCKET_CAP: usize = 6;
const SPOTLIGHT_EMPTY_WORKFLOW_CAP: usize = 5;

/// Builds flattened Spotlight rows for either empty-query overview sections or scored search results.
pub fn build_spotlight_rows(
    state: &WorkspaceState,
    keep_awake: bool,
    global_auto_approve: bool,
    query: &str,
) -> Vec<SpotlightRow> {
    if normalize_search_text(query).is_empty() {
        build_empty_spotlight_rows(state, keep_awake, global_auto_approve)
    } else {
        build_search_spotlight_rows(state, keep_awake, global_auto_approve, query)
    }
}

/// Filters flattened Spotlight rows by category chip, dropping section headers with no matching items.
pub fn filter_spotlight_rows_by_type(
    rows: Vec<SpotlightRow>,
    filter: SpotlightTypeFilter,
) -> Vec<SpotlightRow> {
    if filter == SpotlightTypeFilter::All {
        return rows;
    }
    let mut out = Vec::new();
    let mut pending_header: Option<SpotlightRow> = None;
    for row in rows {
        match row {
            SpotlightRow::SectionHeader(_) => {
                pending_header = Some(row);
            }
            SpotlightRow::Item(item) => {
                if filter.matches_item(&item.kind) {
                    if let Some(hdr) = pending_header.take() {
                        out.push(hdr);
                    }
                    out.push(SpotlightRow::Item(item));
                }
            }
        }
    }
    out
}

/// Builds preview metadata for the right-hand detail pane of the 2-pane Spotlight modal.
pub fn build_spotlight_preview(state: &WorkspaceState, item: &SpotlightItem) -> SpotlightPreview {
    match &item.kind {
        SpotlightItemKind::Session {
            session_id,
            is_pinned,
            status,
            lifecycle_state,
            label_ids,
        } => {
            let sess = state.snapshot.sessions.iter().find(|s| s.id == *session_id);
            let is_sub_session = sess.is_some_and(|s| {
                let pid = s.parent_session_id.trim();
                !pid.is_empty() && pid != s.id
            });
            let mut badges = Vec::new();
            if let Some(s) = sess {
                badges.push(SpotlightPreviewBadge {
                    label: s.agent_type.display_name().to_string(),
                    tone: SpotlightBadgeTone::Default,
                });
            }
            if *is_pinned {
                badges.push(SpotlightPreviewBadge {
                    label: "Pinned".to_string(),
                    tone: SpotlightBadgeTone::Warn,
                });
            }
            if is_sub_session {
                badges.push(SpotlightPreviewBadge {
                    label: "Sub-session".to_string(),
                    tone: SpotlightBadgeTone::Default,
                });
            }
            let status_dot = Some(match status {
                SessionStatus::WaitingPermission => SpotlightStatusDot::Warn,
                SessionStatus::Running => SpotlightStatusDot::Run,
                SessionStatus::Error => SpotlightStatusDot::Error,
                SessionStatus::Idle => SpotlightStatusDot::Idle,
            });
            let status_label = match status {
                SessionStatus::WaitingPermission => "Needs approval",
                SessionStatus::Running => "Running",
                SessionStatus::Error => "Error",
                SessionStatus::Idle => "Idle",
            };
            let stats_text = if let Some(s) = sess
                && !s.subagents.is_empty()
            {
                let sub_count = s.subagents.len();
                format!(
                    "{status_label} · {sub_count} {}",
                    if sub_count == 1 {
                        "subagent"
                    } else {
                        "subagents"
                    }
                )
            } else {
                status_label.to_string()
            };
            let subtitle = sess
                .map(|s| {
                    let proj = s.project_name.trim();
                    let group_name = state
                        .snapshot
                        .groups
                        .iter()
                        .find(|g| g.id.trim() == s.group_id.trim() && !s.group_id.trim().is_empty())
                        .map(|g| g.name.trim())
                        .filter(|n| !n.is_empty());
                    match (proj.is_empty(), group_name) {
                        (false, Some(g)) => format!("{proj} / {g}"),
                        (false, None) => proj.to_string(),
                        (true, Some(g)) => g.to_string(),
                        (true, None) => item.subtitle.clone(),
                    }
                })
                .unwrap_or_else(|| item.subtitle.clone());
            let summary_text = sess.and_then(|s| {
                let sum = s.summary.trim();
                if !sum.is_empty() {
                    Some(sum.to_string())
                } else {
                    let act = s.activity.trim();
                    (!act.is_empty()).then(|| act.to_string())
                }
            });
            let project_name_for_color = sess
                .map(|s| s.project_name.trim())
                .filter(|n| !n.is_empty())
                .map(ToString::to_string);
            SpotlightPreview {
                kind_label: "Session",
                title: item.title.clone(),
                subtitle,
                stats_text,
                status_dot,
                badges,
                label_ids: label_ids.clone(),
                lifecycle_state: *lifecycle_state,
                project_name_for_color,
                is_sub_session,
                summary_text,
            }
        }
        SpotlightItemKind::Project {
            project_name,
            session_count,
        } => {
            let key = normalize_project_key(project_name);
            let direct_on = state
                .auto_approve
                .projects
                .get(&key)
                .copied()
                .unwrap_or(false);
            let auto_badge = if direct_on {
                SpotlightPreviewBadge {
                    label: "Auto-Approve: On".to_string(),
                    tone: SpotlightBadgeTone::Positive,
                }
            } else if state.auto_approve.global {
                SpotlightPreviewBadge {
                    label: "Auto-Approve: Global".to_string(),
                    tone: SpotlightBadgeTone::Accent,
                }
            } else {
                SpotlightPreviewBadge {
                    label: "Auto-Approve: Off".to_string(),
                    tone: SpotlightBadgeTone::Default,
                }
            };
            let waiting = state
                .snapshot
                .sessions
                .iter()
                .filter(|s| {
                    normalize_project_key(&s.project_name) == key
                        && state.effective_session_status(s) == SessionStatus::WaitingPermission
                })
                .count();
            let running = state
                .snapshot
                .sessions
                .iter()
                .filter(|s| {
                    normalize_project_key(&s.project_name) == key
                        && state.effective_session_status(s) == SessionStatus::Running
                })
                .count();
            let proj_id = state
                .snapshot
                .projects
                .iter()
                .find(|p| normalize_project_key(&p.name) == key)
                .map(|p| p.id.as_str());
            let group_count = proj_id
                .map(|pid| {
                    state
                        .snapshot
                        .groups
                        .iter()
                        .filter(|g| g.project_id.trim() == pid.trim())
                        .count()
                })
                .unwrap_or(0);
            let mut stats_parts = vec![format!(
                "{session_count} {}",
                if *session_count == 1 {
                    "session"
                } else {
                    "sessions"
                }
            )];
            if group_count > 0 {
                stats_parts.push(format!(
                    "{group_count} {}",
                    if group_count == 1 { "group" } else { "groups" }
                ));
            }
            if waiting > 0 {
                stats_parts.push(format!("{waiting} waiting"));
            } else if running > 0 {
                stats_parts.push(format!("{running} running"));
            }
            let status_dot = if waiting > 0 {
                Some(SpotlightStatusDot::Warn)
            } else if running > 0 {
                Some(SpotlightStatusDot::Run)
            } else {
                None
            };
            let ws_path = state
                .snapshot
                .projects
                .iter()
                .find(|p| normalize_project_key(&p.name) == key)
                .map(|p| p.path.trim())
                .filter(|p| !p.is_empty())
                .or_else(|| {
                    state
                        .snapshot
                        .sessions
                        .iter()
                        .find(|s| {
                            normalize_project_key(&s.project_name) == key
                                && !s.workspace_path.trim().is_empty()
                        })
                        .map(|s| s.workspace_path.trim())
                })
                .unwrap_or("Project");
            SpotlightPreview {
                kind_label: "Project",
                title: item.title.clone(),
                subtitle: ws_path.to_string(),
                stats_text: stats_parts.join(" · "),
                status_dot,
                badges: vec![auto_badge],
                label_ids: Vec::new(),
                lifecycle_state: None,
                project_name_for_color: Some(project_name.clone()),
                is_sub_session: false,
                summary_text: None,
            }
        }
        SpotlightItemKind::Group {
            group_id,
            project_name,
        } => {
            let gid = group_id.trim();
            let mut threads = 0usize;
            let mut has_waiting = false;
            let mut has_running = false;
            for s in &state.snapshot.sessions {
                if s.group_id.trim() == gid {
                    let pid = s.parent_session_id.trim();
                    if pid.is_empty() || pid == s.id {
                        threads = threads.saturating_add(1);
                    }
                    match state.effective_session_status(s) {
                        SessionStatus::WaitingPermission => has_waiting = true,
                        SessionStatus::Running => has_running = true,
                        _ => {}
                    }
                }
            }
            let mut stats_parts = vec![format!(
                "{threads} {}",
                if threads == 1 { "thread" } else { "threads" }
            )];
            if has_waiting {
                stats_parts.push("waiting approval".to_string());
            } else if has_running {
                stats_parts.push("running".to_string());
            }
            let status_dot = if has_waiting {
                Some(SpotlightStatusDot::Warn)
            } else if has_running {
                Some(SpotlightStatusDot::Run)
            } else {
                None
            };
            SpotlightPreview {
                kind_label: "Group",
                title: item.title.clone(),
                subtitle: project_name.clone(),
                stats_text: stats_parts.join(" · "),
                status_dot,
                badges: vec![SpotlightPreviewBadge {
                    label: "Group".to_string(),
                    tone: SpotlightBadgeTone::Default,
                }],
                label_ids: Vec::new(),
                lifecycle_state: None,
                project_name_for_color: (!project_name.trim().is_empty())
                    .then(|| project_name.clone()),
                is_sub_session: false,
                summary_text: None,
            }
        }
        SpotlightItemKind::Label { session_count, .. } => SpotlightPreview {
            kind_label: "Label",
            title: item.title.clone(),
            subtitle: "Session label".to_string(),
            stats_text: format!(
                "{session_count} {}",
                if *session_count == 1 {
                    "session"
                } else {
                    "sessions"
                }
            ),
            status_dot: None,
            badges: vec![SpotlightPreviewBadge {
                label: "Label".to_string(),
                tone: SpotlightBadgeTone::Default,
            }],
            label_ids: Vec::new(),
            lifecycle_state: None,
            project_name_for_color: None,
            is_sub_session: false,
            summary_text: None,
        },
        SpotlightItemKind::Action { .. } => SpotlightPreview {
            kind_label: "Action",
            title: item.title.clone(),
            subtitle: item.subtitle.clone(),
            stats_text: "Command".to_string(),
            status_dot: None,
            badges: vec![SpotlightPreviewBadge {
                label: "Action".to_string(),
                tone: SpotlightBadgeTone::Accent,
            }],
            label_ids: Vec::new(),
            lifecycle_state: None,
            project_name_for_color: None,
            is_sub_session: false,
            summary_text: None,
        },
        SpotlightItemKind::WorkflowTemplate { .. } => SpotlightPreview {
            kind_label: "Template",
            title: item.title.clone(),
            subtitle: item.subtitle.clone(),
            stats_text: "Workflow template".to_string(),
            status_dot: None,
            badges: vec![SpotlightPreviewBadge {
                label: "Workflow".to_string(),
                tone: SpotlightBadgeTone::Accent,
            }],
            label_ids: Vec::new(),
            lifecycle_state: None,
            project_name_for_color: None,
            is_sub_session: false,
            summary_text: None,
        },
        SpotlightItemKind::WorkflowRun {
            status,
            template_name,
            ..
        } => {
            let status_dot = match status {
                WorkflowRunStatus::Running => Some(SpotlightStatusDot::Run),
                WorkflowRunStatus::WaitingCheckpoint => Some(SpotlightStatusDot::Warn),
                WorkflowRunStatus::Failed => Some(SpotlightStatusDot::Error),
                _ => Some(SpotlightStatusDot::Idle),
            };
            SpotlightPreview {
                kind_label: "Workflow",
                title: item.title.clone(),
                subtitle: template_name.clone(),
                stats_text: item.subtitle.clone(),
                status_dot,
                badges: vec![SpotlightPreviewBadge {
                    label: format!("{status:?}"),
                    tone: SpotlightBadgeTone::Default,
                }],
                label_ids: Vec::new(),
                lifecycle_state: None,
                project_name_for_color: None,
                is_sub_session: false,
                summary_text: None,
            }
        }
        SpotlightItemKind::AutomationJob { enabled, .. } => SpotlightPreview {
            kind_label: "Schedule",
            title: item.title.clone(),
            subtitle: item.subtitle.clone(),
            stats_text: if *enabled { "Enabled" } else { "Paused" }.to_string(),
            status_dot: Some(if *enabled {
                SpotlightStatusDot::Run
            } else {
                SpotlightStatusDot::Idle
            }),
            badges: vec![SpotlightPreviewBadge {
                label: if *enabled { "Active" } else { "Paused" }.to_string(),
                tone: if *enabled {
                    SpotlightBadgeTone::Positive
                } else {
                    SpotlightBadgeTone::Default
                },
            }],
            label_ids: Vec::new(),
            lifecycle_state: None,
            project_name_for_color: None,
            is_sub_session: false,
            summary_text: None,
        },
        SpotlightItemKind::Feature {
            status,
            done_tasks,
            total_tasks,
            ..
        } => {
            let status_dot = match status {
                FeatureStatus::Running | FeatureStatus::Planning => Some(SpotlightStatusDot::Run),
                FeatureStatus::WaitingConfirm
                | FeatureStatus::Paused
                | FeatureStatus::SpecReview => Some(SpotlightStatusDot::Warn),
                FeatureStatus::PlanFailed => Some(SpotlightStatusDot::Error),
                FeatureStatus::Brainstorming
                | FeatureStatus::Draft
                | FeatureStatus::Done
                | FeatureStatus::Ready => Some(SpotlightStatusDot::Idle),
            };
            SpotlightPreview {
                kind_label: "Feature",
                title: item.title.clone(),
                subtitle: item.subtitle.clone(),
                stats_text: format!("{done_tasks}/{total_tasks} tasks"),
                status_dot,
                badges: vec![SpotlightPreviewBadge {
                    label: feature_status_label(*status).to_string(),
                    tone: match status {
                        FeatureStatus::Running | FeatureStatus::Done => {
                            SpotlightBadgeTone::Positive
                        }
                        FeatureStatus::WaitingConfirm
                        | FeatureStatus::Paused
                        | FeatureStatus::SpecReview => SpotlightBadgeTone::Warn,
                        FeatureStatus::PlanFailed => SpotlightBadgeTone::Warn,
                        FeatureStatus::Brainstorming
                        | FeatureStatus::Planning
                        | FeatureStatus::Draft
                        | FeatureStatus::Ready => SpotlightBadgeTone::Default,
                    },
                }],
                label_ids: Vec::new(),
                lifecycle_state: None,
                project_name_for_color: None,
                is_sub_session: false,
                summary_text: None,
            }
        }
    }
}

/// Builds the context actions rendered in Spotlight's right-hand detail pane for `item`.
pub fn build_spotlight_context_actions(
    state: &WorkspaceState,
    item: &SpotlightItem,
) -> Vec<SpotlightContextAction> {
    match &item.kind {
        SpotlightItemKind::Session {
            session_id,
            is_pinned,
            ..
        } => {
            let sess = state.snapshot.sessions.iter().find(|s| s.id == *session_id);
            let has_ws = sess.is_some_and(|s| !s.workspace_path.trim().is_empty());
            let is_busy = sess.is_some_and(|s| {
                matches!(
                    state.effective_session_status(s),
                    SessionStatus::Running | SessionStatus::WaitingPermission
                )
            });
            vec![
                SpotlightContextAction {
                    id: SpotlightContextActionId::OpenSession,
                    label: "Open session".to_string(),
                    shortcut_hint: Some("↵"),
                    badge: None,
                    is_danger: false,
                    disabled: false,
                    disabled_reason: None,
                },
                SpotlightContextAction {
                    id: SpotlightContextActionId::OpenInSplit,
                    label: "Split right".to_string(),
                    shortcut_hint: None,
                    badge: None,
                    is_danger: false,
                    disabled: false,
                    disabled_reason: None,
                },
                SpotlightContextAction {
                    id: SpotlightContextActionId::SplitDown,
                    label: "Split down".to_string(),
                    shortcut_hint: None,
                    badge: None,
                    is_danger: false,
                    disabled: false,
                    disabled_reason: None,
                },
                SpotlightContextAction {
                    id: SpotlightContextActionId::OpenInNewWindow,
                    label: "Open in new window".to_string(),
                    shortcut_hint: None,
                    badge: None,
                    is_danger: false,
                    disabled: false,
                    disabled_reason: None,
                },
                SpotlightContextAction {
                    id: SpotlightContextActionId::NewSubSession,
                    label: "Create sub-session".to_string(),
                    shortcut_hint: None,
                    badge: None,
                    is_danger: false,
                    disabled: false,
                    disabled_reason: None,
                },
                SpotlightContextAction {
                    id: SpotlightContextActionId::TogglePin,
                    label: if *is_pinned {
                        "Unpin session"
                    } else {
                        "Pin session"
                    }
                    .to_string(),
                    shortcut_hint: None,
                    badge: (*is_pinned).then(|| "Pinned".to_string()),
                    is_danger: false,
                    disabled: false,
                    disabled_reason: None,
                },
                SpotlightContextAction {
                    id: SpotlightContextActionId::RenameSession,
                    label: "Rename session".to_string(),
                    shortcut_hint: None,
                    badge: None,
                    is_danger: false,
                    disabled: false,
                    disabled_reason: None,
                },
                SpotlightContextAction {
                    id: SpotlightContextActionId::OpenProjectInEditor,
                    label: "Open in editor".to_string(),
                    shortcut_hint: None,
                    badge: None,
                    is_danger: false,
                    disabled: !has_ws,
                    disabled_reason: (!has_ws).then(|| "No workspace path".to_string()),
                },
                SpotlightContextAction {
                    id: SpotlightContextActionId::DeleteSession,
                    label: "Delete session".to_string(),
                    shortcut_hint: None,
                    badge: None,
                    is_danger: true,
                    disabled: is_busy,
                    disabled_reason: is_busy
                        .then(|| "Stop active session before deleting".to_string()),
                },
            ]
        }
        SpotlightItemKind::Project { project_name, .. } => {
            let key = normalize_project_key(project_name);
            let direct_on = state
                .auto_approve
                .projects
                .get(&key)
                .copied()
                .unwrap_or(false);
            let via_global = state.auto_approve.global;
            let has_ws = state
                .snapshot
                .projects
                .iter()
                .any(|p| normalize_project_key(&p.name) == key && !p.path.trim().is_empty())
                || state.snapshot.sessions.iter().any(|s| {
                    normalize_project_key(&s.project_name) == key
                        && !s.workspace_path.trim().is_empty()
                });
            vec![
                SpotlightContextAction {
                    id: SpotlightContextActionId::FilterProject,
                    label: "Open project".to_string(),
                    shortcut_hint: Some("↵"),
                    badge: None,
                    is_danger: false,
                    disabled: false,
                    disabled_reason: None,
                },
                SpotlightContextAction {
                    id: SpotlightContextActionId::NewSessionInProject,
                    label: "New session".to_string(),
                    shortcut_hint: None,
                    badge: None,
                    is_danger: false,
                    disabled: false,
                    disabled_reason: None,
                },
                SpotlightContextAction {
                    id: SpotlightContextActionId::OpenProjectInEditor,
                    label: "Open in editor".to_string(),
                    shortcut_hint: None,
                    badge: None,
                    is_danger: false,
                    disabled: !has_ws,
                    disabled_reason: (!has_ws).then(|| "No workspace path".to_string()),
                },
                SpotlightContextAction {
                    id: SpotlightContextActionId::ToggleProjectAutoApprove,
                    label: if direct_on {
                        "Disable Auto-Approve"
                    } else {
                        "Enable Auto-Approve"
                    }
                    .to_string(),
                    shortcut_hint: None,
                    badge: Some(
                        if direct_on {
                            "On"
                        } else if via_global {
                            "Global"
                        } else {
                            "Off"
                        }
                        .to_string(),
                    ),
                    is_danger: false,
                    disabled: false,
                    disabled_reason: None,
                },
            ]
        }
        SpotlightItemKind::Group { .. } => vec![
            SpotlightContextAction {
                id: SpotlightContextActionId::FilterGroup,
                label: "Open group".to_string(),
                shortcut_hint: Some("↵"),
                badge: None,
                is_danger: false,
                disabled: false,
                disabled_reason: None,
            },
            SpotlightContextAction {
                id: SpotlightContextActionId::NewSessionInGroup,
                label: "New session in group".to_string(),
                shortcut_hint: None,
                badge: None,
                is_danger: false,
                disabled: false,
                disabled_reason: None,
            },
        ],
        SpotlightItemKind::Label { .. } => vec![SpotlightContextAction {
            id: SpotlightContextActionId::FilterLabel,
            label: "Filter by label".to_string(),
            shortcut_hint: Some("↵"),
            badge: None,
            is_danger: false,
            disabled: false,
            disabled_reason: None,
        }],
        SpotlightItemKind::Action { .. }
        | SpotlightItemKind::WorkflowTemplate { .. }
        | SpotlightItemKind::WorkflowRun { .. }
        | SpotlightItemKind::AutomationJob { .. }
        | SpotlightItemKind::Feature { .. } => vec![SpotlightContextAction {
            id: SpotlightContextActionId::RunPrimary,
            label: "Run action".to_string(),
            shortcut_hint: Some("↵"),
            badge: None,
            is_danger: false,
            disabled: false,
            disabled_reason: None,
        }],
    }
}

fn build_empty_spotlight_rows(
    state: &WorkspaceState,
    keep_awake: bool,
    global_auto_approve: bool,
) -> Vec<SpotlightRow> {
    let mut active_or_pinned: Vec<(&Session, SessionStatus, u8)> = Vec::new();
    let mut recent: Vec<(&Session, SessionStatus)> = Vec::new();

    for session in &state.snapshot.sessions {
        let eff_status = state.effective_session_status(session);
        let urgency = spotlight_urgency_rank(eff_status, session.pinned_at_ms.is_some());
        if urgency > 0 {
            active_or_pinned.push((session, eff_status, urgency));
        } else {
            recent.push((session, eff_status));
        }
    }

    active_or_pinned.sort_by(|(a, _, urg_a), (b, _, urg_b)| {
        urg_b
            .cmp(urg_a)
            .then_with(|| b.pinned_at_ms.cmp(&a.pinned_at_ms))
            .then_with(|| compare_updated_desc_then_id(a, b))
    });
    recent.sort_by(|(a, _), (b, _)| compare_updated_desc_then_id(a, b));

    let mut rows = Vec::new();

    if !active_or_pinned.is_empty() {
        rows.push(SpotlightRow::SectionHeader("Active & Pinned".to_string()));
        for (session, eff_status, _) in active_or_pinned
            .into_iter()
            .take(SPOTLIGHT_EMPTY_BUCKET_CAP)
        {
            rows.push(SpotlightRow::Item(make_session_spotlight_item(
                session, eff_status, 0,
            )));
        }
    }

    if !recent.is_empty() {
        rows.push(SpotlightRow::SectionHeader("Recent".to_string()));
        for (session, eff_status) in recent.into_iter().take(SPOTLIGHT_EMPTY_BUCKET_CAP) {
            rows.push(SpotlightRow::Item(make_session_spotlight_item(
                session, eff_status, 0,
            )));
        }
    }

    let projects = state.project_entries();
    if !projects.is_empty() {
        rows.push(SpotlightRow::SectionHeader("Projects".to_string()));
        for entry in projects.into_iter().take(SPOTLIGHT_EMPTY_BUCKET_CAP) {
            rows.push(SpotlightRow::Item(make_project_spotlight_item(entry, 0)));
        }
    }

    let mut active_features: Vec<&FeatureView> = state
        .features
        .features
        .iter()
        .filter(|view| view.progress.status.is_active())
        .collect();
    if !active_features.is_empty() {
        active_features.sort_by(|a, b| {
            b.feature
                .updated_at_ms
                .cmp(&a.feature.updated_at_ms)
                .then_with(|| a.feature.id.cmp(&b.feature.id))
        });
        rows.push(SpotlightRow::SectionHeader("Features".to_string()));
        for view in active_features.into_iter().take(4) {
            rows.push(SpotlightRow::Item(make_feature_spotlight_item(view, 0)));
        }
    }

    let mut active_runs: Vec<&WorkflowRun> = state
        .workflows
        .runs
        .iter()
        .filter(|run| run.status.is_active())
        .collect();
    if !active_runs.is_empty() {
        active_runs.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        rows.push(SpotlightRow::SectionHeader("Workflows".to_string()));
        for run in active_runs.into_iter().take(SPOTLIGHT_EMPTY_WORKFLOW_CAP) {
            rows.push(SpotlightRow::Item(make_workflow_run_spotlight_item(run, 0)));
        }
    }

    rows.push(SpotlightRow::SectionHeader("Quick Actions".to_string()));
    for (action, title, subtitle, _) in
        spotlight_quick_actions(state.sidebar_collapsed, keep_awake, global_auto_approve)
    {
        rows.push(SpotlightRow::Item(SpotlightItem {
            kind: SpotlightItemKind::Action { action },
            title,
            subtitle,
            score: 0,
        }));
    }

    rows
}

fn build_search_spotlight_rows(
    state: &WorkspaceState,
    keep_awake: bool,
    global_auto_approve: bool,
    query: &str,
) -> Vec<SpotlightRow> {
    let label_name_by_id: HashMap<&str, &str> = state
        .snapshot
        .labels
        .iter()
        .map(|label| (label.id.as_str(), label.name.as_str()))
        .collect();
    let group_name_by_id: HashMap<&str, &str> = state
        .snapshot
        .groups
        .iter()
        .filter_map(|group| {
            let id = group.id.trim();
            (!id.is_empty()).then_some((id, group.name.as_str()))
        })
        .collect();
    let project_by_id: HashMap<&str, &Project> = state
        .snapshot
        .projects
        .iter()
        .filter_map(|proj| {
            let id = proj.id.trim();
            (!id.is_empty()).then_some((id, proj))
        })
        .collect();
    let session_by_id: HashMap<&str, &Session> = state
        .snapshot
        .sessions
        .iter()
        .map(|sess| (sess.id.as_str(), sess))
        .collect();
    let project_basename_by_key: HashMap<String, String> = state
        .snapshot
        .projects
        .iter()
        .filter_map(|proj| {
            let key = normalize_project_key(&proj.name);
            let folder = Path::new(proj.path.trim())
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::trim)
                .filter(|name| !name.is_empty())?;
            (!key.is_empty()).then_some((key, folder.to_string()))
        })
        .collect();

    let mut label_session_counts: HashMap<&str, usize> = HashMap::new();
    let mut group_root_counts: HashMap<&str, usize> = HashMap::new();
    for session in &state.snapshot.sessions {
        let mut seen = HashSet::new();
        for label_id in &session.label_ids {
            if seen.insert(label_id.as_str()) {
                let count = label_session_counts.entry(label_id.as_str()).or_insert(0);
                *count = count.saturating_add(1);
            }
        }
        let pid = session.parent_session_id.trim();
        let gid = session.group_id.trim();
        if (pid.is_empty() || pid == session.id) && !gid.is_empty() {
            let count = group_root_counts.entry(gid).or_insert(0);
            *count = count.saturating_add(1);
        }
    }

    let mut scored: Vec<(SpotlightItem, u8, i64)> = Vec::new();

    for session in &state.snapshot.sessions {
        let title = session_display_title(session);
        let mut secondaries: Vec<&str> = Vec::new();
        let project = session.project_name.trim();
        if !project.is_empty() {
            secondaries.push(project);
        }
        let summary = session.summary.trim();
        if !summary.is_empty() {
            secondaries.push(summary);
        }
        let activity = session.activity.trim();
        if !activity.is_empty() {
            secondaries.push(activity);
        }
        let effective_group_id = if !session.group_id.trim().is_empty() {
            session.group_id.trim()
        } else {
            let pid = session.parent_session_id.trim();
            if !pid.is_empty() && pid != session.id {
                session_by_id
                    .get(pid)
                    .map(|parent| parent.group_id.trim())
                    .unwrap_or("")
            } else {
                ""
            }
        };
        if let Some(&group_name) = group_name_by_id.get(effective_group_id) {
            let clean = group_name.trim();
            if !clean.is_empty() {
                secondaries.push(clean);
            }
        }
        for label_id in &session.label_ids {
            if let Some(&label_name) = label_name_by_id.get(label_id.as_str()) {
                let clean = label_name.trim();
                if !clean.is_empty() {
                    secondaries.push(clean);
                }
            }
        }
        secondaries.push(session.agent_type.display_name());
        secondaries.push(session.agent_type.as_str());
        let model = session.model.trim();
        if !model.is_empty() {
            secondaries.push(model);
        }

        if let Some(score) = score_spotlight_match(query, &title, &secondaries) {
            let eff_status = state.effective_session_status(session);
            let urgency = spotlight_urgency_rank(eff_status, session.pinned_at_ms.is_some());
            scored.push((
                make_session_spotlight_item(session, eff_status, score),
                urgency,
                session.updated_at_ms,
            ));
        }
    }

    for entry in state.project_entries() {
        let key = normalize_project_key(&entry.name);
        let mut secondaries: Vec<&str> = Vec::new();
        if let Some(folder) = project_basename_by_key.get(&key)
            && !folder.eq_ignore_ascii_case(entry.name.trim())
        {
            secondaries.push(folder.as_str());
        }
        if let Some(score) = score_spotlight_match(query, &entry.name, &secondaries) {
            scored.push((make_project_spotlight_item(entry, score), 0, 0));
        }
    }

    for group in &state.snapshot.groups {
        let gid = group.id.trim();
        let project_name = resolve_group_project_name(state, group, &project_by_id);
        let mut secondaries: Vec<&str> = Vec::new();
        if !project_name.is_empty() {
            secondaries.push(project_name.as_str());
        }
        if let Some(score) = score_spotlight_match(query, &group.name, &secondaries) {
            let session_count = group_root_counts.get(gid).copied().unwrap_or(0);
            let subtitle = if project_name.is_empty() {
                format!("{session_count} phiên")
            } else {
                format!("{project_name} · {session_count} phiên")
            };
            scored.push((
                SpotlightItem {
                    kind: SpotlightItemKind::Group {
                        group_id: gid.to_string(),
                        project_name,
                    },
                    title: group.name.clone(),
                    subtitle,
                    score,
                },
                0,
                0,
            ));
        }
    }

    for label in &state.snapshot.labels {
        if let Some(score) = score_spotlight_match(query, &label.name, &[]) {
            let session_count = label_session_counts
                .get(label.id.as_str())
                .copied()
                .unwrap_or(0);
            scored.push((
                SpotlightItem {
                    kind: SpotlightItemKind::Label {
                        label_id: label.id.clone(),
                        color: label.color.clone(),
                        session_count,
                    },
                    title: label.name.clone(),
                    subtitle: format!("{session_count} phiên"),
                    score,
                },
                0,
                0,
            ));
        }
    }

    for view in &state.features.features {
        let title = view.feature.title.trim();
        let display_title = if title.is_empty() {
            view.feature.id.as_str()
        } else {
            title
        };
        let status_label = feature_status_label(view.progress.status);
        let mut secondaries: Vec<&str> = Vec::new();
        let proj = view.feature.project_name.trim();
        if !proj.is_empty() {
            secondaries.push(proj);
        }
        let req = view.feature.requirement.trim();
        if !req.is_empty() {
            secondaries.push(req);
        }
        secondaries.push(status_label);
        if let Some(score) = score_spotlight_match(query, display_title, &secondaries) {
            scored.push((
                make_feature_spotlight_item(view, score),
                u8::from(view.progress.status.is_active()),
                view.feature.updated_at_ms,
            ));
        }
    }

    for template in &state.workflows.templates {
        let title = workflow_template_display_title(template);
        let mut secondaries: Vec<&str> = Vec::new();
        let desc = template.description.trim();
        if !desc.is_empty() {
            secondaries.push(desc);
        }
        let default_proj = template.default_project_name.trim();
        if !default_proj.is_empty() {
            secondaries.push(default_proj);
        }
        if let Some(score) = score_spotlight_match(query, &title, &secondaries) {
            scored.push((
                make_workflow_template_spotlight_item(template, score),
                0,
                template.updated_at_ms,
            ));
        }
    }

    for run in &state.workflows.runs {
        let title = workflow_run_display_title(run);
        let status_label = workflow_run_status_label(run.status);
        let mut secondaries: Vec<&str> = Vec::new();
        let tpl_name = run.template_name.trim();
        if !tpl_name.is_empty() {
            secondaries.push(tpl_name);
        }
        let proj = run.project_name.trim();
        if !proj.is_empty() {
            secondaries.push(proj);
        }
        secondaries.push(status_label);
        if let Some(score) = score_spotlight_match(query, &title, &secondaries) {
            scored.push((
                make_workflow_run_spotlight_item(run, score),
                u8::from(run.status.is_active()),
                run.updated_at_ms,
            ));
        }
    }

    for job in &state.automations.jobs {
        let title = if job.name.trim().is_empty() {
            job.id.clone()
        } else {
            job.name.trim().to_string()
        };
        let action_summary = automation_action_summary(job);
        let status_label = if job.enabled {
            "đang bật"
        } else {
            "đang tắt"
        };
        let mut secondaries: Vec<&str> = Vec::new();
        let proj = job.action.project_name.trim();
        if !proj.is_empty() {
            secondaries.push(proj);
        }
        let tpl = job.action.template_name.trim();
        if !tpl.is_empty() {
            secondaries.push(tpl);
        }
        secondaries.push(&action_summary);
        secondaries.push(status_label);
        if let Some(score) = score_spotlight_match(query, &title, &secondaries) {
            scored.push((
                make_automation_job_spotlight_item(job, score),
                u8::from(job.enabled),
                job.updated_at_ms,
            ));
        }
    }

    for (action, title, subtitle, secondaries) in
        spotlight_quick_actions(state.sidebar_collapsed, keep_awake, global_auto_approve)
    {
        if let Some(score) = score_spotlight_match(query, &title, secondaries) {
            scored.push((
                SpotlightItem {
                    kind: SpotlightItemKind::Action { action },
                    title,
                    subtitle,
                    score,
                },
                0,
                0,
            ));
        }
    }

    if scored.is_empty() {
        return Vec::new();
    }

    scored.sort_by(|(item_a, urg_a, upd_a), (item_b, urg_b, upd_b)| {
        item_b
            .score
            .cmp(&item_a.score)
            .then_with(|| urg_b.cmp(urg_a))
            .then_with(|| upd_b.cmp(upd_a))
            .then_with(|| {
                item_a
                    .title
                    .to_lowercase()
                    .cmp(&item_b.title.to_lowercase())
            })
            .then_with(|| item_a.title.cmp(&item_b.title))
            .then_with(|| item_a.identity_key().cmp(&item_b.identity_key()))
    });

    let mut rows = Vec::with_capacity(scored.len().saturating_add(1));
    rows.push(SpotlightRow::SectionHeader(format!(
        "Results ({})",
        scored.len()
    )));
    for (item, _, _) in scored {
        rows.push(SpotlightRow::Item(item));
    }
    rows
}

fn spotlight_urgency_rank(status: SessionStatus, is_pinned: bool) -> u8 {
    match status {
        SessionStatus::WaitingPermission => 3,
        SessionStatus::Running => 2,
        SessionStatus::Idle | SessionStatus::Error => u8::from(is_pinned),
    }
}

fn session_display_title(session: &Session) -> String {
    let trimmed = session.title.trim();
    if trimmed.is_empty() {
        session.id.clone()
    } else {
        trimmed.to_string()
    }
}

fn make_session_spotlight_item(
    session: &Session,
    effective_status: SessionStatus,
    score: u32,
) -> SpotlightItem {
    let project = session.project_name.trim();
    let agent = session.agent_type.display_name();
    let subtitle = if project.is_empty() {
        agent.to_string()
    } else {
        format!("{project} · {agent}")
    };
    SpotlightItem {
        kind: SpotlightItemKind::Session {
            session_id: session.id.clone(),
            is_pinned: session.pinned_at_ms.is_some(),
            status: effective_status,
            lifecycle_state: session.lifecycle_state,
            label_ids: session.label_ids.clone(),
        },
        title: session_display_title(session),
        subtitle,
        score,
    }
}

fn make_project_spotlight_item(entry: ProjectEntry, score: u32) -> SpotlightItem {
    let subtitle = format!("{} phiên", entry.session_count);
    SpotlightItem {
        kind: SpotlightItemKind::Project {
            project_name: entry.name.clone(),
            session_count: entry.session_count,
        },
        title: entry.name,
        subtitle,
        score,
    }
}

fn workflow_template_display_title(template: &WorkflowTemplate) -> String {
    let trimmed = template.name.trim();
    if trimmed.is_empty() {
        template.id.clone()
    } else {
        trimmed.to_string()
    }
}

fn workflow_run_display_title(run: &WorkflowRun) -> String {
    let trimmed = run.name.trim();
    if trimmed.is_empty() {
        run.id.clone()
    } else {
        trimmed.to_string()
    }
}

fn make_feature_spotlight_item(view: &FeatureView, score: u32) -> SpotlightItem {
    let status_label = feature_status_label(view.progress.status);
    let project = view.feature.project_name.trim();
    let progress = format!(
        "{}/{} ({}%)",
        view.progress.done_tasks, view.progress.total_tasks, view.progress.percent
    );
    let subtitle = if project.is_empty() {
        format!("{status_label} · {progress}")
    } else {
        format!("{status_label} · {progress} · {project}")
    };
    let title = if view.feature.title.trim().is_empty() {
        view.feature.id.clone()
    } else {
        view.feature.title.trim().to_string()
    };
    SpotlightItem {
        kind: SpotlightItemKind::Feature {
            feature_id: view.feature.id.clone(),
            status: view.progress.status,
            done_tasks: view.progress.done_tasks,
            total_tasks: view.progress.total_tasks,
        },
        title,
        subtitle,
        score,
    }
}

fn make_workflow_template_spotlight_item(template: &WorkflowTemplate, score: u32) -> SpotlightItem {
    SpotlightItem {
        kind: SpotlightItemKind::WorkflowTemplate {
            template_id: template.id.clone(),
        },
        title: workflow_template_display_title(template),
        subtitle: format!("Template · {} bước", template.steps.len()),
        score,
    }
}

fn make_workflow_run_spotlight_item(run: &WorkflowRun, score: u32) -> SpotlightItem {
    let status_label = workflow_run_status_label(run.status);
    let project = run.project_name.trim();
    let subtitle = if project.is_empty() {
        format!("Run · {status_label}")
    } else {
        format!("Run · {status_label} · {project}")
    };
    SpotlightItem {
        kind: SpotlightItemKind::WorkflowRun {
            run_id: run.id.clone(),
            status: run.status,
            template_name: run.template_name.clone(),
        },
        title: workflow_run_display_title(run),
        subtitle,
        score,
    }
}

fn make_automation_job_spotlight_item(job: &AutomationJob, score: u32) -> SpotlightItem {
    let status = if job.enabled {
        "Đang bật"
    } else {
        "Đang tắt"
    };
    let action = automation_action_summary(job);
    let project = job.action.project_name.trim();
    let subtitle = if project.is_empty() {
        format!("{status} · {action}")
    } else {
        format!("{status} · {action} · {project}")
    };
    let title = if job.name.trim().is_empty() {
        job.id.clone()
    } else {
        job.name.trim().to_string()
    };
    SpotlightItem {
        kind: SpotlightItemKind::AutomationJob {
            job_id: job.id.clone(),
            enabled: job.enabled,
        },
        title,
        subtitle,
        score,
    }
}

fn spotlight_quick_actions(
    sidebar_collapsed: bool,
    keep_awake: bool,
    global_auto_approve: bool,
) -> [(SpotlightActionKind, String, String, &'static [&'static str]); 27] {
    [
        (
            SpotlightActionKind::NewSession,
            "Tạo phiên mới".to_string(),
            "Mở bản nháp phiên Antigravity mới".to_string(),
            &["new session"],
        ),
        (
            SpotlightActionKind::ReloadWorkspace,
            "Tải lại workspace".to_string(),
            "Đồng bộ lại phiên, dự án và nhãn".to_string(),
            &["reload", "refresh"],
        ),
        (
            SpotlightActionKind::ToggleSidebar,
            if sidebar_collapsed {
                "Hiện thanh bên".to_string()
            } else {
                "Ẩn thanh bên".to_string()
            },
            "Ẩn/Hiện thanh bên (Cmd+B)".to_string(),
            &["ẩn/hiện thanh bên", "sidebar"],
        ),
        (
            SpotlightActionKind::ToggleKeepAwake,
            if keep_awake {
                "Tắt Giữ thức".to_string()
            } else {
                "Bật Giữ thức".to_string()
            },
            if keep_awake {
                "Đang bật · Ngăn macOS ngủ khi agent chạy".to_string()
            } else {
                "Đang tắt · Cho phép macOS ngủ".to_string()
            },
            &["bật/tắt giữ thức", "keep awake"],
        ),
        (
            SpotlightActionKind::ToggleGlobalAutoApprove,
            if global_auto_approve {
                "Tắt Tự duyệt toàn cục".to_string()
            } else {
                "Bật Tự duyệt toàn cục".to_string()
            },
            if global_auto_approve {
                "Đang bật · Tự duyệt tool toàn cục".to_string()
            } else {
                "Đang tắt · Cần duyệt thủ công".to_string()
            },
            &["bật/tắt tự duyệt toàn cục", "auto approve"],
        ),
        (
            SpotlightActionKind::OpenRemoteAccess,
            "Truy cập từ xa · QR & Server".to_string(),
            "Quét mã QR, bật ngrok tunnel, chỉnh PIN/Port/Hooks".to_string(),
            &[
                "qr", "ngrok", "tunnel", "pin", "port", "hooks", "server", "remote",
            ],
        ),
        (
            SpotlightActionKind::OpenShortcuts,
            "Keyboard Shortcuts & Customize".to_string(),
            "View keyboard shortcuts and customize Desktop keybindings".to_string(),
            &["shortcuts", "phim tat", "hotkeys", "keybindings", "split"],
        ),
        (
            SpotlightActionKind::OpenProjectManager,
            "Quản lý Dự án & Editors".to_string(),
            "Import, tạo mới, clone Git, dọn dự án và chọn editor mặc định".to_string(),
            &["project", "du an", "import", "clone", "editor", "tao moi"],
        ),
        (
            SpotlightActionKind::CleanIdleProjects,
            "Dọn dự án nhàn rỗi".to_string(),
            "Ẩn các dự án không còn phiên hoặc workflow đang chạy".to_string(),
            &["clean", "idle", "don du an", "nhan roi", "hide"],
        ),
        (
            SpotlightActionKind::OpenActiveProjectInEditor,
            "Mở dự án hiện tại trong Editor".to_string(),
            "Mở thư mục workspace của phiên đang chọn bằng editor mặc định".to_string(),
            &["open editor", "mo editor", "vscode", "cursor", "zed"],
        ),
        (
            SpotlightActionKind::OpenActiveProjectInFinder,
            "Mở dự án hiện tại trong Finder".to_string(),
            "Hiển thị thư mục workspace của phiên đang chọn trên macOS Finder".to_string(),
            &["finder", "open folder", "mo thu muc", "reveal"],
        ),
        (
            SpotlightActionKind::OpenFeatures,
            "Mở Features (Chia task & điều phối)".to_string(),
            "Phân tích yêu cầu thành task, xác nhận và chạy nhiều agent theo thứ tự".to_string(),
            &[
                "features",
                "feature",
                "tasks",
                "plan",
                "tinh nang",
                "chia task",
                "ke hoach",
            ],
        ),
        (
            SpotlightActionKind::NewFeature,
            "Tạo Feature mới".to_string(),
            "Mở biểu mẫu tạo Feature và để AI phân tích chia task".to_string(),
            &[
                "tao feature",
                "new feature",
                "create feature",
                "chia task",
                "tinh nang moi",
                "plan feature",
            ],
        ),
        (
            SpotlightActionKind::OpenPullRequests,
            "Mở danh sách GitHub & GitLab PR / MR".to_string(),
            "Xem, review, duyệt, merge và cherry-pick các PR / MR đang theo dõi".to_string(),
            &[
                "pr",
                "mr",
                "pull request",
                "merge request",
                "github",
                "gitlab",
            ],
        ),
        (
            SpotlightActionKind::OpenGitAccounts,
            "Quản lý tài khoản GitHub / GitLab & Repo".to_string(),
            "Kết nối PAT nhiều tài khoản và chọn repo theo dõi PR / MR".to_string(),
            &[
                "git account",
                "pat",
                "token",
                "watched repo",
                "github",
                "gitlab",
            ],
        ),
        (
            SpotlightActionKind::RefreshPullRequests,
            "Làm mới danh sách PR / MR".to_string(),
            "Tải lại danh sách PR / MR mới nhất từ GitHub & GitLab".to_string(),
            &["refresh pr", "reload pr", "lam moi pr", "git"],
        ),
        (
            SpotlightActionKind::OpenExtensionsSubagents,
            "Mở Extensions: Custom Subagents".to_string(),
            "Quản lý @handle subagents và đồng bộ OpenCode / Codex / Antigravity".to_string(),
            &["extension", "subagent", "custom agent", "mo subagent"],
        ),
        (
            SpotlightActionKind::OpenExtensionsSkills,
            "Mở Extensions: Skills & Model Bindings".to_string(),
            "Tạo, sửa, nhân bản SKILL.md và gắn model binding mặc định".to_string(),
            &["extension", "skill", "model binding", "symlink"],
        ),
        (
            SpotlightActionKind::OpenExtensionsMcp,
            "Mở Extensions: MCP Servers".to_string(),
            "Cấu hình, nhập JSON, đồng bộ và kiểm tra kết nối MCP stdio/http".to_string(),
            &["extension", "mcp", "server", "probe", "tool"],
        ),
        (
            SpotlightActionKind::OpenExtensionsScripts,
            "Mở Extensions: Scripts (0-token)".to_string(),
            "Quản lý, lọc theo project, tạo/sửa/xoá và chạy thử script nội bộ".to_string(),
            &["extension", "script", "shell", "quan ly script"],
        ),
        (
            SpotlightActionKind::RescanExtensions,
            "Quét lại Extensions & Skills".to_string(),
            "Quét lại toàn bộ skills, subagents và MCP server bên ngoài".to_string(),
            &["rescan", "quet lai", "extension", "skill", "mcp"],
        ),
        (
            SpotlightActionKind::ToggleVoiceMode,
            "Bật/tắt chế độ Voice".to_string(),
            "Bật hoặc tắt tự động đọc thông báo và nút đọc tin nhắn".to_string(),
            &["voice", "giong noi", "doc", "tts", "bat tat voice"],
        ),
        (
            SpotlightActionKind::ToggleVoiceListening,
            "Voice: Start / Stop Listening".to_string(),
            "Toggle native microphone listening for dictation and voice commands".to_string(),
            &["voice", "mic", "listen", "listening", "stt", "dictate"],
        ),
        (
            SpotlightActionKind::OpenVoiceSettings,
            "Cài đặt Voice".to_string(),
            "Chọn giọng macOS say, tốc độ đọc, ngôn ngữ và phạm vi thông báo".to_string(),
            &["voice settings", "cai dat voice", "giong doc", "tts", "say"],
        ),
        (
            SpotlightActionKind::OpenScripts,
            "Scripts (0-token)".to_string(),
            "Quản lý và chạy nhanh shell script (git push, build, lint...) không tốn token"
                .to_string(),
            &["scripts", "script", "run script", "push", "shell", "sh"],
        ),
        (
            SpotlightActionKind::StopVoiceSpeaking,
            "Dừng đọc Voice".to_string(),
            "Ngắt ngay câu đang đọc và xóa hàng đợi đọc hiện tại".to_string(),
            &["stop voice", "dung doc", "tat tieng", "im lang"],
        ),
        (
            SpotlightActionKind::ReplayVoiceAnnouncement,
            "Đọc lại thông báo Voice gần nhất".to_string(),
            "Phát lại thông báo hoặc tin nhắn vừa đọc gần nhất".to_string(),
            &["replay voice", "doc lai", "nhac lai"],
        ),
    ]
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

/// Returns `true` when a runtime subagent is currently running or awaiting permission.
pub(crate) fn is_subagent_info_active(sub: &SubagentInfo) -> bool {
    sub.has_pending_permission
        || matches!(
            sub.status,
            SessionStatus::Running | SessionStatus::WaitingPermission
        )
}

/// Normalizes a subagent ID for case-insensitive deduplication and lookup.
pub(crate) fn normalize_subagent_id(id: &str) -> String {
    id.trim().to_ascii_lowercase()
}

/// Returns `true` for Antigravity tool calls that launch runtime subagents
/// (`invoke_subagent` or `swarm(action="add")`).
pub(crate) fn matches_subagent_launch_tool(tool_name: &str, tool_args: &str) -> bool {
    let trimmed = tool_name.trim();
    if trimmed.eq_ignore_ascii_case("invoke_subagent") {
        return true;
    }
    if !trimmed.eq_ignore_ascii_case("swarm") {
        return false;
    }
    let parsed_args = serde_json::from_str::<serde_json::Value>(tool_args.trim()).ok();
    agent_desk_core::antigravity::is_subagent_launch_tool_call(trimmed, parsed_args.as_ref())
}

/// Returns `true` iff a message is purely a synthetic subagent launch step
/// whose placeholder bubble should be replaced by `ChatRow::SubagentGroup`.
pub fn is_subagent_launch_only_message(msg: &ChatMessage) -> bool {
    !msg.is_branch_context
        && !msg.spawned_subagents.is_empty()
        && is_tool_only_message(msg)
        && matches_subagent_launch_tool(&msg.tool_name, &msg.tool_args)
}

/// Returns `true` iff a message has inline spawned subagents and its redundant
/// subagent tool JSON block should be hidden on the message bubble.
pub fn should_hide_redundant_subagent_tool_block(msg: &ChatMessage) -> bool {
    !msg.is_branch_context
        && !msg.spawned_subagents.is_empty()
        && matches_subagent_launch_tool(&msg.tool_name, &msg.tool_args)
}

/// Flattens visible chat messages and interleaves runtime subagents chronologically
/// using the shared §5.3 algorithm (reused by `WorkspaceState::build_chat_rows`
/// and secondary split panes).
pub fn build_chat_rows_with_subagents(
    visible: &[ChatMessage],
    hidden_older: usize,
    all_session_messages: &[ChatMessage],
    session_subagents: &[SubagentInfo],
    has_branch_origin: bool,
    active_streaming_turn: Option<&StreamingTurn>,
    is_subagent_view: bool,
) -> Vec<ChatRow> {
    let has_streaming = active_streaming_turn.is_some();
    let mut live_by_id: HashMap<String, &SubagentInfo> = HashMap::new();
    let mut anchored_by_step: BTreeMap<i64, Vec<&SubagentInfo>> = BTreeMap::new();
    let mut rendered_ids: HashSet<String> = HashSet::new();
    let mut first_visible_step: Option<i64> = None;
    let mut last_visible_step: Option<i64> = None;

    if !is_subagent_view {
        for sub in session_subagents {
            let norm = normalize_subagent_id(&sub.id);
            if norm.is_empty() {
                continue;
            }
            live_by_id.entry(norm).or_insert(sub);
            if let Some(step) = sub.parent_step_index {
                anchored_by_step.entry(step).or_default().push(sub);
            }
        }
        for bucket in anchored_by_step.values_mut() {
            bucket.sort_by(|a, b| {
                a.spawn_order
                    .cmp(&b.spawn_order)
                    .then_with(|| normalize_subagent_id(&a.id).cmp(&normalize_subagent_id(&b.id)))
            });
        }
        for msg in visible.iter().filter(|m| !m.is_branch_context) {
            first_visible_step =
                Some(first_visible_step.map_or(msg.step_index, |cur| cur.min(msg.step_index)));
            last_visible_step =
                Some(last_visible_step.map_or(msg.step_index, |cur| cur.max(msg.step_index)));
        }
    }

    let has_any_branch_context =
        has_branch_origin && visible.iter().any(|msg| msg.is_branch_context);
    let mut saw_branch_context = false;
    let mut branch_divider_inserted = false;
    let mut pending_tools: Vec<usize> = Vec::new();

    let mut rows = Vec::with_capacity(
        visible
            .len()
            .saturating_add(usize::from(hidden_older > 0))
            .saturating_add(usize::from(has_branch_origin))
            .saturating_add(usize::from(has_streaming)),
    );
    if hidden_older > 0 {
        rows.push(ChatRow::LoadMore { hidden_older });
    }

    let flush_tools = |rows: &mut Vec<ChatRow>, pending: &mut Vec<usize>| {
        if !pending.is_empty() {
            rows.push(ChatRow::ToolGroup {
                message_indices: std::mem::take(pending),
            });
        }
    };

    if has_branch_origin && !visible.is_empty() && !has_any_branch_context && hidden_older == 0 {
        rows.push(ChatRow::BranchDivider);
        branch_divider_inserted = true;
    }

    for (offset, msg) in visible.iter().enumerate() {
        let is_context = msg.is_branch_context;
        if has_branch_origin && saw_branch_context && !is_context && !branch_divider_inserted {
            flush_tools(&mut rows, &mut pending_tools);
            rows.push(ChatRow::BranchDivider);
            branch_divider_inserted = true;
        }
        if is_context {
            saw_branch_context = true;
        }

        if !is_subagent_view
            && !is_context
            && let Some(first_step) = first_visible_step
            && first_step < msg.step_index
        {
            for (_, bucket) in anchored_by_step.range(first_step..msg.step_index) {
                let mut entries = Vec::new();
                for sub in bucket {
                    let norm = normalize_subagent_id(&sub.id);
                    if norm.is_empty() || !rendered_ids.insert(norm) {
                        continue;
                    }
                    entries.push(InlineSubagentEntry {
                        id: sub.id.clone(),
                        fallback_name: sub.name.clone(),
                        fallback_role: sub.role.clone(),
                    });
                }
                if !entries.is_empty() {
                    flush_tools(&mut rows, &mut pending_tools);
                    rows.push(ChatRow::SubagentGroup { entries });
                }
            }
        }

        let abs_index = hidden_older.saturating_add(offset);
        if let Some(turn) = active_streaming_turn
            && is_in_progress_streaming_assistant_message(all_session_messages, abs_index, turn)
        {
            continue;
        }

        if !is_subagent_view && !is_context {
            let mut step_entries = Vec::new();
            let mut step_seen: HashSet<String> = HashSet::new();

            for spawn_ref in &msg.spawned_subagents {
                let norm = normalize_subagent_id(&spawn_ref.id);
                if norm.is_empty()
                    || rendered_ids.contains(&norm)
                    || !step_seen.insert(norm.clone())
                {
                    continue;
                }
                let id = live_by_id
                    .get(&norm)
                    .map_or_else(|| spawn_ref.id.clone(), |live| live.id.clone());
                step_entries.push(InlineSubagentEntry {
                    id,
                    fallback_name: spawn_ref.name.clone(),
                    fallback_role: spawn_ref.role.clone(),
                });
            }
            if let Some(bucket) = anchored_by_step.get(&msg.step_index) {
                for sub in bucket {
                    let norm = normalize_subagent_id(&sub.id);
                    if norm.is_empty() || rendered_ids.contains(&norm) || !step_seen.insert(norm) {
                        continue;
                    }
                    step_entries.push(InlineSubagentEntry {
                        id: sub.id.clone(),
                        fallback_name: sub.name.clone(),
                        fallback_role: sub.role.clone(),
                    });
                }
            }

            if !step_entries.is_empty() {
                if is_subagent_launch_only_message(msg) {
                    flush_tools(&mut rows, &mut pending_tools);
                } else if is_tool_only_message(msg) {
                    pending_tools.push(abs_index);
                    flush_tools(&mut rows, &mut pending_tools);
                } else {
                    flush_tools(&mut rows, &mut pending_tools);
                    rows.push(ChatRow::Message {
                        message_index: abs_index,
                    });
                }
                rows.push(ChatRow::SubagentGroup {
                    entries: step_entries,
                });
                rendered_ids.extend(step_seen);
                continue;
            }
        }

        if is_tool_only_message(msg) {
            pending_tools.push(abs_index);
        } else {
            flush_tools(&mut rows, &mut pending_tools);
            rows.push(ChatRow::Message {
                message_index: abs_index,
            });
        }
    }

    flush_tools(&mut rows, &mut pending_tools);
    if has_branch_origin && saw_branch_context && !branch_divider_inserted {
        rows.push(ChatRow::BranchDivider);
    }

    if !is_subagent_view {
        if let Some(last_step) = last_visible_step {
            for (_, bucket) in anchored_by_step.range((
                std::ops::Bound::Excluded(last_step),
                std::ops::Bound::Unbounded,
            )) {
                let mut entries = Vec::new();
                for sub in bucket {
                    let norm = normalize_subagent_id(&sub.id);
                    if norm.is_empty() || !rendered_ids.insert(norm) {
                        continue;
                    }
                    entries.push(InlineSubagentEntry {
                        id: sub.id.clone(),
                        fallback_name: sub.name.clone(),
                        fallback_role: sub.role.clone(),
                    });
                }
                if !entries.is_empty() {
                    rows.push(ChatRow::SubagentGroup { entries });
                }
            }
        }

        let mut fallback_ids = Vec::new();
        for sub in session_subagents {
            let norm = normalize_subagent_id(&sub.id);
            if norm.is_empty() || rendered_ids.contains(&norm) {
                continue;
            }
            if is_subagent_info_active(sub)
                || sub.parent_step_index.is_none()
                || first_visible_step.is_none()
            {
                rendered_ids.insert(norm);
                fallback_ids.push(sub.id.clone());
            }
        }
        if !fallback_ids.is_empty() {
            rows.push(ChatRow::SubagentsFallback {
                subagent_ids: fallback_ids,
            });
        }
    }

    if has_streaming {
        rows.push(ChatRow::StreamingTurn);
    }
    rows
}

/// Ordered display slot for a secondary split pane's visible message slice,
/// reusing [`build_chat_rows_with_subagents`] so interleaving and fallback
/// deduplication stay identical to the primary chat timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecondaryPaneChatSlot {
    Message { message_index: usize },
    SubagentGroup { entries: Vec<InlineSubagentEntry> },
    SubagentsFallback { subagent_ids: Vec<String> },
}

/// Flattens a secondary split pane's `visible_msgs` slice and `subagents` into
/// chronological message/subagent slots using [`build_chat_rows_with_subagents`].
/// Pure subagent launch-only messages are suppressed, while consecutive tool
/// steps remain expanded in order as individual `Message` slots.
pub fn build_secondary_pane_subagent_slots(
    visible_msgs: &[ChatMessage],
    subagents: &[SubagentInfo],
) -> Vec<SecondaryPaneChatSlot> {
    let rows = build_chat_rows_with_subagents(
        visible_msgs,
        0,
        visible_msgs,
        subagents,
        false,
        None,
        false,
    );
    let mut slots = Vec::with_capacity(rows.len());
    for row in rows {
        match row {
            ChatRow::Message { message_index } => {
                slots.push(SecondaryPaneChatSlot::Message { message_index });
            }
            ChatRow::ToolGroup { message_indices } => {
                for message_index in message_indices {
                    slots.push(SecondaryPaneChatSlot::Message { message_index });
                }
            }
            ChatRow::SubagentGroup { entries } => {
                slots.push(SecondaryPaneChatSlot::SubagentGroup { entries });
            }
            ChatRow::SubagentsFallback { subagent_ids } => {
                slots.push(SecondaryPaneChatSlot::SubagentsFallback { subagent_ids });
            }
            ChatRow::LoadMore { .. }
            | ChatRow::BranchDivider
            | ChatRow::StreamingTurn
            | ChatRow::InlineScriptRun { .. } => {}
        }
    }
    slots
}

/// Returns `true` when `content` is synthesized tool-step placeholder text
/// (e.g. `"Running command: ..."`, `"Tool: ..."`, `"<tool_name>: ..."`) rather
/// than standalone assistant prose.
pub fn is_synthesized_tool_content(tool_name: &str, content: &str) -> bool {
    let tool = tool_name.trim();
    let text = content.trim();
    if tool.is_empty() || text.is_empty() {
        return false;
    }
    text.starts_with("Running command:")
        || text.starts_with("Tool:")
        || text.starts_with("Chạy lệnh:")
        || text.starts_with("Công cụ:")
        || text.starts_with(&format!("{tool}:"))
}

/// Returns `true` for pure tool-step messages that collapse into `ChatRow::ToolGroup`
/// (matching Go `isToolOnlyStep`).
pub fn is_tool_only_message(msg: &ChatMessage) -> bool {
    let role = msg.role.trim();
    if role.eq_ignore_ascii_case("tool") {
        return true;
    }
    if !role.eq_ignore_ascii_case("assistant") {
        return false;
    }
    if !msg.attachments.is_empty() || !msg.thinking.trim().is_empty() {
        return false;
    }
    let text = msg.content.trim();
    if text.is_empty() {
        return true;
    }
    is_synthesized_tool_content(&msg.tool_name, text)
}

/// Aggregates up to 4 `(tool_name_or_thinking, count)` badges in first-seen order
/// for a collapsible `ToolGroup` header.
pub fn tool_group_summary_badges(
    messages: &[ChatMessage],
    indices: &[usize],
) -> Vec<(String, usize)> {
    let mut badges: Vec<(String, usize)> = Vec::new();
    for &idx in indices {
        let Some(msg) = messages.get(idx) else {
            continue;
        };
        let label = {
            let trimmed = msg.tool_name.trim();
            if trimmed.is_empty() {
                "thinking"
            } else {
                trimmed
            }
        };
        if let Some((_, count)) = badges.iter_mut().find(|(name, _)| name == label) {
            *count = count.saturating_add(1);
        } else if badges.len() < 4 {
            badges.push((label.to_string(), 1));
        }
    }
    badges
}

/// Computes the `ListState::splice` range and replacement count when prepending older chat rows.
pub fn chat_load_more_splice(old_len: usize, new_len: usize) -> Option<(Range<usize>, usize)> {
    if old_len == 0 || new_len <= old_len {
        return None;
    }
    let added = new_len - old_len;
    Some((0..1, added.saturating_add(1)))
}

/// Formats a millisecond epoch timestamp relative to `now_ms` in concise English units.
pub fn format_relative_time(timestamp_ms: i64, now_ms: i64) -> String {
    if timestamp_ms <= 0 {
        return String::new();
    }
    // Future timestamps clamp to 0 so clock skew renders as "Just now".
    let diff_ms = now_ms.saturating_sub(timestamp_ms).max(0);
    if diff_ms < 60_000 {
        "Just now".to_string()
    } else if diff_ms < 3_600_000 {
        format!("{}m", diff_ms / 60_000)
    } else if diff_ms < 86_400_000 {
        format!("{}h", diff_ms / 3_600_000)
    } else {
        format!("{}d", diff_ms / 86_400_000)
    }
}

struct InboxThread<'a> {
    root: &'a Session,
    children: Vec<&'a Session>,
    latest_pinned_at: Option<i64>,
    latest_updated_at: i64,
}

fn flatten_inbox_threads<'a>(threads: Vec<InboxThread<'a>>) -> Vec<&'a Session> {
    let mut out = Vec::new();
    for thread in threads {
        out.push(thread.root);
        out.extend(thread.children);
    }
    out
}

fn session_matches_selected_group(
    session: &Session,
    gid: &str,
    session_by_id: &HashMap<&str, &Session>,
) -> bool {
    let pid = session.parent_session_id.trim();
    if pid.is_empty() || pid == session.id {
        return session.group_id.trim() == gid;
    }
    let mut cur = pid;
    let mut steps = 0usize;
    while let Some(&parent) = session_by_id.get(cur) {
        let next_pid = parent.parent_session_id.trim();
        if next_pid.is_empty() || next_pid == parent.id || steps >= 8 {
            return parent.group_id.trim() == gid;
        }
        cur = next_pid;
        steps = steps.saturating_add(1);
    }
    false
}

fn resolve_group_project_name(
    state: &WorkspaceState,
    group: &SessionGroup,
    project_by_id: &HashMap<&str, &Project>,
) -> String {
    if let Some(proj) = project_by_id.get(group.project_id.trim()) {
        let name = proj.name.trim();
        if !name.is_empty() {
            return name.to_string();
        }
        if !proj.path.trim().is_empty() {
            return project_name_from_path(&proj.path);
        }
    }
    if let Some(suffix) = group.project_id.trim().strip_prefix("inferred:") {
        let suffix_key = normalize_project_key(suffix);
        if let Some(sess) = state.snapshot.sessions.iter().find(|sess| {
            !sess.project_name.trim().is_empty()
                && normalize_project_key(&sess.project_name) == suffix_key
        }) {
            return sess.project_name.trim().to_string();
        }
        return suffix.trim().to_string();
    }
    state
        .snapshot
        .sessions
        .iter()
        .find(|sess| {
            sess.group_id.trim() == group.id.trim() && !sess.project_name.trim().is_empty()
        })
        .map(|sess| sess.project_name.trim().to_string())
        .unwrap_or_default()
}

pub(crate) fn normalize_project_key(name: &str) -> String {
    name.trim().to_lowercase()
}

fn is_status_active(status: SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Running | SessionStatus::WaitingPermission
    )
}

/// Returns `true` when a session with `effective_status` finished recently enough to appear
/// under the "Recently finished" nav filter. Only `Idle` sessions qualify — an in-flight turn
/// or pending permission promotes the effective status to Running/WaitingPermission, which
/// keeps the two lists mutually exclusive. `last_completed_at_ms` may be up to
/// `RECENTLY_FINISHED_CLOCK_SKEW_MS` in the future (clock skew between writers).
pub fn is_recently_finished_session(
    effective_status: SessionStatus,
    last_completed_at_ms: Option<i64>,
    now_ms: i64,
) -> bool {
    if effective_status != SessionStatus::Idle {
        return false;
    }
    let Some(completed_at) = last_completed_at_ms else {
        return false;
    };
    completed_at <= now_ms.saturating_add(RECENTLY_FINISHED_CLOCK_SKEW_MS)
        && now_ms.saturating_sub(completed_at) < RECENTLY_FINISHED_WINDOW_MS
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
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

pub(crate) fn project_name_from_path(path: &str) -> String {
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

fn sort_session_groups(groups: &mut [&SessionGroup]) {
    groups.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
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
        s1.lifecycle_state = Some(SessionLifecycleState::Active);
        s1.label_ids = vec!["l1".into(), "l2".into()];

        let mut s2 = make_session("s2");
        s2.project_name = "Alpha".into();
        s2.lifecycle_state = Some(SessionLifecycleState::OnHold);
        s2.label_ids = vec!["l1".into()];

        let mut s3 = make_session("s3");
        s3.project_name = "Gamma".into();
        s3.lifecycle_state = Some(SessionLifecycleState::Complete);
        s3.label_ids = vec!["l2".into()];

        let mut s4 = make_session("s4");
        s4.project_name = "   ".into();
        s4.lifecycle_state = Some(SessionLifecycleState::Dropped);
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
        s1.lifecycle_state = Some(SessionLifecycleState::OnHold);
        s1.label_ids = vec!["lbl-a".into()];
        s1.status = SessionStatus::Running;

        let mut s2 = make_session("s2");
        s2.project_name = "p2".into();
        s2.lifecycle_state = Some(SessionLifecycleState::Complete);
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
        assert_eq!(format_relative_time(now + 5_000, now), "Just now");
        assert_eq!(format_relative_time(now - 45_000, now), "Just now");
        assert_eq!(format_relative_time(now - 5 * 60_000, now), "5m");
        assert_eq!(format_relative_time(now - 2 * 3_600_000, now), "2h");
        assert_eq!(format_relative_time(now - 3 * 86_400_000, now), "3d");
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
                    title: "Pinned",
                    count: 1,
                    is_first: true,
                },
                InboxRow::Session {
                    section_prefix: "pin",
                    session_index: 1,
                    is_child: false,
                    child_count: 0,
                    children_collapsed: false,
                },
                InboxRow::SectionHeader {
                    title: "Active",
                    count: 1,
                    is_first: false,
                },
                InboxRow::Session {
                    section_prefix: "act",
                    session_index: 2,
                    is_child: false,
                    child_count: 0,
                    children_collapsed: false,
                },
                InboxRow::SectionHeader {
                    title: "Recent",
                    count: 1,
                    is_first: false,
                },
                InboxRow::Session {
                    section_prefix: "rec",
                    session_index: 0,
                    is_child: false,
                    child_count: 0,
                    children_collapsed: false,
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

        // OpenCode is supported, while multi-agent and missing workspace path lock Composer.
        state.select_session("s-opencode".into());
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);

        state.select_session("s-multi".into());
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);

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
                attachments: Vec::new(),
                baseline_user_count: None,
                ..StreamingTurn::default()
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
            ComposerEligibility::QueueWhileBusy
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
                questions: Vec::new(),
                parent_session_id: None,
                subagent_name: None,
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
                ..NewSessionDraft::default()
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
    fn selectable_draft_projects_and_set_draft_project_behave_safely() {
        let mut s_alpha = make_session("s-alpha");
        s_alpha.project_name = "alpha".into();
        s_alpha.workspace_path = "/tmp/alpha".into();

        let mut s_zeta = make_session("s-zeta");
        s_zeta.project_name = "Zeta".into();
        s_zeta.workspace_path = "/tmp/zeta".into();

        let mut s_empty = make_session("s-empty");
        s_empty.project_name = "Empty".into();
        s_empty.workspace_path = "   ".into();

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![
                Project {
                    id: "p-beta".into(),
                    name: "Beta".into(),
                    path: "/tmp/beta".into(),
                    ..Project::default()
                },
                Project {
                    id: "p-alpha".into(),
                    name: "Alpha".into(),
                    path: "/tmp/alpha".into(),
                    ..Project::default()
                },
            ],
            sessions: vec![s_alpha, s_zeta, s_empty],
            ..WorkspaceSnapshot::default()
        });

        let projects = state.selectable_draft_projects();
        assert_eq!(
            projects,
            vec![
                ("Alpha".to_string(), "/tmp/alpha".to_string()),
                ("Beta".to_string(), "/tmp/beta".to_string()),
                ("Zeta".to_string(), "/tmp/zeta".to_string()),
            ]
        );

        assert!(!state.set_draft_project("Beta".into(), "/tmp/beta".into()));

        assert!(state.begin_new_session_draft().is_ok());
        if let Some(d) = state.new_session_draft.as_mut() {
            d.group_id = Some("g-1".into());
            d.group_name = Some("Group 1".into());
        }
        assert!(!state.set_draft_project("Beta".into(), "   ".into()));
        assert!(state.set_draft_project("Beta".into(), "/tmp/beta".into()));
        let draft = state.new_session_draft.as_ref().expect("draft");
        assert_eq!(draft.project_name, "Beta");
        assert_eq!(draft.workspace_path, "/tmp/beta");
        assert_eq!(draft.group_id, None);
        assert_eq!(draft.group_name, None);

        // Guard rejects edits on submitting / sub-session / branch drafts.
        state.new_session_draft.as_mut().expect("draft").submitting = true;
        assert!(!state.set_draft_project("Zeta".into(), "/tmp/zeta".into()));
        state.new_session_draft.as_mut().expect("draft").submitting = false;
        state
            .new_session_draft
            .as_mut()
            .expect("draft")
            .parent_session_id = Some("parent-1".into());
        assert!(!state.set_draft_project("Zeta".into(), "/tmp/zeta".into()));
        let draft = state.new_session_draft.as_mut().expect("draft");
        draft.parent_session_id = None;
        draft.branch_source = Some(BranchDraftSource {
            session_id: "s-alpha".into(),
            session_title: "Alpha".into(),
            step_index: 1,
            preview_snippet: "hi".into(),
            snapshot_count: 1,
        });
        assert!(!state.set_draft_project("Zeta".into(), "/tmp/zeta".into()));
        assert_eq!(
            state
                .new_session_draft
                .as_ref()
                .expect("draft")
                .project_name,
            "Beta"
        );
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
                attachments: Vec::new(),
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
                dispatch_next_queued: None,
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
                tool: None,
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
                tool: None,
            },
            2150,
        );
        let _ = state.apply_acp_event(
            AcpEvent::Update {
                session_id: "s-live".into(),
                kind: AcpUpdateKind::AgentThoughtChunk,
                text: "Phân tích ".into(),
                tool: None,
            },
            2200,
        );
        let _ = state.apply_acp_event(
            AcpEvent::Update {
                session_id: "s-live".into(),
                kind: AcpUpdateKind::AgentThoughtChunk,
                text: "Cargo.toml".into(),
                tool: None,
            },
            2210,
        );
        let _ = state.apply_acp_event(
            AcpEvent::Update {
                session_id: "s-live".into(),
                kind: AcpUpdateKind::ToolActivity,
                text: "cargo check".into(),
                tool: None,
            },
            2250,
        );
        let _ = state.apply_acp_event(
            AcpEvent::Update {
                session_id: "s-live".into(),
                kind: AcpUpdateKind::OtherSummary,
                text: String::new(),
                tool: None,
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
            questions: Vec::new(),
            parent_session_id: None,
            subagent_name: None,
        };
        let perm_a = PendingPermissionInfo {
            id: "perm-a".into(),
            session_id: "s-live".into(),
            tool_name: "bash".into(),
            summary: "Run test A".into(),
            args_json: "{}".into(),
            created_at_ms: 2300,
            questions: Vec::new(),
            parent_session_id: None,
            subagent_name: None,
        };
        let perm_early = PendingPermissionInfo {
            id: "perm-z".into(),
            session_id: "s-live".into(),
            tool_name: "read".into(),
            summary: "Read file".into(),
            args_json: "{}".into(),
            created_at_ms: 2290,
            questions: Vec::new(),
            parent_session_id: None,
            subagent_name: None,
        };
        let perm_other = PendingPermissionInfo {
            id: "perm-other".into(),
            session_id: "s-old".into(),
            tool_name: "bash".into(),
            summary: "Other".into(),
            args_json: "{}".into(),
            created_at_ms: 2200,
            questions: Vec::new(),
            parent_session_id: None,
            subagent_name: None,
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
                dispatch_next_queued: None,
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
                attachments: Vec::new(),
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

        // 6b. TurnCompleted clears stale base_session_statuses + waiting_subagents_hints
        //     for non-synthetic snapshot sessions as well.
        let mut snap_sess = Session {
            id: "s-disk-running".into(),
            title: "Disk Session".into(),
            status: SessionStatus::Running,
            waiting_subagents: true,
            activity: "Working...".into(),
            updated_at_ms: 3000,
            ..Session::default()
        };
        snap_sess.agent_type = AgentType::Antigravity;
        let mut disk_state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![snap_sess],
            ..WorkspaceSnapshot::default()
        });
        disk_state
            .waiting_subagents_hints
            .insert("s-disk-running".into());
        disk_state.streaming_turns.insert(
            "s-disk-running".into(),
            StreamingTurn {
                user_prompt: "hi".into(),
                assistant_text: "done".into(),
                thinking_text: String::new(),
                activity: String::new(),
                started_at_ms: 3000,
                attachments: Vec::new(),
                baseline_user_count: Some(0),
                ..StreamingTurn::default()
            },
        );
        let _ = disk_state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s-disk-running".into(),
                cancelled: false,
                error: None,
            },
            3100,
        );
        let disk_after = disk_state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "s-disk-running")
            .unwrap();
        assert_eq!(
            disk_state.effective_session_status(disk_after),
            SessionStatus::Idle
        );
        assert!(!disk_after.waiting_subagents);
        assert!(disk_after.activity.is_empty());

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
                attachments: Vec::new(),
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
    fn local_completion_and_stop_guards_prevent_stale_running_after_reload_and_poll_external_running()
     {
        let mut s_disk = Session {
            id: "s-guard".into(),
            title: "Guarded Session".into(),
            agent_type: AgentType::Antigravity,
            workspace_path: "/tmp/repo".into(),
            status: SessionStatus::Running,
            waiting_subagents: true,
            activity: "Working...".into(),
            updated_at_ms: 4_900,
            ..Session::default()
        };
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s_disk.clone()],
            ..WorkspaceSnapshot::default()
        });

        // External Running session (no local streaming turn) triggers external-running poll.
        assert!(state.has_any_external_running_session_for_poll());

        // Start a local turn -> local turn does NOT trigger external-running poll.
        let _ = state.apply_acp_event(
            AcpEvent::TurnStarted {
                session_id: "s-guard".into(),
                prompt: "hello".into(),
                attachments: Vec::new(),
            },
            4_950,
        );
        assert!(!state.has_any_external_running_session_for_poll());

        // Complete normally at t = 5_000, then immediately reload stale disk snapshot (updated_at_ms = 4_900).
        let _ = state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s-guard".into(),
                cancelled: false,
                error: None,
            },
            5_000,
        );
        let stale_meta = WorkspaceSnapshotWithMeta {
            snapshot: WorkspaceSnapshot {
                sessions: vec![s_disk.clone()],
                ..WorkspaceSnapshot::default()
            },
            base_statuses: [("s-guard".into(), SessionStatus::Running)]
                .into_iter()
                .collect(),
            waiting_subagents_hints: ["s-guard".into()].into_iter().collect(),
        };
        state.replace_snapshot_with_meta(stale_meta, None, 5_010);
        let after_reload = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "s-guard")
            .unwrap();
        assert_eq!(
            state.effective_session_status(after_reload),
            SessionStatus::Idle
        );
        assert_eq!(after_reload.last_completed_at_ms, Some(5_000));
        assert!(!after_reload.waiting_subagents);
        assert!(after_reload.activity.is_empty());
        assert!(!state.has_any_external_running_session_for_poll());

        // A genuinely newer external turn (updated_at_ms = 6_000 > 5_000) shows Running and polls.
        s_disk.updated_at_ms = 6_000;
        let rerun_meta = WorkspaceSnapshotWithMeta {
            snapshot: WorkspaceSnapshot {
                sessions: vec![s_disk.clone()],
                ..WorkspaceSnapshot::default()
            },
            base_statuses: [("s-guard".into(), SessionStatus::Running)]
                .into_iter()
                .collect(),
            waiting_subagents_hints: HashSet::new(),
        };
        state.replace_snapshot_with_meta(rerun_meta, None, 6_010);
        let after_rerun = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "s-guard")
            .unwrap();
        assert_eq!(
            state.effective_session_status(after_rerun),
            SessionStatus::Running
        );
        assert!(state.has_any_external_running_session_for_poll());

        // Start a local turn and Stop it (cancelled: true) at t = 10_000.
        let _ = state.apply_acp_event(
            AcpEvent::TurnStarted {
                session_id: "s-guard".into(),
                prompt: "stop me".into(),
                attachments: Vec::new(),
            },
            9_900,
        );
        let _ = state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s-guard".into(),
                cancelled: true,
                error: None,
            },
            10_000,
        );
        s_disk.updated_at_ms = 9_950;
        let stale_after_stop = WorkspaceSnapshotWithMeta {
            snapshot: WorkspaceSnapshot {
                sessions: vec![s_disk.clone()],
                ..WorkspaceSnapshot::default()
            },
            base_statuses: [("s-guard".into(), SessionStatus::Running)]
                .into_iter()
                .collect(),
            waiting_subagents_hints: ["s-guard".into()].into_iter().collect(),
        };
        // Within 8s stop guard -> suppressed to Idle without setting last_completed_at_ms.
        state.replace_snapshot_with_meta(stale_after_stop.clone(), None, 11_000);
        let stopped_sess = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "s-guard")
            .unwrap();
        assert_eq!(
            state.effective_session_status(stopped_sess),
            SessionStatus::Idle
        );
        assert_eq!(stopped_sess.last_completed_at_ms, None);
        assert!(!state.has_any_external_running_session_for_poll());

        // After 8s stop guard expires -> if disk STILL reports Running, it surfaces and polls.
        state.replace_snapshot_with_meta(stale_after_stop, None, 19_000);
        let expired_sess = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "s-guard")
            .unwrap();
        assert_eq!(
            state.effective_session_status(expired_sess),
            SessionStatus::Running
        );
        assert!(state.has_any_external_running_session_for_poll());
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
                attachments: Vec::new(),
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
                questions: Vec::new(),
                parent_session_id: None,
                subagent_name: None,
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
            ..agent_desk_core::gitdiff::DiffFileSummary::default()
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
            ..agent_desk_core::gitdiff::SessionDiffSummary::default()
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
                DiffRow::GroupHeader {
                    group: agent_desk_core::gitdiff::DiffFileGroup::Unstaged,
                    count: 6,
                    collapsed: false,
                },
                DiffRow::FileHeader {
                    path: "src/hunked.rs".into(),
                },
                DiffRow::HunkHeader {
                    path: "src/hunked.rs".into(),
                    hunk_idx: 0,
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
    fn build_diff_rows_groups_staged_unstaged_and_untracked_and_supports_group_collapse() {
        use agent_desk_core::gitdiff::{DiffFileGroup, DiffFileStatus};

        let mut s1 = make_session("s1");
        s1.workspace_path = "/ws/alpha".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1],
            ..WorkspaceSnapshot::default()
        });

        let mut staged = make_diff_file("src/staged.rs", DiffFileStatus::Modified, true, false);
        staged.group = DiffFileGroup::Staged;
        let mut unstaged = make_diff_file("src/unstaged.rs", DiffFileStatus::Modified, true, false);
        unstaged.group = DiffFileGroup::Unstaged;
        let mut untracked = make_diff_file("src/new.rs", DiffFileStatus::Untracked, true, false);
        untracked.group = DiffFileGroup::Untracked;

        let summary_gen = state.begin_diff_summary_load("s1");
        assert!(state.apply_diff_summary_result(
            "s1",
            summary_gen,
            Ok(make_diff_summary(
                "s1",
                true,
                false,
                vec![untracked, unstaged, staged]
            ))
        ));

        // Canonical order: Staged -> Unstaged -> Untracked.
        assert_eq!(
            state.build_diff_rows(),
            vec![
                DiffRow::SummaryBar,
                DiffRow::GroupHeader {
                    group: DiffFileGroup::Staged,
                    count: 1,
                    collapsed: false,
                },
                DiffRow::FileHeader {
                    path: "src/staged.rs".into(),
                },
                DiffRow::GroupHeader {
                    group: DiffFileGroup::Unstaged,
                    count: 1,
                    collapsed: false,
                },
                DiffRow::FileHeader {
                    path: "src/unstaged.rs".into(),
                },
                DiffRow::GroupHeader {
                    group: DiffFileGroup::Untracked,
                    count: 1,
                    collapsed: false,
                },
                DiffRow::FileHeader {
                    path: "src/new.rs".into(),
                },
            ]
        );

        // Collapsing Unstaged hides only its files while preserving other groups.
        assert!(state.toggle_diff_group("s1", DiffFileGroup::Unstaged));
        assert_eq!(
            state.build_diff_rows(),
            vec![
                DiffRow::SummaryBar,
                DiffRow::GroupHeader {
                    group: DiffFileGroup::Staged,
                    count: 1,
                    collapsed: false,
                },
                DiffRow::FileHeader {
                    path: "src/staged.rs".into(),
                },
                DiffRow::GroupHeader {
                    group: DiffFileGroup::Unstaged,
                    count: 1,
                    collapsed: true,
                },
                DiffRow::GroupHeader {
                    group: DiffFileGroup::Untracked,
                    count: 1,
                    collapsed: false,
                },
                DiffRow::FileHeader {
                    path: "src/new.rs".into(),
                },
            ]
        );

        // Expanding Unstaged again restores its file header.
        assert!(!state.toggle_diff_group("s1", DiffFileGroup::Unstaged));
        assert!(state.build_diff_rows().contains(&DiffRow::FileHeader {
            path: "src/unstaged.rs".into(),
        }));
    }

    #[test]
    fn inline_review_comment_crud_updates_counts_and_survives_expansion_toggles_and_cache_invalidation()
     {
        use agent_desk_core::gitdiff::{DiffFileStatus, DiffLineType};

        let mut s1 = make_session("s1");
        s1.workspace_path = "/ws/alpha".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1],
            ..WorkspaceSnapshot::default()
        });

        let summary_gen = state.begin_diff_summary_load("s1");
        assert!(state.apply_diff_summary_result(
            "s1",
            summary_gen,
            Ok(make_diff_summary(
                "s1",
                true,
                false,
                vec![make_diff_file(
                    "src/lib.rs",
                    DiffFileStatus::Modified,
                    true,
                    false
                )]
            ))
        ));

        // Blank comments are rejected.
        assert_eq!(
            state.add_inline_review_comment("s1", "src/lib.rs", 10, DiffLineType::Add, "   "),
            None
        );
        assert_eq!(state.pending_review_comment_count("s1"), 0);

        let id1 = state
            .add_inline_review_comment("s1", "src/lib.rs", 10, DiffLineType::Add, "Check bounds")
            .expect("first comment added");
        let id2 = state
            .add_inline_review_comment("s1", "src/other.rs", 4, DiffLineType::Del, "Keep guard")
            .expect("second comment added");
        assert_ne!(id1, id2);
        assert_eq!(state.pending_review_comment_count("s1"), 2);
        assert_eq!(state.active_pending_review_comment_count(), 2);

        // Edit succeeds for valid body and fails for blank or unknown ID.
        assert!(!state.edit_inline_review_comment("s1", id1, "  "));
        assert!(!state.edit_inline_review_comment("s1", 999, "Nope"));
        assert!(state.edit_inline_review_comment("s1", id1, "Use saturating_add"));
        assert_eq!(
            state.inline_review_comments_for_file("s1", "src/lib.rs")[0]
                .comment
                .body,
            "Use saturating_add"
        );

        // Toggling file expansion and invalidating diff cache preserves comments.
        state.toggle_diff_file("s1", "src/lib.rs");
        state.toggle_diff_file("s1", "src/lib.rs");
        state.invalidate_session_diff("s1");
        assert_eq!(state.pending_review_comment_count("s1"), 2);

        // Prompt export includes both comments in order.
        let prompt_comments = state.inline_review_comments_for_prompt("s1");
        assert_eq!(prompt_comments.len(), 2);
        assert_eq!(prompt_comments[0].body, "Use saturating_add");
        assert_eq!(prompt_comments[1].body, "Keep guard");

        // Delete updates counts cleanly.
        assert!(!state.delete_inline_review_comment("s1", 999));
        assert!(state.delete_inline_review_comment("s1", id1));
        assert_eq!(state.pending_review_comment_count("s1"), 1);
        assert_eq!(state.clear_inline_review_comments("s1"), 1);
        assert_eq!(state.active_pending_review_comment_count(), 0);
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
            AcpConfig, AcpEvent, AcpStarter, AcpTransport, AgentModelInfo, AgentRuntime,
            RpcIncoming, parse_rpc_line,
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
                    pid: None,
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

            let (manager, rx) = AgentRuntime::new(AcpConfig {
                home_dir: None,
                binary_path: Some(PathBuf::from("/fake/agy")),
                app_data_dir: "antigravity".to_string(),
                disable_sandbox: false,
                agent_type: AgentType::Antigravity,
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
                    dispatch_next_queued: None,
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
                ComposerEligibility::QueueWhileBusy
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
                    dispatch_next_queued: None,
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
            let (mgr_spawn_fail, rx_spawn_fail) = AgentRuntime::new(AcpConfig {
                home_dir: None,
                binary_path: Some(PathBuf::from("/fake/agy")),
                app_data_dir: "antigravity".to_string(),
                disable_sandbox: false,
                agent_type: AgentType::Antigravity,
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
            let (mgr_rpc_err, rx_rpc_err) = AgentRuntime::new(AcpConfig {
                home_dir: None,
                binary_path: Some(PathBuf::from("/fake/agy")),
                app_data_dir: "antigravity".to_string(),
                disable_sandbox: false,
                agent_type: AgentType::Antigravity,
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

        #[test]
        fn e2e_acp_model_discovery_set_model_and_queue_auto_dispatch_then_pause_on_cancel() {
            let rpc_trace: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let rpc_trace_srv = Arc::clone(&rpc_trace);
            let (finish_turn1_tx, finish_turn1_rx) = mpsc::channel::<()>();
            let finish_turn1_rx = Arc::new(Mutex::new(finish_turn1_rx));

            let starter = ScriptedE2eStarter::new(move || {
                let rpc_trace_srv = Arc::clone(&rpc_trace_srv);
                let turn1_rx = Arc::clone(&finish_turn1_rx);
                Ok(Box::new(move |mut reader, mut writer| {
                    // 1. initialize
                    let Some(RpcIncoming::Request { id, method, .. }) = read_rpc_line(&mut reader)
                    else {
                        panic!("expected initialize request");
                    };
                    assert_eq!(method, "initialize");
                    rpc_trace_srv
                        .lock()
                        .expect("rpc_trace lock")
                        .push("initialize".to_string());
                    write_raw_line(
                        &mut writer,
                        &format!(
                            r#"{{"jsonrpc":"2.0","id":{id},"result":{{"protocolVersion":1}}}}"#
                        ),
                    );

                    // 2. session/new advertising 2 models with currentModelId = "model-a"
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
                    rpc_trace_srv
                        .lock()
                        .expect("rpc_trace lock")
                        .push("session/new".to_string());
                    write_raw_line(
                        &mut writer,
                        &format!(
                            r#"{{"jsonrpc":"2.0","id":{id},"result":{{"sessionId":"sess-e2e-queue-1","models":{{"currentModelId":"model-a","availableModels":[{{"modelId":"model-a","name":"Model A"}},{{"modelId":"model-b","name":"Model B"}}]}}}}}}"#
                        ),
                    );

                    // 3. session/set_model("model-b") MUST arrive BEFORE turn 1's session/prompt
                    let Some(RpcIncoming::Request { id, method, params }) =
                        read_rpc_line(&mut reader)
                    else {
                        panic!("expected session/set_model request before turn 1");
                    };
                    assert_eq!(method, "session/set_model");
                    let set1_params = params.to_string();
                    assert!(
                        set1_params.contains("sess-e2e-queue-1") && set1_params.contains("model-b"),
                        "unexpected turn 1 set_model params: {set1_params}"
                    );
                    rpc_trace_srv
                        .lock()
                        .expect("rpc_trace lock")
                        .push("session/set_model:model-b".to_string());
                    write_raw_line(
                        &mut writer,
                        &format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{}}}}"#),
                    );

                    // 4. Turn 1 session/prompt
                    let Some(RpcIncoming::Request {
                        id: prompt1_id,
                        method,
                        params,
                    }) = read_rpc_line(&mut reader)
                    else {
                        panic!("expected turn 1 session/prompt request");
                    };
                    assert_eq!(method, "session/prompt");
                    let prompt1_params = params.to_string();
                    assert!(
                        prompt1_params.contains("sess-e2e-queue-1")
                            && prompt1_params.contains("Lượt 1 khởi tạo"),
                        "unexpected turn 1 prompt params: {prompt1_params}"
                    );
                    rpc_trace_srv
                        .lock()
                        .expect("rpc_trace lock")
                        .push("session/prompt:turn1".to_string());

                    write_raw_line(
                        &mut writer,
                        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-e2e-queue-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Đang chạy lượt 1..."}}}}"#,
                    );

                    turn1_rx
                        .lock()
                        .expect("turn1_rx lock")
                        .recv_timeout(Duration::from_secs(5))
                        .expect("test should signal turn 1 completion");
                    write_raw_line(
                        &mut writer,
                        &format!(
                            r#"{{"jsonrpc":"2.0","id":{prompt1_id},"result":{{"stopReason":"end_turn"}}}}"#
                        ),
                    );

                    // 5. session/set_model("model-a") MUST arrive BEFORE turn 2's session/prompt
                    let Some(RpcIncoming::Request { id, method, params }) =
                        read_rpc_line(&mut reader)
                    else {
                        panic!("expected session/set_model request before turn 2");
                    };
                    assert_eq!(method, "session/set_model");
                    let set2_params = params.to_string();
                    assert!(
                        set2_params.contains("sess-e2e-queue-1") && set2_params.contains("model-a"),
                        "unexpected turn 2 set_model params: {set2_params}"
                    );
                    rpc_trace_srv
                        .lock()
                        .expect("rpc_trace lock")
                        .push("session/set_model:model-a".to_string());
                    write_raw_line(
                        &mut writer,
                        &format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{}}}}"#),
                    );

                    // 6. Turn 2 session/prompt -> streams chunk, then expects session/cancel
                    let Some(RpcIncoming::Request {
                        id: prompt2_id,
                        method,
                        params,
                    }) = read_rpc_line(&mut reader)
                    else {
                        panic!("expected turn 2 session/prompt request");
                    };
                    assert_eq!(method, "session/prompt");
                    let prompt2_params = params.to_string();
                    assert!(
                        prompt2_params.contains("sess-e2e-queue-1")
                            && prompt2_params.contains("Lượt 2 đổi model"),
                        "unexpected turn 2 prompt params: {prompt2_params}"
                    );
                    rpc_trace_srv
                        .lock()
                        .expect("rpc_trace lock")
                        .push("session/prompt:turn2".to_string());

                    write_raw_line(
                        &mut writer,
                        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-e2e-queue-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Đang chạy lượt 2..."}}}}"#,
                    );

                    let Some(RpcIncoming::Notification { method, params }) =
                        read_rpc_line(&mut reader)
                    else {
                        panic!("expected session/cancel notification for turn 2");
                    };
                    assert_eq!(method, "session/cancel");
                    assert!(
                        params.to_string().contains("sess-e2e-queue-1"),
                        "unexpected session/cancel params: {params}"
                    );
                    rpc_trace_srv
                        .lock()
                        .expect("rpc_trace lock")
                        .push("session/cancel".to_string());
                    write_raw_line(
                        &mut writer,
                        &format!(
                            r#"{{"jsonrpc":"2.0","id":{prompt2_id},"result":{{"stopReason":"cancelled"}}}}"#
                        ),
                    );

                    // Turn 3 must NEVER be dispatched after turn 2 cancellation.
                    if let Some(extra) = read_rpc_line(&mut reader) {
                        panic!("unexpected extra RPC after turn 2 cancel: {extra:?}");
                    }
                }))
            });

            let mut state = WorkspaceState::new(WorkspaceSnapshot {
                projects: vec![Project {
                    id: "p-alpha".into(),
                    name: "Alpha".into(),
                    path: "/tmp/alpha".into(),
                    ..Project::default()
                }],
                ..WorkspaceSnapshot::default()
            });

            // Phase 1: Start new session draft with draft_selected_model = Some("model-b").
            state.begin_new_session_draft().expect("draft should open");
            state.set_model_for_active(Some("model-b".to_string()));
            assert_eq!(state.draft_selected_model.as_deref(), Some("model-b"));
            assert_eq!(
                state.effective_model_for_active().as_deref(),
                Some("model-b")
            );
            state.mark_draft_submitting();

            let (manager, rx) = AgentRuntime::new(AcpConfig {
                home_dir: None,
                binary_path: Some(PathBuf::from("/fake/agy")),
                app_data_dir: "antigravity".to_string(),
                disable_sandbox: false,
                agent_type: AgentType::Antigravity,
                starter: starter.clone(),
            });

            let prompt1 = "Lượt 1 khởi tạo".to_string();
            manager
                .start_session_with_model(
                    "/tmp/alpha".to_string(),
                    prompt1,
                    state.draft_selected_model.clone(),
                )
                .expect("start_session_with_model dispatches cleanly");

            let deadline = Instant::now() + Duration::from_secs(5);
            let mut now_ms = 2_000_i64;

            // SessionCreated transfers draft_selected_model -> selected_model_by_session.
            let ev_created = recv_event(&rx, deadline);
            let sid = match &ev_created {
                AcpEvent::SessionCreated { session_id, .. } => {
                    assert_eq!(session_id, "sess-e2e-queue-1");
                    session_id.clone()
                }
                other => panic!("expected SessionCreated first, got {other:?}"),
            };
            let eff_created = state.apply_acp_event(ev_created, now_ms);
            assert!(eff_created.inbox_changed);
            assert!(eff_created.chat_reset);
            assert!(state.new_session_draft.is_none());
            assert!(state.draft_selected_model.is_none());
            assert_eq!(state.selected_session_id.as_deref(), Some(sid.as_str()));
            assert_eq!(
                state
                    .selected_model_by_session
                    .get(&sid)
                    .map(String::as_str),
                Some("model-b")
            );
            assert_eq!(
                state.composer_eligibility(),
                ComposerEligibility::QueueWhileBusy
            );

            // ModelsDiscovered populates available_models WITHOUT clobbering "model-b".
            now_ms += 50;
            let ev_models = recv_event(&rx, deadline);
            assert!(
                matches!(
                    &ev_models,
                    AcpEvent::ModelsDiscovered {
                        session_id: Some(ev_sid),
                        current_model_id: Some(cur),
                        ..
                    } if ev_sid == &sid && cur == "model-a"
                ),
                "expected ModelsDiscovered after SessionCreated, got {ev_models:?}"
            );
            let _ = state.apply_acp_event(ev_models, now_ms);
            assert_eq!(
                state.available_models,
                vec![
                    AgentModelInfo {
                        id: "model-a".to_string(),
                        name: "Model A".to_string(),
                        provider: String::new(),
                        is_default: true,
                    },
                    AgentModelInfo {
                        id: "model-b".to_string(),
                        name: "Model B".to_string(),
                        provider: String::new(),
                        is_default: false,
                    },
                ]
            );
            assert_eq!(state.default_model_id.as_deref(), Some("model-a"));
            assert_eq!(
                state
                    .selected_model_by_session
                    .get(&sid)
                    .map(String::as_str),
                Some("model-b")
            );
            assert_eq!(
                state.effective_model_for_active().as_deref(),
                Some("model-b")
            );
            assert_eq!(
                state.model_display_label(state.effective_model_for_active().as_deref()),
                "Model B"
            );

            // Wait for session-only ModelsDiscovered after set_model("model-b"), then turn 1 update.
            now_ms += 50;
            let ev_set_model = recv_event(&rx, deadline);
            assert!(
                matches!(
                    &ev_set_model,
                    AcpEvent::ModelsDiscovered {
                        agent_type: Some(AgentType::Antigravity),
                        session_id: Some(ev_sid),
                        models,
                        current_model_id: Some(cur),
                    } if ev_sid == &sid && models.is_empty() && cur == "model-b"
                ),
                "expected session-only ModelsDiscovered after set_model, got {ev_set_model:?}"
            );
            let _ = state.apply_acp_event(ev_set_model, now_ms);
            assert_eq!(state.default_model_id.as_deref(), Some("model-a"));

            let ev_u1 = recv_event(&rx, deadline);
            assert!(
                matches!(
                    &ev_u1,
                    AcpEvent::Update { session_id, text, .. }
                        if session_id == &sid && text == "Đang chạy lượt 1..."
                ),
                "expected turn 1 streaming update, got {ev_u1:?}"
            );
            let eff_u1 = state.apply_acp_event(ev_u1, now_ms);
            assert!(eff_u1.chat_tail_updated);
            assert_eq!(
                rpc_trace.lock().expect("rpc_trace lock").as_slice(),
                [
                    "initialize",
                    "session/new",
                    "session/set_model:model-b",
                    "session/prompt:turn1",
                ]
            );

            // Phase 2: While turn 1 is busy, enqueue turn 2 (model-a) and turn 3 (None).
            assert_eq!(
                state.composer_eligibility(),
                ComposerEligibility::QueueWhileBusy
            );
            let turn2 = state.enqueue_prompt(
                &sid,
                "Lượt 2 đổi model".to_string(),
                Some("model-a".to_string()),
            );
            let turn3 = state.enqueue_prompt(&sid, "Lượt 3 chờ gửi thủ công".to_string(), None);
            assert_eq!(state.queued_prompts_for_active(), vec![&turn2, &turn3]);

            // Phase 3: Complete turn 1 cleanly -> auto-dispatch turn 2 -> set_model("model-a") before prompt.
            finish_turn1_tx.send(()).expect("signal turn 1 completion");

            now_ms += 50;
            let ev_done1 = recv_event(&rx, deadline);
            assert!(
                matches!(
                    &ev_done1,
                    AcpEvent::TurnCompleted {
                        session_id,
                        cancelled: false,
                        error: None,
                    } if session_id == &sid
                ),
                "expected clean TurnCompleted for turn 1, got {ev_done1:?}"
            );
            let eff_done1 = state.apply_acp_event(ev_done1, now_ms);
            assert_eq!(
                eff_done1.dispatch_next_queued,
                Some((sid.clone(), turn2.clone()))
            );
            assert_eq!(state.queued_prompts_for_active(), vec![&turn3]);

            let (dispatch_sid, next_item) = eff_done1
                .dispatch_next_queued
                .expect("turn 2 should be popped for dispatch");
            manager
                .send_prompt_with_model(
                    dispatch_sid.clone(),
                    "/tmp/alpha".to_string(),
                    next_item.prompt.clone(),
                    next_item.model.clone(),
                )
                .expect("send_prompt_with_model dispatches turn 2");

            now_ms += 50;
            let ev_start2 = recv_event(&rx, deadline);
            assert!(
                matches!(
                    &ev_start2,
                    AcpEvent::TurnStarted {
                        session_id, prompt, ..
                    } if session_id == &sid && prompt == "Lượt 2 đổi model"
                ),
                "expected TurnStarted for turn 2, got {ev_start2:?}"
            );
            let eff_start2 = state.apply_acp_event(ev_start2, now_ms);
            assert!(eff_start2.inbox_changed);
            assert!(eff_start2.chat_reset);
            assert_eq!(
                state.composer_eligibility(),
                ComposerEligibility::QueueWhileBusy
            );

            now_ms += 50;
            let ev_set_model2 = recv_event(&rx, deadline);
            assert!(
                matches!(
                    &ev_set_model2,
                    AcpEvent::ModelsDiscovered {
                        agent_type: Some(AgentType::Antigravity),
                        session_id: Some(ev_sid),
                        models,
                        current_model_id: Some(cur),
                    } if ev_sid == &sid && models.is_empty() && cur == "model-a"
                ),
                "expected session-only ModelsDiscovered after turn 2 set_model, got {ev_set_model2:?}"
            );
            let _ = state.apply_acp_event(ev_set_model2, now_ms);

            let ev_u2 = recv_event(&rx, deadline);
            assert!(
                matches!(
                    &ev_u2,
                    AcpEvent::Update { session_id, text, .. }
                        if session_id == &sid && text == "Đang chạy lượt 2..."
                ),
                "expected turn 2 streaming update, got {ev_u2:?}"
            );
            let eff_u2 = state.apply_acp_event(ev_u2, now_ms);
            assert!(eff_u2.chat_tail_updated);
            assert_eq!(
                rpc_trace.lock().expect("rpc_trace lock").as_slice(),
                [
                    "initialize",
                    "session/new",
                    "session/set_model:model-b",
                    "session/prompt:turn1",
                    "session/set_model:model-a",
                    "session/prompt:turn2",
                ]
            );

            // Phase 4: Cancel turn 2 -> queue pauses and turn 3 stays safely queued.
            manager
                .cancel_session(&sid)
                .expect("cancel_session succeeds for turn 2");

            now_ms += 50;
            let ev_cancel2 = recv_event(&rx, deadline);
            assert!(
                matches!(
                    &ev_cancel2,
                    AcpEvent::TurnCompleted {
                        session_id,
                        cancelled: true,
                        error: None,
                    } if session_id == &sid
                ),
                "expected cancelled TurnCompleted for turn 2, got {ev_cancel2:?}"
            );
            let eff_cancel2 = state.apply_acp_event(ev_cancel2, now_ms);
            assert!(eff_cancel2.dispatch_next_queued.is_none());
            assert!(state.active_streaming_turn().is_none());
            assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);
            assert_eq!(state.queued_prompts_for_active(), vec![&turn3]);

            manager.shutdown();
            starter.join_servers();
            assert_eq!(
                rpc_trace.lock().expect("rpc_trace lock").as_slice(),
                [
                    "initialize",
                    "session/new",
                    "session/set_model:model-b",
                    "session/prompt:turn1",
                    "session/set_model:model-a",
                    "session/prompt:turn2",
                    "session/cancel",
                ]
            );
        }
    }

    mod e2e_git_diff_integration {
        use std::fs;
        use std::path::{Path, PathBuf};
        use std::process::Command;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use agent_desk_core::acp::AcpEvent;
        use agent_desk_core::gitdiff::{
            DiffFileStatus, DiffLineType, DiffSource, compute_workspace_diff_summary,
            compute_workspace_file_diff, extract_touched_files_from_messages,
        };
        use agent_desk_core::models::{AgentType, ChatMessage, WorkspaceSnapshot};

        use super::super::{ChatViewMode, DiffFilter, DiffRow, WorkspaceState};
        use super::make_session;

        static TEMP_REPO_COUNTER: AtomicUsize = AtomicUsize::new(1);

        struct TempGitRepo {
            path: PathBuf,
        }

        impl TempGitRepo {
            fn new(label: &str) -> Self {
                let id = TEMP_REPO_COUNTER.fetch_add(1, Ordering::Relaxed);
                let dir = std::env::temp_dir().join(format!(
                    "agent-desk-e2e-gitdiff-{label}-{}-{id}",
                    std::process::id()
                ));
                fs::create_dir_all(&dir).expect("create temp git repo dir");
                let repo = Self { path: dir };
                repo.git(&["init", "-b", "main"]);
                repo
            }

            fn path(&self) -> &Path {
                &self.path
            }

            fn write_file(&self, rel: &str, content: &str) -> PathBuf {
                let full = self.path.join(rel);
                if let Some(parent) = full.parent() {
                    fs::create_dir_all(parent).expect("create parent dirs");
                }
                fs::write(&full, content).expect("write test file");
                full
            }

            fn git(&self, args: &[&str]) -> String {
                self.git_with_env(args, &[])
            }

            fn git_with_env(&self, args: &[&str], envs: &[(&str, &str)]) -> String {
                let mut cmd = Command::new("git");
                cmd.args(args)
                    .current_dir(&self.path)
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_CONFIG_GLOBAL", "/dev/null");
                for (k, v) in envs {
                    cmd.env(k, v);
                }
                let output = cmd.output().expect("spawn test git command");
                assert!(
                    output.status.success(),
                    "git {:?} failed: stdout={} stderr={}",
                    args,
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            }

            fn commit(&self, message: &str, epoch_secs: Option<i64>) {
                let mut owned_envs: Vec<(&str, String)> = Vec::new();
                if let Some(ts) = epoch_secs {
                    let date = format!("{ts} +0000");
                    owned_envs.push(("GIT_AUTHOR_DATE", date.clone()));
                    owned_envs.push(("GIT_COMMITTER_DATE", date));
                }
                let env_refs: Vec<(&str, &str)> =
                    owned_envs.iter().map(|(k, v)| (*k, v.as_str())).collect();
                self.git_with_env(
                    &[
                        "-c",
                        "user.name=Test",
                        "-c",
                        "user.email=test@example.com",
                        "-c",
                        "commit.gpgsign=false",
                        "commit",
                        "-m",
                        message,
                    ],
                    &env_refs,
                );
            }
        }

        impl Drop for TempGitRepo {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.path);
            }
        }

        fn json_escape_path(path: &Path) -> String {
            path.to_string_lossy()
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
        }

        fn make_tool_edit_message(
            session_id: &str,
            tool_name: &str,
            target_path: &Path,
            created_at_ms: i64,
        ) -> ChatMessage {
            ChatMessage {
                id: format!("msg-{session_id}-{created_at_ms}"),
                session_id: session_id.to_string(),
                step_index: 1,
                role: "tool".to_string(),
                tool_name: tool_name.to_string(),
                tool_args: format!(r#"{{"Path":"{}"}}"#, json_escape_path(target_path)),
                created_at_ms,
                ..ChatMessage::default()
            }
        }

        #[test]
        fn e2e_git_diff_working_tree_task_filter_lazy_expand_and_turn_invalidation() {
            let repo = TempGitRepo::new("working-tree");
            let touched_abs = repo.write_file(
                "src/lib.rs",
                "pub fn greet() -> &'static str {\n    \"hello\"\n}\n",
            );
            repo.git(&["add", "src/lib.rs"]);
            repo.commit("initial commit", Some(1_700_000_000));

            // Mutate the task-touched file and add an unrelated untracked file.
            repo.write_file(
                "src/lib.rs",
                "pub fn greet() -> &'static str {\n    \"hello agent desk\"\n}\n\npub fn stage() -> &'static str {\n    \"2b\"\n}\n",
            );
            repo.write_file("notes/local.txt", "scratch note\nunrelated change\n");

            let session_id = "sess-diff-wt";
            let messages = vec![make_tool_edit_message(
                session_id,
                "edit_file",
                &touched_abs,
                1_700_000_100_000,
            )];
            let scope = extract_touched_files_from_messages(&messages);
            assert_eq!(scope.paths.len(), 1);
            assert_eq!(scope.first_edit_ms, Some(1_700_000_100_000));

            let summary = compute_workspace_diff_summary(session_id, repo.path(), None, &scope)
                .expect("working-tree diff summary should succeed");
            assert!(summary.is_git_repo);
            assert_eq!(summary.source, DiffSource::WorkingTree);
            assert!(summary.committed_range.is_none());
            assert!(summary.has_task_filter);
            assert_eq!(summary.total_files, 2);

            let touched_summary = summary
                .files
                .iter()
                .find(|file| file.path == "src/lib.rs")
                .expect("modified task file in summary");
            assert_eq!(touched_summary.status, DiffFileStatus::Modified);
            assert!(touched_summary.touched_by_task);
            assert!(touched_summary.additions > 0);
            assert!(touched_summary.deletions > 0);

            let unrelated_summary = summary
                .files
                .iter()
                .find(|file| file.path == "notes/local.txt")
                .expect("unrelated untracked file in summary");
            assert_eq!(unrelated_summary.status, DiffFileStatus::Untracked);
            assert!(!unrelated_summary.touched_by_task);
            assert_eq!(unrelated_summary.additions, 2);

            let mut session = make_session(session_id);
            session.agent_type = AgentType::Antigravity;
            session.workspace_path = repo.path().to_string_lossy().into_owned();
            session.project_name = "DiffDemo".into();

            let mut state = WorkspaceState::new(WorkspaceSnapshot {
                sessions: vec![session],
                ..WorkspaceSnapshot::default()
            });
            state.set_chat_view_mode(ChatViewMode::Diff);

            let summary_gen = state.begin_diff_summary_load(session_id);
            assert!(state.apply_diff_summary_result(session_id, summary_gen, Ok(summary)));
            assert_eq!(state.active_diff_file_count(), Some(2));

            // Default DiffFilter::Task shows only the task-touched file.
            let task_rows = state.build_diff_rows();
            assert!(task_rows.contains(&DiffRow::SummaryBar));
            assert!(task_rows.contains(&DiffRow::FilterBar {
                task_count: 1,
                all_count: 2,
                active_filter: DiffFilter::Task,
            }));
            let task_file_headers: Vec<&str> = task_rows
                .iter()
                .filter_map(|row| match row {
                    DiffRow::FileHeader { path } => Some(path.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(task_file_headers, vec!["src/lib.rs"]);

            // Toggling to DiffFilter::All reveals both files.
            assert!(state.set_diff_filter(DiffFilter::All));
            let all_rows = state.build_diff_rows();
            assert!(all_rows.contains(&DiffRow::FilterBar {
                task_count: 1,
                all_count: 2,
                active_filter: DiffFilter::All,
            }));
            let all_file_headers: Vec<&str> = all_rows
                .iter()
                .filter_map(|row| match row {
                    DiffRow::FileHeader { path } => Some(path.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(all_file_headers, vec!["src/lib.rs", "notes/local.txt"]);

            // Lazy-expand src/lib.rs, compute its real unified diff, and verify rows.
            assert!(state.toggle_diff_file(session_id, "src/lib.rs"));
            let file_gen = state.begin_diff_file_load(session_id, "src/lib.rs");
            let file_diff =
                compute_workspace_file_diff(repo.path(), None, "src/lib.rs", None, None)
                    .expect("file diff for modified working-tree file should succeed");
            assert_eq!(file_diff.status, DiffFileStatus::Modified);
            assert!(!file_diff.hunks.is_empty());

            assert!(state.apply_diff_file_result(
                session_id,
                "src/lib.rs",
                file_gen,
                Ok(file_diff)
            ));

            let expanded_rows = state.build_diff_rows();
            assert!(expanded_rows.iter().any(|row| matches!(
                row,
                DiffRow::HunkHeader { path, header, .. }
                    if path == "src/lib.rs" && header.starts_with("@@ ")
            )));

            let diff_state = state.active_diff_state().expect("active diff state");
            let cached_patch = diff_state
                .file_patches
                .get("src/lib.rs")
                .expect("cached patch for src/lib.rs");
            let rendered_lines: Vec<(DiffLineType, &str)> = expanded_rows
                .iter()
                .filter_map(|row| match row {
                    DiffRow::DiffLine {
                        path,
                        hunk_idx,
                        line_idx,
                    } if path == "src/lib.rs" => {
                        let line = &cached_patch.hunks[*hunk_idx].lines[*line_idx];
                        Some((line.line_type, line.content.as_str()))
                    }
                    _ => None,
                })
                .collect();
            assert!(!rendered_lines.is_empty());
            assert!(rendered_lines.contains(&(DiffLineType::Del, "    \"hello\"")));
            assert!(rendered_lines.contains(&(DiffLineType::Add, "    \"hello agent desk\"")));
            assert!(
                rendered_lines.contains(&(DiffLineType::Add, "pub fn stage() -> &'static str {"))
            );

            // Completing an ACP turn invalidates the session diff cache & bumps generations.
            let turn_effect = state.apply_acp_event(
                AcpEvent::TurnCompleted {
                    session_id: session_id.to_string(),
                    cancelled: false,
                    error: None,
                },
                1_700_000_200_000,
            );
            assert!(turn_effect.reload_workspace);
            assert_eq!(state.active_diff_file_count(), None);

            let invalidated = state
                .active_diff_state()
                .expect("session diff entry remains after invalidation");
            assert!(invalidated.summary.is_none());
            assert!(invalidated.file_patches.is_empty());
            assert!(!invalidated.loading);
            assert!(invalidated.expanded_files.contains("src/lib.rs"));

            // Stale results using pre-invalidation generations are ignored.
            assert!(!state.apply_diff_summary_result(
                session_id,
                summary_gen,
                Err("stale summary".to_string()),
            ));
            assert!(!state.apply_diff_file_result(
                session_id,
                "src/lib.rs",
                file_gen,
                Err("stale file patch".to_string()),
            ));
        }

        #[test]
        fn e2e_git_diff_committed_fallback_loads_committed_file_patch() {
            let repo = TempGitRepo::new("committed-fallback");
            let touched_abs =
                repo.write_file("src/app.rs", "fn main() {\n    println!(\"v1\");\n}\n");
            repo.write_file("README.md", "# Demo\n");
            repo.git(&["add", "."]);
            repo.commit("base commit", Some(1_700_000_000));

            // Apply the task edit and commit it so the working tree is clean.
            repo.write_file(
                "src/app.rs",
                "fn main() {\n    println!(\"v2 committed\");\n}\n",
            );
            repo.git(&["add", "src/app.rs"]);
            repo.commit("update app output", Some(1_700_000_110));
            assert!(
                repo.git(&["status", "--porcelain"]).is_empty(),
                "working tree must be clean before testing committed fallback"
            );

            let session_id = "sess-diff-committed";
            let messages = vec![make_tool_edit_message(
                session_id,
                "write_file",
                &touched_abs,
                1_700_000_100_000,
            )];
            let scope = extract_touched_files_from_messages(&messages);
            assert_eq!(scope.paths.len(), 1);

            let summary = compute_workspace_diff_summary(session_id, repo.path(), None, &scope)
                .expect("committed fallback diff summary should succeed");
            assert!(summary.is_git_repo);
            assert_eq!(summary.source, DiffSource::Committed);
            let committed_range = summary
                .committed_range
                .clone()
                .expect("committed fallback must populate committed_range");
            assert!(!committed_range.base_ref.is_empty());
            assert!(!committed_range.end_ref.is_empty());
            assert_ne!(committed_range.base_ref, committed_range.end_ref);
            assert_eq!(summary.total_files, 1);
            assert_eq!(summary.files.len(), 1);
            assert_eq!(summary.files[0].path, "src/app.rs");
            assert_eq!(summary.files[0].status, DiffFileStatus::Modified);
            assert!(summary.files[0].touched_by_task);
            assert_eq!(summary.files[0].additions, 1);
            assert_eq!(summary.files[0].deletions, 1);

            let mut session = make_session(session_id);
            session.agent_type = AgentType::Antigravity;
            session.workspace_path = repo.path().to_string_lossy().into_owned();
            session.project_name = "CommittedDemo".into();

            let mut state = WorkspaceState::new(WorkspaceSnapshot {
                sessions: vec![session],
                ..WorkspaceSnapshot::default()
            });
            state.set_chat_view_mode(ChatViewMode::Diff);

            let summary_gen = state.begin_diff_summary_load(session_id);
            assert!(state.apply_diff_summary_result(session_id, summary_gen, Ok(summary)));
            assert_eq!(state.active_diff_file_count(), Some(1));

            // Expand the committed file and fetch its patch using the cached committed_range.
            assert!(state.toggle_diff_file(session_id, "src/app.rs"));
            let file_gen = state.begin_diff_file_load(session_id, "src/app.rs");
            let cached_range = state
                .active_diff_state()
                .and_then(|diff| diff.summary.as_ref())
                .and_then(|summary| summary.committed_range.clone());
            assert_eq!(cached_range.as_ref(), Some(&committed_range));

            let file_diff = compute_workspace_file_diff(
                repo.path(),
                None,
                "src/app.rs",
                None,
                cached_range.as_ref(),
            )
            .expect("committed file diff should succeed");
            assert_eq!(file_diff.status, DiffFileStatus::Modified);
            assert_eq!(file_diff.additions, 1);
            assert_eq!(file_diff.deletions, 1);
            assert!(!file_diff.hunks.is_empty());

            assert!(state.apply_diff_file_result(
                session_id,
                "src/app.rs",
                file_gen,
                Ok(file_diff)
            ));

            let rows = state.build_diff_rows();
            assert!(rows.contains(&DiffRow::SummaryBar));
            assert!(rows.contains(&DiffRow::FileHeader {
                path: "src/app.rs".to_string(),
            }));
            assert!(rows.iter().any(|row| matches!(
                row,
                DiffRow::HunkHeader { path, header, .. }
                    if path == "src/app.rs" && header.starts_with("@@ ")
            )));

            let diff_state = state.active_diff_state().expect("active diff state");
            let cached_patch = diff_state
                .file_patches
                .get("src/app.rs")
                .expect("cached committed patch for src/app.rs");
            let rendered_lines: Vec<(DiffLineType, &str)> = rows
                .iter()
                .filter_map(|row| match row {
                    DiffRow::DiffLine {
                        path,
                        hunk_idx,
                        line_idx,
                    } if path == "src/app.rs" => {
                        let line = &cached_patch.hunks[*hunk_idx].lines[*line_idx];
                        Some((line.line_type, line.content.as_str()))
                    }
                    _ => None,
                })
                .collect();
            assert!(rendered_lines.contains(&(DiffLineType::Del, "    println!(\"v1\");")));
            assert!(
                rendered_lines.contains(&(DiffLineType::Add, "    println!(\"v2 committed\");"))
            );
        }
    }

    #[test]
    fn composer_eligibility_returns_queue_while_busy_after_workspace_check() {
        let mut s_valid = make_session("s-valid");
        s_valid.agent_type = AgentType::Antigravity;
        s_valid.workspace_path = "/tmp/valid-ws".into();

        let mut s_no_ws = make_session("s-no-ws");
        s_no_ws.agent_type = AgentType::Antigravity;
        s_no_ws.workspace_path = "   ".into();

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s_valid, s_no_ws],
            ..WorkspaceSnapshot::default()
        });

        assert!(ComposerEligibility::Enabled.is_editable());
        assert!(ComposerEligibility::QueueWhileBusy.is_editable());
        assert!(!ComposerEligibility::DisabledNonAntigravity.is_editable());
        assert!(!ComposerEligibility::DisabledWorkflowLocked.is_editable());
        assert!(!ComposerEligibility::DisabledNoWorkspacePath.is_editable());
        assert!(!ComposerEligibility::DisabledCreatingSession.is_editable());

        // Active local turn with valid workspace -> QueueWhileBusy (editable).
        state.select_session("s-valid".into());
        state.streaming_turns.insert(
            "s-valid".into(),
            StreamingTurn {
                user_prompt: "working".into(),
                assistant_text: String::new(),
                thinking_text: String::new(),
                activity: String::new(),
                started_at_ms: 1000,
                attachments: Vec::new(),
                baseline_user_count: None,
                ..StreamingTurn::default()
            },
        );
        assert_eq!(
            state.composer_eligibility(),
            ComposerEligibility::QueueWhileBusy
        );
        assert!(state.composer_eligibility().is_editable());

        // Active local turn WITHOUT workspace path -> DisabledNoWorkspacePath takes precedence.
        state.select_session("s-no-ws".into());
        state.streaming_turns.insert(
            "s-no-ws".into(),
            StreamingTurn {
                user_prompt: "working without ws".into(),
                assistant_text: String::new(),
                thinking_text: String::new(),
                activity: String::new(),
                started_at_ms: 1000,
                attachments: Vec::new(),
                baseline_user_count: None,
                ..StreamingTurn::default()
            },
        );
        assert_eq!(
            state.composer_eligibility(),
            ComposerEligibility::DisabledNoWorkspacePath
        );
        assert!(!state.composer_eligibility().is_editable());
    }

    #[test]
    fn composer_eligibility_allows_cline_and_blocks_other_non_antigravity_agents() {
        let mut cline = make_session("cline-1");
        cline.agent_type = AgentType::Cline;
        cline.workspace_path = "/tmp/cline-ws".into();
        let mut other = make_session("other-1");
        other.agent_type = AgentType::Other("unknown".into());
        other.workspace_path = "/tmp/other-ws".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![cline, other],
            ..WorkspaceSnapshot::default()
        });

        state.select_session("cline-1".into());
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);

        state.select_session("other-1".into());
        assert_eq!(
            state.composer_eligibility(),
            ComposerEligibility::DisabledNonAntigravity
        );
    }

    #[test]
    fn draft_agent_type_defaults_to_antigravity_and_cline_selection_applies_to_plain_draft() {
        let mut sess = make_session("s1");
        sess.workspace_path = "/tmp/ws-s1".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![sess],
            ..WorkspaceSnapshot::default()
        });

        assert_eq!(state.draft_agent_type(), AgentType::Antigravity);
        assert!(state.begin_new_session_draft().is_ok());
        assert_eq!(state.draft_agent_type(), AgentType::Antigravity);

        state.set_draft_agent_type(AgentType::Cline);
        assert_eq!(state.draft_agent_type(), AgentType::Cline);

        // Sub-session drafts always stay on Antigravity.
        assert!(state.begin_sub_session_draft("s1"));
        state.set_draft_agent_type(AgentType::Cline);
        assert_eq!(state.draft_agent_type(), AgentType::Antigravity);
    }

    #[test]
    fn session_agent_type_resolves_from_snapshot_and_cline_prefix_fallback() {
        let mut ag = make_session("ag-1");
        ag.agent_type = AgentType::Antigravity;
        let mut cline = make_session("cline-1");
        cline.agent_type = AgentType::Cline;
        let state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![ag, cline],
            ..WorkspaceSnapshot::default()
        });

        assert_eq!(state.session_agent_type("cline-1"), AgentType::Cline);
        assert_eq!(state.session_agent_type("ag-1"), AgentType::Antigravity);
        assert_eq!(state.session_agent_type("cline-unknown"), AgentType::Cline);
        assert_eq!(state.session_agent_type("unknown"), AgentType::Antigravity);
    }

    #[test]
    fn branch_and_sub_session_drafts_reject_cline_sessions() {
        let mut cline = make_session("cline-root");
        cline.agent_type = AgentType::Cline;
        cline.workspace_path = "/tmp/ws-cline".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![cline],
            ..WorkspaceSnapshot::default()
        });

        assert!(!state.begin_sub_session_draft("cline-root"));
        assert!(!state.begin_branch_session_draft("cline-root", 1, "preview".into(), 2));
        assert!(state.new_session_draft.is_none());
    }

    #[test]
    fn session_created_for_cline_prefix_creates_cline_synthetic_session() {
        let mut sess = make_session("ag-seed");
        sess.workspace_path = "/tmp/ws-cline".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![sess],
            ..WorkspaceSnapshot::default()
        });
        assert!(state.begin_new_session_draft().is_ok());
        state.set_draft_agent_type(AgentType::Cline);
        let _ = state.apply_acp_event(
            AcpEvent::SessionCreated {
                session_id: "cline-abc".into(),
                workspace_path: "/tmp/ws-cline".into(),
                project_name: "ClineProj".into(),
                prompt: "hello".into(),
                attachments: Vec::new(),
            },
            100,
        );
        let sess = state
            .active_session()
            .expect("synthetic cline session active");
        assert_eq!(sess.id, "cline-abc");
        assert_eq!(sess.agent_type, AgentType::Cline);
    }

    #[test]
    fn session_agent_type_resolves_cursor_and_devin_from_snapshot_and_prefix() {
        let mut cursor = make_session("cursor-1");
        cursor.agent_type = AgentType::Cursor;
        let mut devin = make_session("devin-1");
        devin.agent_type = AgentType::Devin;
        let state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![cursor, devin],
            ..WorkspaceSnapshot::default()
        });

        assert_eq!(state.session_agent_type("cursor-1"), AgentType::Cursor);
        assert_eq!(state.session_agent_type("devin-1"), AgentType::Devin);
        assert_eq!(
            state.session_agent_type("cursor-unknown"),
            AgentType::Cursor
        );
        assert_eq!(state.session_agent_type("devin-unknown"), AgentType::Devin);
        assert_eq!(state.session_agent_type("unknown"), AgentType::Antigravity);
    }

    #[test]
    fn composer_eligibility_allows_cursor_and_devin_sessions() {
        let mut cursor = make_session("cursor-1");
        cursor.agent_type = AgentType::Cursor;
        cursor.workspace_path = "/tmp/cursor-ws".into();
        let mut devin = make_session("devin-1");
        devin.agent_type = AgentType::Devin;
        devin.workspace_path = "/tmp/devin-ws".into();
        let mut other = make_session("other-1");
        other.agent_type = AgentType::Other("unknown".into());
        other.workspace_path = "/tmp/other-ws".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![cursor, devin, other],
            ..WorkspaceSnapshot::default()
        });

        state.select_session("cursor-1".into());
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);
        state.select_session("devin-1".into());
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);
        state.select_session("other-1".into());
        assert_eq!(
            state.composer_eligibility(),
            ComposerEligibility::DisabledNonAntigravity
        );
    }

    #[test]
    fn draft_agent_type_accepts_cursor_and_devin_selection() {
        let mut state_seed = make_session("s1");
        state_seed.workspace_path = "/tmp/ws-s1".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![state_seed],
            ..WorkspaceSnapshot::default()
        });
        assert!(state.begin_new_session_draft().is_ok());
        state.set_draft_agent_type(AgentType::Cursor);
        assert_eq!(state.draft_agent_type(), AgentType::Cursor);
        state.set_draft_agent_type(AgentType::Devin);
        assert_eq!(state.draft_agent_type(), AgentType::Devin);
    }

    #[test]
    fn branch_and_sub_session_drafts_reject_cursor_and_devin_sessions() {
        let mut cursor = make_session("cursor-root");
        cursor.agent_type = AgentType::Cursor;
        cursor.workspace_path = "/tmp/ws-cursor".into();
        let mut devin = make_session("devin-root");
        devin.agent_type = AgentType::Devin;
        devin.workspace_path = "/tmp/ws-devin".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![cursor, devin],
            ..WorkspaceSnapshot::default()
        });
        assert!(!state.begin_sub_session_draft("cursor-root"));
        assert!(!state.begin_branch_session_draft("cursor-root", 1, "p".into(), 2));
        assert!(!state.begin_sub_session_draft("devin-root"));
        assert!(!state.begin_branch_session_draft("devin-root", 1, "p".into(), 2));
        assert!(state.new_session_draft.is_none());
    }

    #[test]
    fn session_agent_type_derives_opencode_from_prefix() {
        let state = WorkspaceState::new(WorkspaceSnapshot::default());
        assert_eq!(
            state.session_agent_type("opencode-unknown"),
            AgentType::OpenCode
        );
    }

    #[test]
    fn composer_eligibility_allows_opencode_sessions() {
        let mut opencode = make_session("opencode-1");
        opencode.agent_type = AgentType::OpenCode;
        opencode.workspace_path = "/tmp/opencode-ws".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![opencode],
            ..WorkspaceSnapshot::default()
        });
        state.select_session("opencode-1".into());
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);
    }

    #[test]
    fn draft_agent_type_accepts_opencode_selection() {
        let mut state_seed = make_session("s-open");
        state_seed.workspace_path = "/tmp/ws-open".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![state_seed],
            ..WorkspaceSnapshot::default()
        });
        assert!(state.begin_new_session_draft().is_ok());
        state.set_draft_agent_type(AgentType::OpenCode);
        assert_eq!(state.draft_agent_type(), AgentType::OpenCode);
    }

    #[test]
    fn session_created_for_opencode_prefix_creates_matching_synthetic_session() {
        let mut seed = make_session("ag-seed");
        seed.workspace_path = "/tmp/ws".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![seed],
            ..WorkspaceSnapshot::default()
        });
        let sid = "opencode-abc";
        let _ = state.apply_acp_event(
            AcpEvent::SessionCreated {
                session_id: sid.into(),
                workspace_path: "/tmp/ws".into(),
                project_name: "Proj".into(),
                prompt: "hello".into(),
                attachments: Vec::new(),
            },
            100,
        );
        let sess = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == sid)
            .expect("synthetic session recorded");
        assert_eq!(sess.agent_type, AgentType::OpenCode);
    }

    #[test]
    fn session_agent_type_derives_codex_from_prefix() {
        let state = WorkspaceState::new(WorkspaceSnapshot::default());
        assert_eq!(state.session_agent_type("codex-unknown"), AgentType::Codex);
    }

    #[test]
    fn composer_eligibility_allows_codex_sessions() {
        let mut codex = make_session("codex-1");
        codex.agent_type = AgentType::Codex;
        codex.workspace_path = "/tmp/codex-ws".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![codex],
            ..WorkspaceSnapshot::default()
        });
        state.select_session("codex-1".into());
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);
    }

    #[test]
    fn draft_agent_type_accepts_codex_selection() {
        let mut state_seed = make_session("s-codex");
        state_seed.workspace_path = "/tmp/ws-codex".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![state_seed],
            ..WorkspaceSnapshot::default()
        });
        assert!(state.begin_new_session_draft().is_ok());
        state.set_draft_agent_type(AgentType::Codex);
        assert_eq!(state.draft_agent_type(), AgentType::Codex);
    }

    #[test]
    fn session_created_for_codex_prefix_creates_matching_synthetic_session() {
        let mut seed = make_session("ag-seed");
        seed.workspace_path = "/tmp/ws".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![seed],
            ..WorkspaceSnapshot::default()
        });
        let sid = "codex-abc";
        let _ = state.apply_acp_event(
            AcpEvent::SessionCreated {
                session_id: sid.into(),
                workspace_path: "/tmp/ws".into(),
                project_name: "Proj".into(),
                prompt: "hello".into(),
                attachments: Vec::new(),
            },
            100,
        );
        let sess = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == sid)
            .expect("synthetic session recorded");
        assert_eq!(sess.agent_type, AgentType::Codex);
    }

    #[test]
    fn session_created_for_cursor_and_devin_prefix_creates_matching_synthetic_session() {
        for (prefix, agent) in [("cursor", AgentType::Cursor), ("devin", AgentType::Devin)] {
            let mut seed = make_session("ag-seed");
            seed.workspace_path = "/tmp/ws".into();
            let mut state = WorkspaceState::new(WorkspaceSnapshot {
                sessions: vec![seed],
                ..WorkspaceSnapshot::default()
            });
            let sid = format!("{prefix}-abc");
            let _ = state.apply_acp_event(
                AcpEvent::SessionCreated {
                    session_id: sid.clone(),
                    workspace_path: "/tmp/ws".into(),
                    project_name: "Proj".into(),
                    prompt: "hello".into(),
                    attachments: Vec::new(),
                },
                100,
            );
            let sess = state
                .snapshot
                .sessions
                .iter()
                .find(|s| s.id == sid)
                .expect("synthetic session recorded");
            assert_eq!(sess.agent_type, agent);
        }
    }

    #[test]
    fn message_queue_auto_dispatches_on_clean_completion_and_pauses_on_cancel_or_error() {
        let mut s1 = make_session("s1");
        s1.agent_type = AgentType::Antigravity;
        s1.workspace_path = "/tmp/ws1".into();

        let mut s2 = make_session("s2");
        s2.agent_type = AgentType::Antigravity;
        s2.workspace_path = "/tmp/ws2".into();

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1, s2],
            ..WorkspaceSnapshot::default()
        });
        state.select_session("s1".into());

        // Merge helper covers empty existing, empty queued, and appending with newline.
        assert_eq!(
            WorkspaceState::merge_queued_prompt_into_draft("   ", "queued msg"),
            "queued msg"
        );
        assert_eq!(
            WorkspaceState::merge_queued_prompt_into_draft("existing draft", "  "),
            "existing draft"
        );
        assert_eq!(
            WorkspaceState::merge_queued_prompt_into_draft("existing draft  \n", "queued msg"),
            "existing draft\nqueued msg"
        );

        let q1 = state.enqueue_prompt("s1", "first".into(), Some(" model-a ".into()));
        let q2 = state.enqueue_prompt("s1", "second".into(), Some("   ".into()));
        let q3 = state.enqueue_prompt("s1", "third".into(), Some("model-b".into()));
        let q_other = state.enqueue_prompt("s2", "other session".into(), None);

        assert_eq!(q1.id, 1);
        assert_eq!(q1.model.as_deref(), Some("model-a"));
        assert_eq!(q2.id, 2);
        assert_eq!(q2.model, None);
        assert_eq!(q3.id, 3);
        assert_eq!(q_other.id, 4);

        assert_eq!(state.queued_prompts_for_active(), vec![&q1, &q2, &q3]);

        // Removing middle item & taking by ID.
        assert!(state.remove_queued_prompt("s1", q2.id));
        assert!(!state.remove_queued_prompt("s1", 999));
        assert_eq!(state.queued_prompts_for_active(), vec![&q1, &q3]);

        let taken = state.take_queued_prompt_by_id("s1", q3.id);
        assert_eq!(taken, Some(q3.clone()));
        assert_eq!(state.queued_prompts_for_active(), vec![&q1]);

        // Requeue failed item to front.
        state.requeue_prompt_front("s1", q3.clone());
        assert_eq!(state.queued_prompts_for_active(), vec![&q3, &q1]);

        // Draft mode hides active session's queue.
        assert!(state.begin_new_session_draft().is_ok());
        assert!(state.queued_prompts_for_active().is_empty());
        state.cancel_new_session_draft();
        assert_eq!(state.queued_prompts_for_active(), vec![&q3, &q1]);

        // Clean TurnCompleted pops front item into effect.dispatch_next_queued.
        state.streaming_turns.insert(
            "s1".into(),
            StreamingTurn {
                user_prompt: "turn 0".into(),
                assistant_text: String::new(),
                thinking_text: String::new(),
                activity: String::new(),
                started_at_ms: 100,
                attachments: Vec::new(),
                baseline_user_count: None,
                ..StreamingTurn::default()
            },
        );
        let eff_clean = state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s1".into(),
                cancelled: false,
                error: None,
            },
            200,
        );
        assert_eq!(eff_clean.dispatch_next_queued, Some(("s1".into(), q3)));
        assert_eq!(state.queued_prompts_for_active(), vec![&q1]);

        // Cancelled TurnCompleted pauses and keeps remaining queue intact.
        let eff_cancel = state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s1".into(),
                cancelled: true,
                error: None,
            },
            300,
        );
        assert_eq!(eff_cancel.dispatch_next_queued, None);
        assert_eq!(state.queued_prompts_for_active(), vec![&q1]);

        // Error TurnCompleted pauses and keeps remaining queue intact.
        let eff_err = state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s1".into(),
                cancelled: false,
                error: Some("rpc timeout".into()),
            },
            400,
        );
        assert_eq!(eff_err.dispatch_next_queued, None);
        assert_eq!(state.queued_prompts_for_active(), vec![&q1]);

        // Snapshot reload preserves queues.
        let snap_copy = state.snapshot.clone();
        state.replace_snapshot(snap_copy);
        assert_eq!(state.queued_prompts_for_active(), vec![&q1]);

        // Clean completion drains last item and cleans up empty map entry.
        let eff_last = state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s1".into(),
                cancelled: false,
                error: None,
            },
            500,
        );
        assert_eq!(eff_last.dispatch_next_queued, Some(("s1".into(), q1)));
        assert!(!state.queued_prompts.contains_key("s1"));

        // Clear only clears target session.
        state.enqueue_prompt("s1", "again".into(), None);
        state.clear_queued_prompts("s1");
        assert!(!state.queued_prompts.contains_key("s1"));
        assert_eq!(state.queued_prompts.get("s2").map(VecDeque::len), Some(1));
    }

    #[test]
    fn model_and_skill_picker_state_preserves_draft_model_and_closes_mutually_exclusively() {
        use agent_desk_core::acp::AgentModelInfo;
        use agent_desk_core::skills::SkillInfo;

        let mut s1 = make_session("s1");
        s1.agent_type = AgentType::Antigravity;
        s1.workspace_path = "/tmp/ws-alpha".into();
        s1.project_name = "Alpha".into();
        s1.model = "legacy-disk-model".into();

        let mut s2 = make_session("s2");
        s2.agent_type = AgentType::Antigravity;
        s2.workspace_path = "/tmp/ws-beta".into();
        s2.project_name = "Beta".into();

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1, s2],
            ..WorkspaceSnapshot::default()
        });
        state.select_session("s1".into());

        // Before discovery: falls back to session.model, display label falls back to raw ID or default.
        assert_eq!(
            state.effective_model_for_active().as_deref(),
            Some("legacy-disk-model")
        );
        assert_eq!(
            state.model_display_label(Some("legacy-disk-model")),
            "legacy-disk-model"
        );
        assert_eq!(state.model_display_label(None), "Mặc định (ACP)");
        assert_eq!(state.model_display_label(Some("   ")), "Mặc định (ACP)");

        // ModelsDiscovered updates catalog, default_model_id, and session's model when unset.
        let models = vec![
            AgentModelInfo {
                id: "model-a".into(),
                name: "Model A".into(),
                provider: String::new(),
                is_default: true,
            },
            AgentModelInfo {
                id: "model-b".into(),
                name: "Model B".into(),
                provider: String::new(),
                is_default: false,
            },
        ];
        let _ = state.apply_acp_event(
            AcpEvent::ModelsDiscovered {
                agent_type: Some(AgentType::Antigravity),
                session_id: Some("s2".into()),
                models: models.clone(),
                current_model_id: Some("model-a".into()),
            },
            100,
        );
        assert_eq!(state.available_models, models);
        assert_eq!(state.default_model_id.as_deref(), Some("model-a"));
        assert_eq!(
            state
                .selected_model_by_session
                .get("s2")
                .map(String::as_str),
            Some("model-a")
        );
        assert_eq!(state.model_display_label(Some("model-b")), "Model B");

        // Picker toggles are mutually exclusive.
        state.toggle_model_picker();
        assert!(state.model_picker_open);
        assert!(!state.skill_picker_open);

        state.toggle_skill_picker();
        assert!(!state.model_picker_open);
        assert!(state.skill_picker_open);

        state.toggle_model_picker();
        assert!(state.model_picker_open);
        assert!(!state.skill_picker_open);

        // Selecting a model closes model_picker_open and updates active session selection.
        state.set_model_for_active(Some("model-b".into()));
        assert!(!state.model_picker_open);
        assert_eq!(
            state.effective_model_for_active().as_deref(),
            Some("model-b")
        );

        // ModelsDiscovered must NOT overwrite an existing explicit manual selection.
        let _ = state.apply_acp_event(
            AcpEvent::ModelsDiscovered {
                agent_type: Some(AgentType::Antigravity),
                session_id: Some("s1".into()),
                models: Vec::new(),
                current_model_id: Some("model-a".into()),
            },
            200,
        );
        assert_eq!(state.available_models.len(), 2);
        assert_eq!(
            state
                .selected_model_by_session
                .get("s1")
                .map(String::as_str),
            Some("model-b")
        );

        // Clearing active session model falls back to session.model then default_model_id.
        state.set_model_for_active(None);
        assert_eq!(
            state.effective_model_for_active().as_deref(),
            Some("legacy-disk-model")
        );

        // Opening draft closes pickers; draft model transfers to new session on SessionCreated.
        state.toggle_skill_picker();
        assert!(state.skill_picker_open);
        assert!(state.begin_new_session_draft().is_ok());
        assert!(!state.skill_picker_open);
        assert!(!state.model_picker_open);
        assert_eq!(
            state.effective_model_for_active().as_deref(),
            Some("model-a")
        );

        state.toggle_model_picker();
        state.set_model_for_active(Some("model-b".into()));
        assert!(!state.model_picker_open);
        assert_eq!(state.draft_selected_model.as_deref(), Some("model-b"));
        assert_eq!(
            state.effective_model_for_active().as_deref(),
            Some("model-b")
        );

        let _ = state.apply_acp_event(
            AcpEvent::SessionCreated {
                session_id: "sess-new".into(),
                workspace_path: "/tmp/ws-alpha".into(),
                project_name: "Alpha".into(),
                prompt: "hello".into(),
                attachments: Vec::new(),
            },
            300,
        );
        assert_eq!(state.draft_selected_model, None);
        assert_eq!(
            state
                .selected_model_by_session
                .get("sess-new")
                .map(String::as_str),
            Some("model-b")
        );
        assert_eq!(
            state.active_session().map(|s| s.model.as_str()),
            Some("model-b")
        );

        // Subsequent ModelsDiscovered for sess-new preserves transferred draft model.
        let _ = state.apply_acp_event(
            AcpEvent::ModelsDiscovered {
                agent_type: Some(AgentType::Antigravity),
                session_id: Some("sess-new".into()),
                models: models.clone(),
                current_model_id: Some("model-a".into()),
            },
            350,
        );
        assert_eq!(
            state.effective_model_for_active().as_deref(),
            Some("model-b")
        );

        // Switching sessions and cancelling draft close pickers.
        state.toggle_skill_picker();
        assert!(state.skill_picker_open);
        state.select_session("s2".into());
        assert!(!state.skill_picker_open);

        assert!(state.begin_new_session_draft().is_ok());
        state.toggle_model_picker();
        assert!(state.model_picker_open);
        state.cancel_new_session_draft();
        assert!(!state.model_picker_open);

        // Installed skills scope to active session/draft workspace and workspace overrides global.
        state.set_installed_skills(vec![
            SkillInfo {
                name: "plan".into(),
                description: "global plan".into(),
                source: "slash".into(),
                path: String::new(),
                workspace_path: String::new(),
                model_binding: None,
            },
            SkillInfo {
                name: "plan".into(),
                description: "alpha plan".into(),
                source: "ws-alpha".into(),
                path: "/tmp/ws-alpha/.agents/skills/plan/SKILL.md".into(),
                workspace_path: "/tmp/ws-alpha".into(),
                model_binding: None,
            },
            SkillInfo {
                name: "beta-only".into(),
                description: "beta skill".into(),
                source: "ws-beta".into(),
                path: "/tmp/ws-beta/.agents/skills/beta-only/SKILL.md".into(),
                workspace_path: "/tmp/ws-beta".into(),
                model_binding: None,
            },
        ]);

        state.select_session("s1".into());
        let alpha_skills = state.active_skills();
        assert_eq!(alpha_skills.len(), 1);
        assert_eq!(alpha_skills[0].name, "plan");
        assert_eq!(alpha_skills[0].description, "alpha plan");

        state.select_session("s2".into());
        let beta_names: Vec<&str> = state
            .active_skills()
            .into_iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(beta_names, vec!["beta-only", "plan"]);

        // Snapshot reload preserves models, selections, skills, and picker flags.
        state.toggle_skill_picker();
        let snap_copy = state.snapshot.clone();
        state.replace_snapshot(snap_copy);
        assert_eq!(state.available_models.len(), 2);
        assert_eq!(state.default_model_id.as_deref(), Some("model-a"));
        assert_eq!(
            state
                .selected_model_by_session
                .get("sess-new")
                .map(String::as_str),
            Some("model-b")
        );
        assert_eq!(state.installed_skills.len(), 3);
        assert!(state.skill_picker_open);
    }

    #[test]
    fn auto_discovered_model_is_updated_by_subsequent_set_model_event() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![Project {
                name: "Alpha".into(),
                path: "/tmp/ws-alpha".into(),
                ..Project::default()
            }],
            ..WorkspaceSnapshot::default()
        });

        // Simulate user leaving the new-session draft before SessionCreated arrives
        // (so transferred_model is None).
        let _ = state.apply_acp_event(
            AcpEvent::SessionCreated {
                session_id: "sess-race".into(),
                workspace_path: "/tmp/ws-alpha".into(),
                project_name: "Alpha".into(),
                prompt: "hello".into(),
                attachments: Vec::new(),
            },
            100,
        );

        // 1. ModelsDiscovered from session/new reports the CLI default (Neon).
        let _ = state.apply_acp_event(
            AcpEvent::ModelsDiscovered {
                agent_type: Some(AgentType::Antigravity),
                session_id: Some("sess-race".into()),
                models: vec![
                    AgentModelInfo {
                        id: "gemini-4-neon-high".into(),
                        name: "Gemini Neon (High)".into(),
                        provider: String::new(),
                        is_default: true,
                    },
                    AgentModelInfo {
                        id: "gemini-4-helium-medium".into(),
                        name: "Gemini Helium (Medium)".into(),
                        provider: String::new(),
                        is_default: false,
                    },
                ],
                current_model_id: Some("gemini-4-neon-high".into()),
            },
            110,
        );
        assert_eq!(
            state
                .selected_model_by_session
                .get("sess-race")
                .map(String::as_str),
            Some("gemini-4-neon-high")
        );
        assert_eq!(
            state
                .synthetic_sessions
                .get("sess-race")
                .map(|s| s.model.as_str()),
            Some("gemini-4-neon-high")
        );

        // 2. Subsequent ModelsDiscovered confirming session/set_model(Helium) MUST update it.
        let _ = state.apply_acp_event(
            AcpEvent::ModelsDiscovered {
                agent_type: Some(AgentType::Antigravity),
                session_id: Some("sess-race".into()),
                models: Vec::new(),
                current_model_id: Some("gemini-4-helium-medium".into()),
            },
            120,
        );
        assert_eq!(
            state
                .selected_model_by_session
                .get("sess-race")
                .map(String::as_str),
            Some("gemini-4-helium-medium")
        );
        assert_eq!(
            state
                .synthetic_sessions
                .get("sess-race")
                .map(|s| s.model.as_str()),
            Some("gemini-4-helium-medium")
        );
        state.select_session("sess-race".into());
        assert_eq!(
            state.effective_model_for_active().as_deref(),
            Some("gemini-4-helium-medium")
        );
    }

    #[test]
    fn indirect_session_switch_closes_composer_pickers_while_same_session_preserves_them() {
        let mut s1 = make_session("s1");
        s1.project_name = "Alpha".into();
        s1.status = SessionStatus::Idle;
        s1.updated_at_ms = 100;
        s1.agent_type = AgentType::Antigravity;
        s1.workspace_path = "/tmp/ws-alpha".into();

        let mut s2 = make_session("s2");
        s2.project_name = "Beta".into();
        s2.status = SessionStatus::Running;
        s2.updated_at_ms = 200;
        s2.agent_type = AgentType::Antigravity;
        s2.workspace_path = "/tmp/ws-beta".into();

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1.clone(), s2.clone()],
            ..Default::default()
        });
        state.select_session("s1".into());

        // 1. select_project that keeps current session preserves open picker.
        state.toggle_model_picker();
        assert!(state.model_picker_open);
        state.select_project(Some("Alpha".into()));
        assert_eq!(state.selected_session_id.as_deref(), Some("s1"));
        assert!(state.model_picker_open);

        // 2. select_project that switches to another session closes open model picker.
        state.select_project(Some("Beta".into()));
        assert_eq!(state.selected_session_id.as_deref(), Some("s2"));
        assert!(!state.model_picker_open);
        assert!(!state.skill_picker_open);

        // Reset project filter and verify toggle_only_active.
        state.clear_filters();
        state.select_session("s2".into());

        // 3. toggle_only_active keeping current running session preserves open skill picker.
        state.toggle_skill_picker();
        assert!(state.skill_picker_open);
        state.toggle_only_active();
        assert_eq!(state.selected_session_id.as_deref(), Some("s2"));
        assert!(state.skill_picker_open);

        // 4. toggle_only_active switching away from an idle session closes open skill picker.
        state.toggle_only_active(); // back to all
        state.select_session("s1".into()); // s1 is Idle
        state.toggle_skill_picker();
        assert!(state.skill_picker_open);
        state.toggle_only_active(); // filters to Running -> switches to s2
        assert_eq!(state.selected_session_id.as_deref(), Some("s2"));
        assert!(!state.skill_picker_open);
        assert!(!state.model_picker_open);

        // 5. replace_snapshot keeping current session preserves open picker.
        state.clear_filters();
        state.select_session("s2".into());
        state.toggle_model_picker();
        assert!(state.model_picker_open);
        state.replace_snapshot(WorkspaceSnapshot {
            sessions: vec![s1.clone(), s2.clone()],
            ..Default::default()
        });
        assert_eq!(state.selected_session_id.as_deref(), Some("s2"));
        assert!(state.model_picker_open);

        // 6. replace_snapshot removing active session switches selection and closes open picker.
        state.replace_snapshot(WorkspaceSnapshot {
            sessions: vec![s1],
            ..Default::default()
        });
        assert_eq!(state.selected_session_id.as_deref(), Some("s1"));
        assert!(!state.model_picker_open);
        assert!(!state.skill_picker_open);
    }

    #[test]
    fn question_wizard_draft_toggle_step_validation_and_submission() {
        use agent_desk_core::questions::{AskQuestionAnswer, AskQuestionItem};

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        let questions = vec![
            AskQuestionItem {
                question: "Chọn framework?".to_string(),
                options: vec!["(Recommended) GPUI".to_string(), "Tauri".to_string()],
                is_multi_select: false,
            },
            AskQuestionItem {
                question: "Chọn tính năng?".to_string(),
                options: vec!["Push".to_string(), "Diff".to_string()],
                is_multi_select: true,
            },
            AskQuestionItem {
                question: "Ghi chú thêm?".to_string(),
                options: Vec::new(),
                is_multi_select: false,
            },
        ];

        assert!(!state.is_question_step_answered("hook-perm-1", 0));

        // Single-select switches between options and deselects when clicked twice.
        state.toggle_question_option("hook-perm-1", 0, "(Recommended) GPUI", false);
        assert!(state.is_question_step_answered("hook-perm-1", 0));
        state.toggle_question_option("hook-perm-1", 0, "Tauri", false);
        assert_eq!(
            state
                .question_drafts
                .get("hook-perm-1")
                .and_then(|d| d.selected_options.get(&0))
                .cloned(),
            Some(vec!["Tauri".to_string()])
        );
        state.toggle_question_option("hook-perm-1", 0, "Tauri", false);
        assert!(!state.is_question_step_answered("hook-perm-1", 0));

        // Re-select option on step 0, then step forward with clamping checks.
        state.toggle_question_option("hook-perm-1", 0, "(Recommended) GPUI", false);
        state.step_question("hook-perm-1", -1, questions.len());
        assert_eq!(state.question_drafts["hook-perm-1"].step_index, 0);
        state.step_question("hook-perm-1", isize::MIN, questions.len());
        assert_eq!(state.question_drafts["hook-perm-1"].step_index, 0);
        state.step_question("hook-perm-1", 1, questions.len());
        assert_eq!(state.question_drafts["hook-perm-1"].step_index, 1);

        // Multi-select toggles membership cleanly.
        state.toggle_question_option("hook-perm-1", 1, "Push", true);
        state.toggle_question_option("hook-perm-1", 1, "Diff", true);
        state.toggle_question_option("hook-perm-1", 1, "Push", true);
        assert_eq!(
            state.question_drafts["hook-perm-1"].selected_options[&1],
            vec!["Diff".to_string()]
        );

        // Step 2: whitespace custom text alone does not satisfy step answer,
        // and clamping keeps step_index inside 0..questions.len().
        state.step_question("hook-perm-1", 10, questions.len());
        assert_eq!(state.question_drafts["hook-perm-1"].step_index, 2);
        state.set_question_custom_text("hook-perm-1", 2, "   \n ".to_string());
        assert!(!state.is_question_step_answered("hook-perm-1", 2));

        let (answers, summary) = state.build_question_submission("hook-perm-1", &questions);
        assert_eq!(
            answers,
            vec![
                AskQuestionAnswer {
                    question: "Chọn framework?".to_string(),
                    selected_options: vec!["(Recommended) GPUI".to_string()],
                    custom_text: String::new(),
                    skipped: false,
                },
                AskQuestionAnswer {
                    question: "Chọn tính năng?".to_string(),
                    selected_options: vec!["Diff".to_string()],
                    custom_text: String::new(),
                    skipped: false,
                },
                AskQuestionAnswer {
                    question: "Ghi chú thêm?".to_string(),
                    selected_options: Vec::new(),
                    custom_text: String::new(),
                    skipped: true,
                },
            ]
        );
        assert_eq!(
            summary,
            "Chọn framework?: (Recommended) GPUI | Chọn tính năng?: Diff"
        );

        // Non-empty custom text marks step answered and trims in submission.
        state.set_question_custom_text("hook-perm-1", 2, "  Ưu tiên tốc độ  ".to_string());
        assert!(state.is_question_step_answered("hook-perm-1", 2));
        let (answers2, _) = state.build_question_submission("hook-perm-1", &questions);
        assert!(!answers2[2].skipped);
        assert_eq!(answers2[2].custom_text, "Ưu tiên tốc độ");

        // Zero total_steps clamps cleanly to 0 without panic.
        state.step_question("hook-perm-1", 5, 0);
        assert_eq!(state.question_drafts["hook-perm-1"].step_index, 0);
    }

    #[test]
    fn hook_permissions_lifecycle_and_auto_approve_source() {
        use agent_desk_core::auto_approve::{AutoApproveConfig, AutoApproveScope};

        let mut known = make_session("s-known");
        known.project_name = "Alpha".to_string();
        let mut synth = make_session("s-synth");
        synth.project_name = "Beta".to_string();

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![known],
            ..Default::default()
        });
        state.synthetic_sessions.insert("s-synth".into(), synth);

        let make_perm = |id: &str, sid: &str| PendingPermissionInfo {
            id: id.to_string(),
            session_id: sid.to_string(),
            tool_name: "ask_question".to_string(),
            summary: "Hỏi?".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 1000,
            questions: Vec::new(),
            parent_session_id: None,
            subagent_name: None,
        };

        // Known snapshot and synthetic sessions do NOT trigger unknown-session reload.
        assert!(!state.apply_hook_permission_requested(make_perm("hook-perm-1", "s-known")));
        assert!(!state.apply_hook_permission_requested(make_perm("hook-perm-2", "s-synth")));
        // Unknown session triggers reload signal (`true`).
        assert!(state.apply_hook_permission_requested(make_perm("hook-perm-3", "s-ide-new")));

        // Seed drafts and an ACP permission.
        state.toggle_question_option("hook-perm-1", 0, "Opt A", false);
        state.toggle_question_option("acp-perm-1", 0, "Opt B", false);
        state
            .pending_permissions
            .insert("acp-perm-1".into(), make_perm("acp-perm-1", "s-known"));

        // TurnCompleted clears ACP perm + draft for s-known, but preserves hook-perm-1 + draft.
        let _ = state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s-known".into(),
                cancelled: false,
                error: None,
            },
            2000,
        );
        assert!(!state.pending_permissions.contains_key("acp-perm-1"));
        assert!(!state.question_drafts.contains_key("acp-perm-1"));
        assert!(state.pending_permissions.contains_key("hook-perm-1"));
        assert!(state.question_drafts.contains_key("hook-perm-1"));

        // ProcessExited with ONLY hook-perm-* pending (no streaming turn, no ACP perm) is a no-op.
        let idle_exit = state.apply_acp_event(
            AcpEvent::ProcessExited {
                reason: "agy idle exit".into(),
            },
            2100,
        );
        assert_eq!(idle_exit, AcpUiEffect::default());
        assert!(state.load_error.is_none());
        assert!(state.pending_permissions.contains_key("hook-perm-1"));
        assert!(state.question_drafts.contains_key("hook-perm-1"));

        // ProcessExited DURING an active ACP turn still preserves hook-perm-* & its draft.
        state.streaming_turns.insert(
            "s-known".into(),
            StreamingTurn {
                user_prompt: "hi".into(),
                assistant_text: String::new(),
                thinking_text: String::new(),
                activity: String::new(),
                started_at_ms: 2150,
                attachments: Vec::new(),
                baseline_user_count: None,
                ..StreamingTurn::default()
            },
        );
        state
            .pending_permissions
            .insert("acp-perm-2".into(), make_perm("acp-perm-2", "s-known"));
        state.toggle_question_option("acp-perm-2", 0, "Opt C", false);
        let crash_exit = state.apply_acp_event(
            AcpEvent::ProcessExited {
                reason: "crashed".into(),
            },
            2200,
        );
        assert!(crash_exit.inbox_changed);
        assert!(!state.pending_permissions.contains_key("acp-perm-2"));
        assert!(!state.question_drafts.contains_key("acp-perm-2"));
        assert!(state.pending_permissions.contains_key("hook-perm-1"));
        assert!(state.question_drafts.contains_key("hook-perm-1"));

        // HookPermissionResolved removes both pending_permission and draft.
        state.apply_hook_permission_resolved("hook-perm-1");
        assert!(!state.pending_permissions.contains_key("hook-perm-1"));
        assert!(!state.question_drafts.contains_key("hook-perm-1"));

        // External LS permissions and their drafts survive ACP TurnCompleted & ProcessExited.
        let ls_perm_id = "perm-s-known-ls-a1b2c3d4-5-runCommand";
        state
            .pending_permissions
            .insert(ls_perm_id.into(), make_perm(ls_perm_id, "s-known"));
        state.toggle_question_option(ls_perm_id, 0, "Opt LS", false);
        state.pending_permissions.insert(
            "acp-perm-ls-check".into(),
            make_perm("acp-perm-ls-check", "s-known"),
        );
        let _ = state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s-known".into(),
                cancelled: false,
                error: None,
            },
            2250,
        );
        assert!(state.pending_permissions.contains_key(ls_perm_id));
        assert!(state.question_drafts.contains_key(ls_perm_id));
        assert!(!state.pending_permissions.contains_key("acp-perm-ls-check"));
        state.pending_permissions.insert(
            "acp-perm-ls-exit".into(),
            make_perm("acp-perm-ls-exit", "s-known"),
        );
        let _ = state.apply_acp_event(
            AcpEvent::ProcessExited {
                reason: "exited".into(),
            },
            2260,
        );
        assert!(state.pending_permissions.contains_key(ls_perm_id));
        assert!(state.question_drafts.contains_key(ls_perm_id));
        assert!(!state.pending_permissions.contains_key("acp-perm-ls-exit"));
        state.apply_hook_permission_resolved(ls_perm_id);
        assert!(!state.pending_permissions.contains_key(ls_perm_id));
        assert!(!state.question_drafts.contains_key(ls_perm_id));

        // PermissionResolved cleans up question_drafts too.
        state
            .pending_permissions
            .insert("acp-perm-3".into(), make_perm("acp-perm-3", "s-known"));
        state.toggle_question_option("acp-perm-3", 0, "Opt D", false);
        let _ = state.apply_acp_event(
            AcpEvent::PermissionResolved {
                perm_id: "acp-perm-3".into(),
                session_id: "s-known".into(),
            },
            2300,
        );
        assert!(!state.question_drafts.contains_key("acp-perm-3"));

        // effective_auto_approve_source resolves Session > Project > Global > None.
        state.auto_approve = AutoApproveConfig {
            global: true,
            projects: [("alpha".to_string(), true)].into_iter().collect(),
            sessions: [("s-known".to_string(), true)].into_iter().collect(),
        };
        assert_eq!(
            state.effective_auto_approve_source("s-known", Some("Alpha")),
            Some(AutoApproveScope::Session)
        );
        assert_eq!(
            state.effective_auto_approve_source("s-other", Some("Alpha")),
            Some(AutoApproveScope::Project)
        );
        assert_eq!(
            state.effective_auto_approve_source("s-other", Some("Gamma")),
            Some(AutoApproveScope::Global)
        );
        state.auto_approve.global = false;
        assert_eq!(
            state.effective_auto_approve_source("s-other", Some("Gamma")),
            None
        );
    }

    #[test]
    fn build_spotlight_rows_builds_empty_sections_and_ranks_vietnamese_queries() {
        let label_work = SessionLabel {
            id: "lbl-work".into(),
            name: "Công việc".into(),
            color: "blue".into(),
        };
        let label_bug = SessionLabel {
            id: "lbl-bug".into(),
            name: "Lỗi gấp".into(),
            color: "red".into(),
        };

        let mut sessions = Vec::new();
        for idx in 0..8 {
            let mut s = make_session(&format!("act-{idx}"));
            s.title = format!("Active {idx}");
            s.project_name = format!("Project {idx}");
            s.updated_at_ms = 2_000 + i64::from(idx);
            if idx == 0 {
                s.status = SessionStatus::WaitingPermission;
            } else if idx < 4 {
                s.status = SessionStatus::Running;
            } else {
                s.pinned_at_ms = Some(1_000 + i64::from(idx));
            }
            sessions.push(s);
        }
        for idx in 0..8 {
            let mut s = make_session(&format!("rec-{idx}"));
            s.title = if idx == 0 {
                "Dự án Alpha".into()
            } else {
                format!("Recent {idx}")
            };
            s.project_name = if idx == 0 {
                "Alpha".into()
            } else {
                format!("Project {idx}")
            };
            if idx == 0 {
                s.label_ids = vec!["lbl-work".into()];
            }
            s.status = SessionStatus::Idle;
            s.updated_at_ms = 1_000 + i64::from(idx);
            sessions.push(s);
        }

        let projects: Vec<Project> = (0..8)
            .map(|idx| Project {
                id: format!("p-{idx}"),
                name: format!("Project {idx}"),
                path: format!("/tmp/p-{idx}"),
                ..Project::default()
            })
            .collect();

        let state = WorkspaceState::new(WorkspaceSnapshot {
            projects,
            labels: vec![label_work, label_bug],
            sessions,
            ..WorkspaceSnapshot::default()
        });

        let empty_rows = build_spotlight_rows(&state, false, true, "   ");
        let headers: Vec<&str> = empty_rows
            .iter()
            .filter_map(|row| match row {
                SpotlightRow::SectionHeader(title) => Some(title.as_str()),
                SpotlightRow::Item(_) => None,
            })
            .collect();
        assert_eq!(
            headers,
            vec!["Active & Pinned", "Recent", "Projects", "Quick Actions"]
        );

        let mut counts_by_section: Vec<usize> = Vec::new();
        for row in &empty_rows {
            match row {
                SpotlightRow::SectionHeader(_) => counts_by_section.push(0),
                SpotlightRow::Item(_) => {
                    if let Some(last) = counts_by_section.last_mut() {
                        *last += 1;
                    }
                }
            }
        }
        assert_eq!(counts_by_section, vec![6, 6, 6, 27]);

        // Ensure quick actions contain all 27 expected SpotlightActionKind variants.
        let action_kinds: Vec<SpotlightActionKind> = empty_rows
            .iter()
            .filter_map(|row| match row.as_item() {
                Some(SpotlightItem {
                    kind: SpotlightItemKind::Action { action },
                    ..
                }) => Some(*action),
                _ => None,
            })
            .collect();
        assert_eq!(
            action_kinds,
            vec![
                SpotlightActionKind::NewSession,
                SpotlightActionKind::ReloadWorkspace,
                SpotlightActionKind::ToggleSidebar,
                SpotlightActionKind::ToggleKeepAwake,
                SpotlightActionKind::ToggleGlobalAutoApprove,
                SpotlightActionKind::OpenRemoteAccess,
                SpotlightActionKind::OpenShortcuts,
                SpotlightActionKind::OpenProjectManager,
                SpotlightActionKind::CleanIdleProjects,
                SpotlightActionKind::OpenActiveProjectInEditor,
                SpotlightActionKind::OpenActiveProjectInFinder,
                SpotlightActionKind::OpenFeatures,
                SpotlightActionKind::NewFeature,
                SpotlightActionKind::OpenPullRequests,
                SpotlightActionKind::OpenGitAccounts,
                SpotlightActionKind::RefreshPullRequests,
                SpotlightActionKind::OpenExtensionsSubagents,
                SpotlightActionKind::OpenExtensionsSkills,
                SpotlightActionKind::OpenExtensionsMcp,
                SpotlightActionKind::OpenExtensionsScripts,
                SpotlightActionKind::RescanExtensions,
                SpotlightActionKind::ToggleVoiceMode,
                SpotlightActionKind::ToggleVoiceListening,
                SpotlightActionKind::OpenVoiceSettings,
                SpotlightActionKind::OpenScripts,
                SpotlightActionKind::StopVoiceSpeaking,
                SpotlightActionKind::ReplayVoiceAnnouncement,
            ]
        );

        let feature_rows = build_spotlight_rows(&state, false, false, "tao feature");
        assert!(feature_rows.iter().any(|row| matches!(
            row.as_item(),
            Some(SpotlightItem {
                kind: SpotlightItemKind::Action {
                    action: SpotlightActionKind::NewFeature
                },
                ..
            })
        )));
        let tinh_nang_rows = build_spotlight_rows(&state, false, false, "tinh nang");
        assert!(tinh_nang_rows.iter().any(|row| matches!(
            row.as_item(),
            Some(SpotlightItem {
                kind: SpotlightItemKind::Action {
                    action: SpotlightActionKind::OpenFeatures
                },
                ..
            })
        )));

        // Query "du an" matches Vietnamese session "Dự án Alpha".
        let du_an_rows = build_spotlight_rows(&state, false, false, "du an");
        assert!(du_an_rows.iter().any(|row| matches!(
            row.as_item(),
            Some(SpotlightItem {
                kind: SpotlightItemKind::Session { session_id, .. },
                ..
            }) if session_id == "rec-0"
        )));

        // Query "listening" finds ToggleVoiceListening action with the English title.
        let listen_rows = build_spotlight_rows(&state, false, false, "listening");
        assert!(listen_rows.iter().any(|row| matches!(
            row.as_item(),
            Some(SpotlightItem {
                title,
                kind: SpotlightItemKind::Action {
                    action: SpotlightActionKind::ToggleVoiceListening
                },
                ..
            }) if title == "Voice: Start / Stop Listening"
        )));

        // Query "cong viec" matches BOTH Label("Công việc") and Session("Dự án Alpha") attached to it,
        // sorted descending by Spotlight score (direct Label match ranks above secondary Session label match).
        let label_rows = build_spotlight_rows(&state, false, false, "cong viec");
        let matched_items: Vec<&SpotlightItem> = label_rows
            .iter()
            .filter_map(SpotlightRow::as_item)
            .collect();
        assert!(matched_items.iter().any(|item| matches!(
            &item.kind,
            SpotlightItemKind::Label { label_id, .. } if label_id == "lbl-work"
        )));
        assert!(matched_items.iter().any(|item| matches!(
            &item.kind,
            SpotlightItemKind::Session { session_id, .. } if session_id == "rec-0"
        )));
        for pair in matched_items.windows(2) {
            assert!(
                pair[0].score >= pair[1].score,
                "expected descending scores: {} >= {}",
                pair[0].score,
                pair[1].score
            );
        }
        assert!(matches!(
            matched_items[0].kind,
            SpotlightItemKind::Label { ref label_id, .. } if label_id == "lbl-work"
        ));
    }

    #[test]
    fn spotlight_selection_skips_headers_and_modals_close_popovers() {
        let mut s1 = make_session("s1");
        s1.title = "Active".into();
        s1.status = SessionStatus::Running;
        let mut s2 = make_session("s2");
        s2.title = "Recent".into();
        s2.status = SessionStatus::Idle;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![Project {
                id: "p1".into(),
                name: "Alpha".into(),
                ..Project::default()
            }],
            sessions: vec![s1, s2],
            ..WorkspaceSnapshot::default()
        });

        state.model_picker_open = true;
        state.skill_picker_open = true;
        state.toggle_header_popover(ActiveHeaderPopover::Lifecycle);
        assert_eq!(state.active_header_popover, ActiveHeaderPopover::Lifecycle);
        assert!(!state.model_picker_open);
        assert!(!state.skill_picker_open);
        state.metadata_error = Some("stale popover error".into());
        state.close_header_popover();
        assert_eq!(state.active_header_popover, ActiveHeaderPopover::None);
        assert_eq!(state.metadata_error, None);

        state.toggle_header_popover(ActiveHeaderPopover::Labels);
        assert_eq!(state.active_header_popover, ActiveHeaderPopover::Labels);
        state.metadata_error = Some("too many labels".into());
        state.toggle_header_popover(ActiveHeaderPopover::Labels);
        assert_eq!(state.active_header_popover, ActiveHeaderPopover::None);
        assert_eq!(state.metadata_error, None);

        // LabelManager modal resets LabelFormState and allows edit + two-step delete transitions.
        let sample_label = SessionLabel {
            id: "lbl-1".into(),
            name: "Bug".into(),
            color: "red".into(),
        };
        state.open_modal(ActiveModal::LabelManager);
        assert_eq!(state.active_modal, ActiveModal::LabelManager);
        assert_eq!(state.active_header_popover, ActiveHeaderPopover::None);
        state.label_form.start_edit(&sample_label);
        assert_eq!(state.label_form.editing_label_id.as_deref(), Some("lbl-1"));
        assert_eq!(state.label_form.color.as_deref(), Some("red"));
        state.label_form.request_delete("lbl-1".into());
        assert_eq!(
            state.label_form.pending_delete_label_id.as_deref(),
            Some("lbl-1")
        );
        state.label_form.cancel_delete();
        assert_eq!(state.label_form.pending_delete_label_id, None);

        state.model_picker_open = true;
        state.skill_picker_open = true;
        state.open_modal(ActiveModal::Spotlight);
        assert_eq!(state.active_modal, ActiveModal::Spotlight);
        assert!(!state.model_picker_open);
        assert!(!state.skill_picker_open);
        assert_eq!(state.active_header_popover, ActiveHeaderPopover::None);

        state.refresh_spotlight(false, false, "");
        let first_idx = state
            .spotlight
            .selected_row_index
            .expect("first selectable item");
        assert!(matches!(
            state.spotlight.rows[first_idx],
            SpotlightRow::Item(_)
        ));
        assert!(state.active_spotlight_item().is_some());

        let selectable_count = state
            .spotlight
            .rows
            .iter()
            .filter(|row| row.is_selectable())
            .count();
        assert!(selectable_count >= 3);

        // Wrapping backwards from the first item jumps directly to the last selectable item.
        state.move_spotlight_selection(-1);
        let last_idx = state
            .spotlight
            .selected_row_index
            .expect("wrapped to last item");
        assert!(last_idx > first_idx);
        assert!(matches!(
            state.spotlight.rows[last_idx],
            SpotlightRow::Item(_)
        ));

        // Wrapping forward from last returns to first, skipping all section headers along the way.
        state.move_spotlight_selection(1);
        assert_eq!(state.spotlight.selected_row_index, Some(first_idx));

        for _ in 0..selectable_count {
            state.move_spotlight_selection(1);
            let idx = state
                .spotlight
                .selected_row_index
                .expect("selection stays on an Item");
            assert!(
                matches!(state.spotlight.rows[idx], SpotlightRow::Item(_)),
                "selection landed on SectionHeader at index {idx}"
            );
        }
        assert_eq!(state.spotlight.selected_row_index, Some(first_idx));

        // Empty search results clear selection safely.
        state.refresh_spotlight(false, false, "khong-khop-ket-qua-nao");
        assert_eq!(state.spotlight.selected_row_index, None);
        assert!(state.active_spotlight_item().is_none());
        state.move_spotlight_selection(1);
        state.move_spotlight_selection(-1);
        assert_eq!(state.spotlight.selected_row_index, None);

        state.close_modal();
        assert_eq!(state.active_modal, ActiveModal::None);
    }

    #[test]
    fn open_modal_closes_notification_center_popover() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.notification_center.open = true;
        state.open_modal(ActiveModal::Settings);
        assert_eq!(state.active_modal, ActiveModal::Settings);
        assert!(!state.notification_center.open);
    }

    #[test]
    fn prune_deleted_session_clears_all_session_caches_and_reselects_next() {
        let mut s1 = make_session("s1");
        s1.title = "Session 1".into();
        s1.updated_at_ms = 200;
        let mut s2 = make_session("s2");
        s2.title = "Session 2".into();
        s2.updated_at_ms = 100;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1.clone(), s2],
            ..WorkspaceSnapshot::default()
        });
        assert_eq!(state.selected_session_id.as_deref(), Some("s1"));

        state.synthetic_sessions.insert("s1".into(), s1);
        state.set_messages("s1".into(), vec![make_message("m1", "s1", 1)]);
        state.set_messages("s2".into(), vec![make_message("m2", "s2", 1)]);
        state.begin_diff_summary_load("s1");
        state.begin_diff_summary_load("s2");
        state.enqueue_prompt("s1", "q1".into(), None);
        state.enqueue_prompt("s2", "q2".into(), None);
        assert_eq!(
            state.queued_session_ids(),
            HashSet::from(["s1".to_string(), "s2".to_string()])
        );

        state.pending_permissions.insert(
            "perm-1".into(),
            PendingPermissionInfo {
                id: "perm-1".into(),
                session_id: "s1".into(),
                tool_name: "bash".into(),
                summary: "ls".into(),
                args_json: "{}".into(),
                created_at_ms: 100,
                questions: Vec::new(),
                parent_session_id: None,
                subagent_name: None,
            },
        );
        state.pending_permissions.insert(
            "perm-2".into(),
            PendingPermissionInfo {
                id: "perm-2".into(),
                session_id: "s2".into(),
                tool_name: "bash".into(),
                summary: "pwd".into(),
                args_json: "{}".into(),
                created_at_ms: 100,
                questions: Vec::new(),
                parent_session_id: None,
                subagent_name: None,
            },
        );
        state.toggle_question_option("perm-1", 0, "A", false);
        state.toggle_question_option("perm-2", 0, "B", false);
        state.session_errors.insert("s1".into(), "err1".into());
        state.session_errors.insert("s2".into(), "err2".into());
        state
            .selected_model_by_session
            .insert("s1".into(), "m-a".into());
        state
            .selected_model_by_session
            .insert("s2".into(), "m-b".into());
        state.inline_rename = Some(InlineRenameState {
            session_id: "s1".into(),
            submitting: false,
        });
        state.open_modal(ActiveModal::DeleteSessionConfirm {
            session_id: "s1".into(),
        });

        state.prune_deleted_session("s1");

        assert!(!state.snapshot.sessions.iter().any(|s| s.id == "s1"));
        assert!(!state.synthetic_sessions.contains_key("s1"));
        assert!(!state.messages_by_session.contains_key("s1"));
        assert!(!state.diff_by_session.contains_key("s1"));
        assert!(!state.queued_prompts.contains_key("s1"));
        assert!(!state.pending_permissions.contains_key("perm-1"));
        assert!(!state.question_drafts.contains_key("perm-1"));
        assert!(!state.session_errors.contains_key("s1"));
        assert!(!state.selected_model_by_session.contains_key("s1"));
        assert_eq!(state.inline_rename, None);
        assert_eq!(state.active_modal, ActiveModal::None);
        assert_eq!(state.selected_session_id.as_deref(), Some("s2"));
        assert_eq!(
            state.queued_session_ids(),
            HashSet::from(["s2".to_string()])
        );

        // Unrelated session caches remain intact.
        assert!(state.messages_by_session.contains_key("s2"));
        assert!(state.diff_by_session.contains_key("s2"));
        assert!(state.queued_prompts.contains_key("s2"));
        assert!(state.pending_permissions.contains_key("perm-2"));
        assert!(state.question_drafts.contains_key("perm-2"));
        assert!(state.session_errors.contains_key("s2"));
        assert!(state.selected_model_by_session.contains_key("s2"));
    }

    #[test]
    fn replace_snapshot_clears_removed_selected_label_and_applies_synthetic_overrides() {
        use agent_desk_core::metadata::{StateOverrides, TitleOverride};

        let label_one = SessionLabel {
            id: "lbl-1".into(),
            name: "Nhãn 1".into(),
            color: "blue".into(),
        };
        let label_two = SessionLabel {
            id: "lbl-2".into(),
            name: "Nhãn 2".into(),
            color: "green".into(),
        };

        let mut s1 = make_session("s1");
        s1.label_ids = vec!["lbl-1".into()];
        let mut s2 = make_session("s2");
        s2.label_ids = vec!["lbl-2".into()];

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            labels: vec![label_one, label_two.clone()],
            sessions: vec![s1, s2.clone()],
            ..WorkspaceSnapshot::default()
        });
        state.toggle_label("lbl-1".into());
        assert_eq!(state.selected_label_id.as_deref(), Some("lbl-1"));
        state.open_modal(ActiveModal::MoveProject {
            session_id: "s1".into(),
        });

        // Snapshot reload without lbl-1 or s1 clears selected_label_id and closes stale session modal.
        state.replace_snapshot(WorkspaceSnapshot {
            labels: vec![label_two],
            sessions: vec![s2],
            ..WorkspaceSnapshot::default()
        });
        assert_eq!(state.selected_label_id, None);
        assert_eq!(state.active_modal, ActiveModal::None);
        assert_eq!(state.selected_session_id.as_deref(), Some("s2"));

        // Create a synthetic session via ACP and apply StateOverrides directly.
        let _ = state.apply_acp_event(
            AcpEvent::SessionCreated {
                session_id: "s-synth".into(),
                workspace_path: "/tmp/alpha".into(),
                project_name: "Alpha".into(),
                prompt: "Tiêu đề gốc".into(),
                attachments: Vec::new(),
            },
            5000,
        );
        let mut overrides = StateOverrides::default();
        overrides
            .session_titles
            .insert("s-synth".into(), TitleOverride::Set("Tiêu đề mới".into()));
        overrides.session_pins.insert("s-synth".into(), Some(7777));
        overrides
            .session_lifecycles
            .insert("s-synth".into(), Some(SessionLifecycleState::OnHold));
        overrides
            .session_labels
            .insert("s-synth".into(), vec!["lbl-2".into(), "lbl-deleted".into()]);

        state.apply_state_overrides_to_synthetics(&overrides);
        let synth = state
            .synthetic_sessions
            .get("s-synth")
            .expect("synthetic session exists");
        assert_eq!(synth.title, "Tiêu đề mới");
        assert_eq!(synth.pinned_at_ms, Some(7777));
        assert_eq!(synth.lifecycle_state, Some(SessionLifecycleState::OnHold));
        assert_eq!(synth.label_ids, vec!["lbl-2".to_string()]);
        let snap_synth = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "s-synth")
            .expect("snapshot contains updated synthetic");
        assert_eq!(snap_synth.title, "Tiêu đề mới");
        assert_eq!(snap_synth.pinned_at_ms, Some(7777));
        assert_eq!(
            snap_synth.lifecycle_state,
            Some(SessionLifecycleState::OnHold)
        );
        assert_eq!(snap_synth.label_ids, vec!["lbl-2".to_string()]);

        // Clearing title override restores original synthetic base title.
        overrides
            .session_titles
            .insert("s-synth".into(), TitleOverride::Cleared);
        state.apply_state_overrides_to_synthetics(&overrides);
        assert_eq!(
            state.synthetic_sessions["s-synth"].title,
            "Tiêu đề gốc".to_string()
        );

        // Tombstone in deleted_sessions removes synthetic session completely via replace_snapshot_with_overrides.
        overrides.deleted_sessions.insert("s-synth".into());
        state.replace_snapshot_with_overrides(
            WorkspaceSnapshot {
                labels: vec![SessionLabel {
                    id: "lbl-2".into(),
                    name: "Nhãn 2".into(),
                    color: "green".into(),
                }],
                sessions: vec![make_session("s2")],
                ..WorkspaceSnapshot::default()
            },
            Some(&overrides),
        );
        assert!(!state.synthetic_sessions.contains_key("s-synth"));
        assert!(!state.snapshot.sessions.iter().any(|s| s.id == "s-synth"));
        assert_eq!(state.selected_session_id.as_deref(), Some("s2"));
    }

    #[test]
    fn spotlight_session_project_and_label_jumps_clear_incompatible_filters() {
        let mut s_alpha_1 = make_session("s-alpha-1");
        s_alpha_1.project_name = "Alpha".into();
        s_alpha_1.lifecycle_state = Some(SessionLifecycleState::OnHold);
        s_alpha_1.label_ids = vec!["lbl-1".into()];
        s_alpha_1.status = SessionStatus::Running;
        s_alpha_1.updated_at_ms = 300;

        let mut s_alpha_2 = make_session("s-alpha-2");
        s_alpha_2.project_name = "Alpha".into();
        s_alpha_2.lifecycle_state = Some(SessionLifecycleState::OnHold);
        s_alpha_2.label_ids = vec!["lbl-1".into()];
        s_alpha_2.status = SessionStatus::Running;
        s_alpha_2.updated_at_ms = 250;

        let mut s_beta = make_session("s-beta");
        s_beta.project_name = "Beta".into();
        s_beta.lifecycle_state = Some(SessionLifecycleState::Active);
        s_beta.label_ids = vec!["lbl-2".into()];
        s_beta.status = SessionStatus::Idle;
        s_beta.updated_at_ms = 200;

        let labels = vec![
            SessionLabel {
                id: "lbl-1".into(),
                name: "Label 1".into(),
                color: "blue".into(),
            },
            SessionLabel {
                id: "lbl-2".into(),
                name: "Label 2".into(),
                color: "green".into(),
            },
        ];

        let snapshot = WorkspaceSnapshot {
            labels: labels.clone(),
            sessions: vec![s_alpha_1.clone(), s_alpha_2.clone(), s_beta.clone()],
            ..WorkspaceSnapshot::default()
        };
        let mut state = WorkspaceState::new(snapshot.clone());

        // Apply narrow filters matching s-alpha-1 and s-alpha-2, hiding s-beta.
        state.select_project(Some("Alpha".into()));
        state.toggle_lifecycle(SessionLifecycleState::OnHold);
        state.toggle_label("lbl-1".into());
        state.toggle_only_active();
        assert_eq!(state.selected_session_id.as_deref(), Some("s-alpha-1"));

        // Selecting a session already visible under active filters keeps those filters intact.
        state.select_session_from_spotlight("s-alpha-2");
        assert_eq!(state.selected_session_id.as_deref(), Some("s-alpha-2"));
        assert_eq!(state.selected_project.as_deref(), Some("Alpha"));
        assert_eq!(
            state.selected_lifecycle,
            Some(SessionLifecycleState::OnHold)
        );
        assert_eq!(state.selected_label_id.as_deref(), Some("lbl-1"));
        assert!(state.only_active);

        // Selecting a hidden session clears incompatible filters and survives snapshot reload.
        state.select_session_from_spotlight("s-beta");
        assert_eq!(state.selected_session_id.as_deref(), Some("s-beta"));
        assert_eq!(state.selected_project, None);
        assert_eq!(state.selected_lifecycle, None);
        assert_eq!(state.selected_label_id, None);
        assert!(!state.only_active);
        assert!(
            state
                .filtered_sessions()
                .iter()
                .any(|session| session.id == "s-beta")
        );
        state.replace_snapshot_with_overrides(snapshot, Some(&StateOverrides::default()));
        assert_eq!(state.selected_session_id.as_deref(), Some("s-beta"));

        // Selecting a Project from Spotlight clears competing filters.
        state.toggle_lifecycle(SessionLifecycleState::OnHold);
        state.toggle_label("lbl-2".into());
        state.toggle_only_active();
        state.select_project_from_spotlight("Alpha");
        assert_eq!(state.selected_project.as_deref(), Some("Alpha"));
        assert_eq!(state.selected_lifecycle, None);
        assert_eq!(state.selected_label_id, None);
        assert!(!state.only_active);
        assert_eq!(state.selected_session_id.as_deref(), Some("s-alpha-1"));
        assert_eq!(state.filtered_sessions().len(), 2);

        // Selecting a Label from Spotlight clears competing filters.
        state.toggle_lifecycle(SessionLifecycleState::OnHold);
        state.toggle_only_active();
        state.select_label_from_spotlight("lbl-2");
        assert_eq!(state.selected_label_id.as_deref(), Some("lbl-2"));
        assert_eq!(state.selected_project, None);
        assert_eq!(state.selected_lifecycle, None);
        assert!(!state.only_active);
        assert_eq!(state.selected_session_id.as_deref(), Some("s-beta"));
        assert_eq!(state.filtered_sessions().len(), 1);
    }

    #[test]
    fn replace_snapshot_with_overrides_prunes_remotely_deleted_disk_session_caches() {
        let mut s_disk_1 = make_session("s-disk-1");
        s_disk_1.title = "Disk 1".into();
        s_disk_1.updated_at_ms = 200;
        let mut s_disk_2 = make_session("s-disk-2");
        s_disk_2.title = "Disk 2".into();
        s_disk_2.updated_at_ms = 100;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s_disk_1, s_disk_2.clone()],
            ..WorkspaceSnapshot::default()
        });
        assert_eq!(state.selected_session_id.as_deref(), Some("s-disk-1"));
        assert!(state.synthetic_sessions.is_empty());

        state.set_messages("s-disk-1".into(), vec![make_message("m1", "s-disk-1", 1)]);
        state.begin_diff_summary_load("s-disk-1");
        state.begin_diff_summary_load("s-disk-2");
        state.enqueue_prompt("s-disk-1", "follow up 1".into(), None);
        state.enqueue_prompt("s-disk-2", "follow up 2".into(), None);
        state
            .selected_model_by_session
            .insert("s-disk-1".into(), "model-1".into());
        state
            .selected_model_by_session
            .insert("s-disk-2".into(), "model-2".into());
        state
            .session_errors
            .insert("s-disk-1".into(), "err-1".into());
        state
            .session_errors
            .insert("s-disk-2".into(), "err-2".into());
        state.pending_permissions.insert(
            "perm-d1".into(),
            PendingPermissionInfo {
                id: "perm-d1".into(),
                session_id: "s-disk-1".into(),
                tool_name: "bash".into(),
                summary: "ls".into(),
                args_json: "{}".into(),
                created_at_ms: 100,
                questions: Vec::new(),
                parent_session_id: None,
                subagent_name: None,
            },
        );
        state.pending_permissions.insert(
            "perm-d2".into(),
            PendingPermissionInfo {
                id: "perm-d2".into(),
                session_id: "s-disk-2".into(),
                tool_name: "bash".into(),
                summary: "pwd".into(),
                args_json: "{}".into(),
                created_at_ms: 100,
                questions: Vec::new(),
                parent_session_id: None,
                subagent_name: None,
            },
        );
        state.toggle_question_option("perm-d1", 0, "Yes", false);
        state.toggle_question_option("perm-d2", 0, "No", false);
        state
            .question_drafts
            .insert("s-disk-1".into(), QuestionWizardDraft::default());

        let mut overrides = StateOverrides::default();
        overrides.deleted_sessions.insert("s-disk-1".into());

        state.replace_snapshot_with_overrides(
            WorkspaceSnapshot {
                sessions: vec![s_disk_2],
                ..WorkspaceSnapshot::default()
            },
            Some(&overrides),
        );

        assert!(!state.snapshot.sessions.iter().any(|s| s.id == "s-disk-1"));
        assert!(!state.queued_prompts.contains_key("s-disk-1"));
        assert!(!state.selected_model_by_session.contains_key("s-disk-1"));
        assert!(!state.pending_permissions.contains_key("perm-d1"));
        assert!(!state.question_drafts.contains_key("perm-d1"));
        assert!(!state.question_drafts.contains_key("s-disk-1"));
        assert!(!state.session_errors.contains_key("s-disk-1"));
        assert!(!state.diff_by_session.contains_key("s-disk-1"));
        assert!(!state.messages_by_session.contains_key("s-disk-1"));
        assert_eq!(state.selected_session_id.as_deref(), Some("s-disk-2"));
        assert_eq!(
            state.queued_session_ids(),
            HashSet::from(["s-disk-2".to_string()])
        );

        // Unrelated disk session caches remain intact.
        assert!(state.queued_prompts.contains_key("s-disk-2"));
        assert!(state.selected_model_by_session.contains_key("s-disk-2"));
        assert!(state.pending_permissions.contains_key("perm-d2"));
        assert!(state.question_drafts.contains_key("perm-d2"));
        assert!(state.session_errors.contains_key("s-disk-2"));
        assert!(state.diff_by_session.contains_key("s-disk-2"));
    }

    #[test]
    fn thread_partitioning_promotes_parent_with_running_or_pinned_child_and_handles_collapse() {
        let mut p_run = make_session("p-run");
        p_run.project_name = "Alpha".into();
        p_run.status = SessionStatus::Idle;
        p_run.lifecycle_state = Some(SessionLifecycleState::Active);
        p_run.updated_at_ms = 100;

        let mut c_run = make_session("c-run");
        c_run.project_name = "Alpha".into();
        c_run.parent_session_id = "p-run".into();
        c_run.status = SessionStatus::Running;
        c_run.lifecycle_state = Some(SessionLifecycleState::OnHold);
        c_run.label_ids = vec!["lbl-bug".into()];
        c_run.updated_at_ms = 400;

        let mut p_pin = make_session("p-pin");
        p_pin.project_name = "Alpha".into();
        p_pin.status = SessionStatus::Idle;
        p_pin.pinned_at_ms = None;
        p_pin.updated_at_ms = 150;

        let mut c_pin = make_session("c-pin");
        c_pin.project_name = "Alpha".into();
        c_pin.parent_session_id = "p-pin".into();
        c_pin.status = SessionStatus::Idle;
        c_pin.pinned_at_ms = Some(900);
        c_pin.updated_at_ms = 160;

        let mut p_rec = make_session("p-rec");
        p_rec.project_name = "Alpha".into();
        p_rec.status = SessionStatus::Idle;
        p_rec.updated_at_ms = 200;

        let snapshot = WorkspaceSnapshot {
            labels: vec![SessionLabel {
                id: "lbl-bug".into(),
                name: "Bug".into(),
                color: "red".into(),
            }],
            sessions: vec![
                p_run.clone(),
                c_run.clone(),
                p_pin.clone(),
                c_pin.clone(),
                p_rec.clone(),
            ],
            ..WorkspaceSnapshot::default()
        };

        let mut state = WorkspaceState::new(snapshot);
        state.select_session("p-rec".into());

        // Partitioned sessions promote parent+child together into Pinned and Active.
        let part = state.partitioned_sessions();
        let pinned_ids: Vec<&str> = part.pinned.iter().map(|s| s.id.as_str()).collect();
        let active_ids: Vec<&str> = part.active.iter().map(|s| s.id.as_str()).collect();
        let recent_ids: Vec<&str> = part.recent.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(pinned_ids, vec!["p-pin", "c-pin"]);
        assert_eq!(active_ids, vec!["p-run", "c-run"]);
        assert_eq!(recent_ids, vec!["p-rec"]);

        // Inbox rows emit parent (is_child: false, child_count: 1) followed by child (is_child: true).
        let rows = state.build_inbox_rows();
        let session_rows: Vec<(&str, &str, bool, usize, bool)> = rows
            .iter()
            .filter_map(|row| match row {
                InboxRow::Session {
                    section_prefix,
                    session_index,
                    is_child,
                    child_count,
                    children_collapsed,
                } => Some((
                    *section_prefix,
                    state.snapshot.sessions[*session_index].id.as_str(),
                    *is_child,
                    *child_count,
                    *children_collapsed,
                )),
                InboxRow::SectionHeader { .. } | InboxRow::ShowMore { .. } => None,
            })
            .collect();
        assert_eq!(
            session_rows,
            vec![
                ("pin", "p-pin", false, 1, false),
                ("pin", "c-pin", true, 0, false),
                ("act", "p-run", false, 1, false),
                ("act", "c-run", true, 0, false),
                ("rec", "p-rec", false, 0, false),
            ]
        );

        // Collapsing p-run hides c-run while p-rec is selected.
        state.toggle_parent_collapsed("p-run");
        let collapsed_rows: Vec<(&str, bool, usize, bool)> = state
            .build_inbox_rows()
            .iter()
            .filter_map(|row| match row {
                InboxRow::Session {
                    session_index,
                    is_child,
                    child_count,
                    children_collapsed,
                    ..
                } => Some((
                    state.snapshot.sessions[*session_index].id.as_str(),
                    *is_child,
                    *child_count,
                    *children_collapsed,
                )),
                InboxRow::SectionHeader { .. } | InboxRow::ShowMore { .. } => None,
            })
            .collect();
        assert_eq!(
            collapsed_rows,
            vec![
                ("p-pin", false, 1, false),
                ("c-pin", true, 0, false),
                ("p-run", false, 1, true),
                ("p-rec", false, 0, false),
            ]
        );

        // Selecting c-run auto-expands p-run even though collapsed_parent_ids contains "p-run".
        state.select_session("c-run".into());
        let auto_expanded: Vec<(&str, bool, bool)> = state
            .build_inbox_rows()
            .iter()
            .filter_map(|row| match row {
                InboxRow::Session {
                    session_index,
                    is_child,
                    children_collapsed,
                    ..
                } => Some((
                    state.snapshot.sessions[*session_index].id.as_str(),
                    *is_child,
                    *children_collapsed,
                )),
                InboxRow::SectionHeader { .. } | InboxRow::ShowMore { .. } => None,
            })
            .collect();
        assert!(auto_expanded.contains(&("p-run", false, false)));
        assert!(auto_expanded.contains(&("c-run", true, false)));

        // Lifecycle filter matching only child promotes c-run to top-level (is_child == false).
        state.toggle_lifecycle(SessionLifecycleState::OnHold);
        let lc_rows: Vec<(&str, bool, usize)> = state
            .build_inbox_rows()
            .iter()
            .filter_map(|row| match row {
                InboxRow::Session {
                    session_index,
                    is_child,
                    child_count,
                    ..
                } => Some((
                    state.snapshot.sessions[*session_index].id.as_str(),
                    *is_child,
                    *child_count,
                )),
                InboxRow::SectionHeader { .. } | InboxRow::ShowMore { .. } => None,
            })
            .collect();
        assert_eq!(lc_rows, vec![("c-run", false, 0)]);

        // Label filter matching only child promotes c-run to top-level as well.
        state.toggle_lifecycle(SessionLifecycleState::OnHold);
        state.toggle_label("lbl-bug".into());
        let lbl_rows: Vec<(&str, bool, usize)> = state
            .build_inbox_rows()
            .iter()
            .filter_map(|row| match row {
                InboxRow::Session {
                    session_index,
                    is_child,
                    child_count,
                    ..
                } => Some((
                    state.snapshot.sessions[*session_index].id.as_str(),
                    *is_child,
                    *child_count,
                )),
                InboxRow::SectionHeader { .. } | InboxRow::ShowMore { .. } => None,
            })
            .collect();
        assert_eq!(lbl_rows, vec![("c-run", false, 0)]);

        // only_active matching only child promotes c-run to top-level.
        state.clear_filters();
        state.toggle_only_active();
        let active_only_rows: Vec<(&str, bool)> = state
            .build_inbox_rows()
            .iter()
            .filter_map(|row| match row {
                InboxRow::Session {
                    session_index,
                    is_child,
                    ..
                } => Some((
                    state.snapshot.sessions[*session_index].id.as_str(),
                    *is_child,
                )),
                InboxRow::SectionHeader { .. } | InboxRow::ShowMore { .. } => None,
            })
            .collect();
        assert_eq!(active_only_rows, vec![("c-run", false)]);
    }

    #[test]
    fn group_filter_keeps_grouped_roots_and_their_children_and_clears_when_removed() {
        use agent_desk_core::metadata::StateOverrides;
        use agent_desk_core::models::SessionGroup;

        let proj_alpha = Project {
            id: "p-alpha".into(),
            name: "Alpha".into(),
            path: "/tmp/alpha".into(),
            ..Project::default()
        };
        let proj_beta = Project {
            id: "p-beta".into(),
            name: "Beta".into(),
            path: "/tmp/beta".into(),
            ..Project::default()
        };
        let grp_sprint = SessionGroup {
            id: "grp-1".into(),
            project_id: "p-alpha".into(),
            name: "Sprint 1".into(),
        };
        let grp_other = SessionGroup {
            id: "grp-2".into(),
            project_id: "p-beta".into(),
            name: "Beta Group".into(),
        };

        let mut root_in_grp = make_session("root-1");
        root_in_grp.project_name = "Alpha".into();
        root_in_grp.workspace_path = "/tmp/alpha".into();
        root_in_grp.group_id = "grp-1".into();
        root_in_grp.updated_at_ms = 300;

        let mut child_in_grp = make_session("child-1");
        child_in_grp.project_name = "Alpha".into();
        child_in_grp.workspace_path = "/tmp/alpha".into();
        child_in_grp.parent_session_id = "root-1".into();
        child_in_grp.updated_at_ms = 250;

        let mut root_ungrouped = make_session("root-2");
        root_ungrouped.project_name = "Alpha".into();
        root_ungrouped.workspace_path = "/tmp/alpha".into();
        root_ungrouped.updated_at_ms = 200;

        let mut beta_sess = make_session("beta-1");
        beta_sess.project_name = "Beta".into();
        beta_sess.workspace_path = "/tmp/beta".into();
        beta_sess.group_id = "grp-2".into();
        beta_sess.updated_at_ms = 100;

        let snapshot = WorkspaceSnapshot {
            projects: vec![proj_alpha.clone(), proj_beta.clone()],
            groups: vec![grp_sprint.clone(), grp_other.clone()],
            sessions: vec![
                root_in_grp.clone(),
                child_in_grp.clone(),
                root_ungrouped.clone(),
                beta_sess.clone(),
            ],
            ..WorkspaceSnapshot::default()
        };

        let mut state = WorkspaceState::new(snapshot.clone());
        assert_eq!(
            state
                .groups_for_project_name("alpha")
                .into_iter()
                .map(|g| g.id.as_str())
                .collect::<Vec<_>>(),
            vec!["grp-1"]
        );
        assert_eq!(
            state.resolve_project_id_for_name("ALPHA").as_deref(),
            Some("p-alpha")
        );

        state.select_project(Some("Alpha".into()));
        state.select_group(Some("grp-1".into()));
        assert!(state.has_active_filters());
        let filtered_ids: Vec<&str> = state
            .filtered_sessions()
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(filtered_ids, vec!["root-1", "child-1"]);

        // Switching to another project clears selected_group_id.
        state.select_project(Some("Beta".into()));
        assert_eq!(state.selected_group_id, None);

        // Removing the selected group in replace_snapshot_with_overrides resets selected_group_id.
        state.select_project(Some("Alpha".into()));
        state.select_group(Some("grp-1".into()));
        state.open_modal(ActiveModal::GroupManager {
            project_id: "p-alpha".into(),
        });
        state.group_form.start_edit(&grp_sprint, ["root-1".into()]);
        state.group_form.request_delete("grp-1".into());

        let mut overrides = StateOverrides::default();
        overrides.deleted_groups.insert("grp-1".into());
        state.replace_snapshot_with_overrides(
            WorkspaceSnapshot {
                projects: vec![proj_alpha.clone(), proj_beta.clone()],
                groups: vec![grp_other.clone()],
                sessions: vec![root_ungrouped.clone(), beta_sess.clone()],
                ..WorkspaceSnapshot::default()
            },
            Some(&overrides),
        );
        assert_eq!(state.selected_group_id, None);
        assert_eq!(state.group_form.editing_group_id, None);
        assert_eq!(state.group_form.pending_delete_group_id, None);

        // Disk session parented to live synthetic session survives replace_snapshot_with_overrides.
        let _ = state.apply_acp_event(
            AcpEvent::SessionCreated {
                session_id: "s-synth-parent".into(),
                workspace_path: "/tmp/alpha".into(),
                project_name: "Alpha".into(),
                prompt: "Synthetic Parent".into(),
                attachments: Vec::new(),
            },
            5000,
        );
        let mut parent_ov = StateOverrides::default();
        parent_ov
            .session_parents
            .insert("root-2".into(), Some("s-synth-parent".into()));
        // Simulate disk-only load clearing root-2.parent_session_id because s-synth-parent wasn't on disk.
        let mut disk_child = root_ungrouped;
        disk_child.parent_session_id.clear();
        state.replace_snapshot_with_overrides(
            WorkspaceSnapshot {
                projects: vec![proj_alpha, proj_beta],
                groups: vec![grp_other],
                sessions: vec![disk_child, beta_sess],
                ..WorkspaceSnapshot::default()
            },
            Some(&parent_ov),
        );
        let restored_child = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "root-2")
            .expect("disk child exists");
        assert_eq!(restored_child.parent_session_id, "s-synth-parent");
    }

    #[test]
    fn spotlight_finds_groups_and_jumps_clearing_competing_filters() {
        use agent_desk_core::models::SessionGroup;

        let proj_alpha = Project {
            id: "p-alpha".into(),
            name: "Alpha".into(),
            path: "/tmp/alpha".into(),
            ..Project::default()
        };
        let grp_pay = SessionGroup {
            id: "grp-pay".into(),
            project_id: "p-alpha".into(),
            name: "Thanh toán".into(),
        };

        let mut root_s = make_session("root-pay");
        root_s.title = "Tích hợp API".into();
        root_s.project_name = "Alpha".into();
        root_s.group_id = "grp-pay".into();
        root_s.updated_at_ms = 500;

        let mut child_s = make_session("child-pay");
        child_s.title = "Kiểm tra webhook".into();
        child_s.project_name = "Alpha".into();
        child_s.parent_session_id = "root-pay".into();
        child_s.updated_at_ms = 600;

        let mut other_s = make_session("other-s");
        other_s.title = "Khác".into();
        other_s.project_name = "Beta".into();
        other_s.lifecycle_state = Some(SessionLifecycleState::OnHold);
        other_s.label_ids = vec!["lbl-1".into()];
        other_s.status = SessionStatus::Running;
        other_s.updated_at_ms = 100;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![proj_alpha],
            labels: vec![SessionLabel {
                id: "lbl-1".into(),
                name: "Khẩn".into(),
                color: "red".into(),
            }],
            groups: vec![grp_pay],
            sessions: vec![root_s, child_s, other_s],
            ..WorkspaceSnapshot::default()
        });

        let rows = build_spotlight_rows(&state, false, false, "thanh toan");
        let items: Vec<&SpotlightItem> = rows.iter().filter_map(SpotlightRow::as_item).collect();
        assert!(items.iter().any(|item| matches!(
            &item.kind,
            SpotlightItemKind::Group { group_id, project_name }
                if group_id == "grp-pay" && project_name == "Alpha"
        )));
        assert!(items.iter().any(|item| matches!(
            &item.kind,
            SpotlightItemKind::Session { session_id, .. } if session_id == "root-pay"
        )));
        // Sub-conversation child inherits parent's group name in Spotlight secondaries.
        assert!(items.iter().any(|item| matches!(
            &item.kind,
            SpotlightItemKind::Session { session_id, .. } if session_id == "child-pay"
        )));

        // Set competing filters, then jump to Group via Spotlight.
        state.toggle_lifecycle(SessionLifecycleState::OnHold);
        state.toggle_label("lbl-1".into());
        state.toggle_only_active();
        state.select_group_from_spotlight("grp-pay", "Alpha");

        assert_eq!(state.selected_project.as_deref(), Some("Alpha"));
        assert_eq!(state.selected_group_id.as_deref(), Some("grp-pay"));
        assert_eq!(state.selected_label_id, None);
        assert_eq!(state.selected_lifecycle, None);
        assert!(!state.only_active);
        assert_eq!(
            state
                .filtered_sessions()
                .into_iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            vec!["root-pay", "child-pay"]
        );

        // Jumping to Project or Label via Spotlight clears selected_group_id.
        state.select_project_from_spotlight("Alpha");
        assert_eq!(state.selected_group_id, None);
        state.select_group(Some("grp-pay".into()));
        state.select_label_from_spotlight("lbl-1");
        assert_eq!(state.selected_group_id, None);
    }

    #[test]
    fn draft_helpers_for_sub_session_branch_and_parent_candidates_enforce_one_level() {
        use agent_desk_core::models::{SessionBranchOrigin, SessionGroup};

        let proj_alpha = Project {
            id: "p-alpha".into(),
            name: "Alpha".into(),
            path: "/tmp/alpha".into(),
            ..Project::default()
        };
        let grp_one = SessionGroup {
            id: "grp-1".into(),
            project_id: "p-alpha".into(),
            name: "Nhóm Một".into(),
        };

        let mut root_a = make_session("root-a");
        root_a.title = "Root A".into();
        root_a.project_name = "Alpha".into();
        root_a.workspace_path = "/tmp/alpha".into();
        root_a.group_id = "grp-1".into();
        root_a.updated_at_ms = 500;

        let mut child_a1 = make_session("child-a1");
        child_a1.title = "Child A1".into();
        child_a1.project_name = "Alpha".into();
        child_a1.workspace_path = "/tmp/alpha".into();
        child_a1.parent_session_id = "root-a".into();
        child_a1.updated_at_ms = 400;

        let mut root_b = make_session("root-b");
        root_b.title = "Root B".into();
        root_b.project_name = "Alpha".into();
        root_b.workspace_path = "/tmp/alpha".into();
        root_b.updated_at_ms = 300;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![proj_alpha],
            groups: vec![grp_one.clone()],
            sessions: vec![root_a, child_a1, root_b],
            ..WorkspaceSnapshot::default()
        });

        assert_eq!(
            state
                .child_sessions_of("root-a")
                .into_iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            vec!["child-a1"]
        );

        // root-a has a child -> cannot attach under another parent; root-b is standalone -> can attach.
        assert!(!state.can_attach_parent("root-a"));
        assert!(!state.can_attach_parent("child-a1"));
        assert!(state.can_attach_parent("root-b"));
        assert!(state.valid_parent_candidates_for("root-a").is_empty());
        assert_eq!(
            state
                .valid_parent_candidates_for("root-b")
                .into_iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            vec!["root-a"]
        );

        // begin_sub_session_draft on child-a1 normalizes parent_session_id to root-a.
        assert!(state.begin_sub_session_draft("child-a1"));
        let sub_draft = state.new_session_draft.as_ref().expect("sub draft created");
        assert_eq!(sub_draft.parent_session_id.as_deref(), Some("root-a"));
        assert_eq!(sub_draft.parent_session_title.as_deref(), Some("Root A"));
        assert_eq!(sub_draft.workspace_path, "/tmp/alpha");
        assert_eq!(sub_draft.branch_source, None);

        // Applying SessionCreated from sub_draft creates synthetic child and clears draft.
        let eff_sub = state.apply_acp_event(
            AcpEvent::SessionCreated {
                session_id: "synth-sub".into(),
                workspace_path: "/tmp/alpha".into(),
                project_name: "Alpha".into(),
                prompt: "Sub prompt".into(),
                attachments: Vec::new(),
            },
            6000,
        );
        assert!(eff_sub.inbox_changed);
        assert!(state.new_session_draft.is_none());
        let synth_sub = state
            .synthetic_sessions
            .get("synth-sub")
            .expect("synth-sub recorded");
        assert_eq!(synth_sub.parent_session_id, "root-a");
        assert_eq!(synth_sub.group_id, "");
        assert_eq!(synth_sub.branch_origin, None);

        // begin_branch_session_draft from child-a1 preserves branch_source and resolves parent to root-a.
        assert!(state.begin_branch_session_draft("child-a1", 7, "Đoạn xem trước...".into(), 8));
        let branch_draft = state
            .new_session_draft
            .as_ref()
            .expect("branch draft created");
        assert_eq!(branch_draft.parent_session_id.as_deref(), Some("root-a"));
        assert_eq!(
            branch_draft.branch_source,
            Some(BranchDraftSource {
                session_id: "child-a1".into(),
                session_title: "Child A1".into(),
                step_index: 7,
                preview_snippet: "Đoạn xem trước...".into(),
                snapshot_count: 8,
            })
        );

        let _ = state.apply_acp_event(
            AcpEvent::SessionCreated {
                session_id: "synth-branch".into(),
                workspace_path: "/tmp/alpha".into(),
                project_name: "Alpha".into(),
                prompt: "Branch prompt".into(),
                attachments: Vec::new(),
            },
            7000,
        );
        assert!(state.new_session_draft.is_none());
        let synth_branch = state
            .synthetic_sessions
            .get("synth-branch")
            .expect("synth-branch recorded");
        assert_eq!(synth_branch.parent_session_id, "root-a");
        assert_eq!(
            synth_branch.branch_origin,
            Some(SessionBranchOrigin {
                source_session_id: "child-a1".into(),
                source_session_title: "Child A1".into(),
                source_step_index: 7,
                snapshot_count: 8,
                created_at_ms: 7000,
            })
        );

        // GroupFormState helpers round-trip cleanly.
        state.group_form.start_edit(&grp_one, ["root-a".into()]);
        assert_eq!(state.group_form.editing_group_id.as_deref(), Some("grp-1"));
        assert!(state.group_form.member_session_ids.contains("root-a"));
        state.group_form.toggle_member("root-b");
        assert!(state.group_form.member_session_ids.contains("root-b"));
        state.group_form.request_delete("grp-1".into());
        assert_eq!(
            state.group_form.pending_delete_group_id.as_deref(),
            Some("grp-1")
        );
        state.group_form.cancel_delete();
        assert_eq!(state.group_form.pending_delete_group_id, None);
        state.group_form.reset();
        assert_eq!(state.group_form, GroupFormState::default());

        // Plain new session draft inherits active selected_group_id for the same project.
        state.select_project(Some("Alpha".into()));
        state.select_group(Some("grp-1".into()));
        assert!(state.begin_new_session_draft().is_ok());
        let grouped_draft = state
            .new_session_draft
            .as_ref()
            .expect("grouped draft created");
        assert_eq!(grouped_draft.group_id.as_deref(), Some("grp-1"));
        assert_eq!(grouped_draft.group_name.as_deref(), Some("Nhóm Một"));

        // ActiveHeaderPopover::Group and ActiveModal::AttachParent behave cleanly with modals/pruning.
        state.cancel_new_session_draft();
        state.toggle_header_popover(ActiveHeaderPopover::Group);
        assert_eq!(state.active_header_popover, ActiveHeaderPopover::Group);
        state.open_modal(ActiveModal::AttachParent {
            session_id: "root-b".into(),
        });
        assert_eq!(state.active_header_popover, ActiveHeaderPopover::None);
        state.prune_deleted_session("root-b");
        assert_eq!(state.active_modal, ActiveModal::None);
    }

    #[test]
    fn reconcile_removed_entities_refreshes_and_clears_unlocked_draft_metadata() {
        use agent_desk_core::models::SessionGroup;

        let proj_alpha = Project {
            id: "p-alpha".into(),
            name: "Alpha".into(),
            path: "/tmp/alpha".into(),
            ..Project::default()
        };
        let grp_1 = SessionGroup {
            id: "grp-1".into(),
            project_id: "p-alpha".into(),
            name: "Alpha Group".into(),
        };
        let mut s_parent = make_session("s-parent");
        s_parent.title = "Parent Title".into();
        s_parent.project_name = "Alpha".into();
        s_parent.workspace_path = "/tmp/alpha".into();
        s_parent.group_id = "grp-1".into();

        let mut s_branch_src = make_session("s-branch-src");
        s_branch_src.title = "Branch Src".into();
        s_branch_src.project_name = "Alpha".into();
        s_branch_src.workspace_path = "/tmp/alpha".into();
        s_branch_src.parent_session_id = "s-parent".into();

        // 1. Grouped draft refreshes renamed group_name, then clears when group is deleted.
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![proj_alpha.clone()],
            groups: vec![grp_1.clone()],
            sessions: vec![s_parent.clone(), s_branch_src.clone()],
            ..WorkspaceSnapshot::default()
        });
        state.select_project(Some("Alpha".into()));
        state.select_group(Some("grp-1".into()));
        assert!(state.begin_new_session_draft().is_ok());

        let mut grp_renamed = grp_1.clone();
        grp_renamed.name = "Alpha Group Renamed".into();
        state.replace_snapshot(WorkspaceSnapshot {
            projects: vec![proj_alpha.clone()],
            groups: vec![grp_renamed],
            sessions: vec![s_parent.clone(), s_branch_src.clone()],
            ..WorkspaceSnapshot::default()
        });
        let draft = state.new_session_draft.as_ref().expect("draft remains");
        assert_eq!(draft.group_id.as_deref(), Some("grp-1"));
        assert_eq!(draft.group_name.as_deref(), Some("Alpha Group Renamed"));

        state.replace_snapshot(WorkspaceSnapshot {
            projects: vec![proj_alpha.clone()],
            groups: vec![],
            sessions: vec![s_parent.clone(), s_branch_src.clone()],
            ..WorkspaceSnapshot::default()
        });
        let draft = state.new_session_draft.as_ref().expect("draft remains");
        assert_eq!(draft.group_id, None);
        assert_eq!(draft.group_name, None);

        // 2. Sub-session draft refreshes parent title, then clears deleted parent.
        assert!(state.begin_sub_session_draft("s-parent"));
        let mut s_parent_renamed = s_parent.clone();
        s_parent_renamed.title = "Parent Renamed".into();
        state.replace_snapshot(WorkspaceSnapshot {
            projects: vec![proj_alpha.clone()],
            groups: vec![],
            sessions: vec![s_parent_renamed, s_branch_src.clone()],
            ..WorkspaceSnapshot::default()
        });
        let draft = state.new_session_draft.as_ref().expect("sub draft remains");
        assert_eq!(draft.parent_session_id.as_deref(), Some("s-parent"));
        assert_eq!(
            draft.parent_session_title.as_deref(),
            Some("Parent Renamed")
        );

        state.replace_snapshot(WorkspaceSnapshot {
            projects: vec![proj_alpha.clone()],
            groups: vec![],
            sessions: vec![],
            ..WorkspaceSnapshot::default()
        });
        let draft = state.new_session_draft.as_ref().expect("sub draft remains");
        assert_eq!(draft.parent_session_id, None);
        assert_eq!(draft.parent_session_title, None);

        // 3. Branch draft clears branch_source when source session disappears, while leaving submitting == true untouched.
        state.replace_snapshot(WorkspaceSnapshot {
            projects: vec![proj_alpha.clone()],
            groups: vec![grp_1.clone()],
            sessions: vec![s_parent.clone(), s_branch_src.clone()],
            ..WorkspaceSnapshot::default()
        });
        assert!(state.begin_branch_session_draft("s-branch-src", 3, "Snippet".into(), 4));
        state.replace_snapshot(WorkspaceSnapshot {
            projects: vec![proj_alpha.clone()],
            groups: vec![grp_1.clone()],
            sessions: vec![s_parent.clone()],
            ..WorkspaceSnapshot::default()
        });
        let draft = state
            .new_session_draft
            .as_ref()
            .expect("branch draft remains");
        assert_eq!(draft.branch_source, None);
        assert_eq!(draft.parent_session_id.as_deref(), Some("s-parent"));

        // Re-create branch draft, attach a group manually, mark submitting = true, and remove all entities.
        state.replace_snapshot(WorkspaceSnapshot {
            projects: vec![proj_alpha.clone()],
            groups: vec![grp_1.clone()],
            sessions: vec![s_parent, s_branch_src],
            ..WorkspaceSnapshot::default()
        });
        assert!(state.begin_branch_session_draft("s-branch-src", 3, "Snippet".into(), 4));
        if let Some(draft) = &mut state.new_session_draft {
            draft.group_id = Some("grp-1".into());
            draft.group_name = Some("Alpha Group".into());
        }
        state.mark_draft_submitting();
        state.replace_snapshot(WorkspaceSnapshot {
            projects: vec![proj_alpha],
            groups: vec![],
            sessions: vec![],
            ..WorkspaceSnapshot::default()
        });
        let locked_draft = state
            .new_session_draft
            .as_ref()
            .expect("locked draft remains");
        assert!(locked_draft.submitting);
        assert_eq!(locked_draft.group_id.as_deref(), Some("grp-1"));
        assert_eq!(locked_draft.group_name.as_deref(), Some("Alpha Group"));
        assert_eq!(locked_draft.parent_session_id.as_deref(), Some("s-parent"));
        assert!(locked_draft.branch_source.is_some());
    }

    #[test]
    fn groups_for_session_and_draft_scope_by_workspace_path_for_same_named_projects() {
        use agent_desk_core::metadata::StateOverrides;
        use agent_desk_core::models::SessionGroup;

        let proj_a = Project {
            id: "p-demo-a".into(),
            name: "demo".into(),
            path: "/tmp/a/demo".into(),
            ..Project::default()
        };
        let proj_b = Project {
            id: "p-demo-b".into(),
            name: "demo".into(),
            path: "/tmp/b/demo".into(),
            ..Project::default()
        };
        let grp_a = SessionGroup {
            id: "grp-a".into(),
            project_id: "p-demo-a".into(),
            name: "Group A".into(),
        };
        let grp_b = SessionGroup {
            id: "grp-b".into(),
            project_id: "p-demo-b".into(),
            name: "Group B".into(),
        };

        let mut sess_a = make_session("sess-a");
        sess_a.project_name = "demo".into();
        sess_a.workspace_path = "/tmp/a/demo".into();
        sess_a.group_id = "grp-a".into();
        sess_a.updated_at_ms = 500;

        let mut sess_b = make_session("sess-b");
        sess_b.project_name = "demo".into();
        sess_b.workspace_path = "/tmp/b/demo".into();
        sess_b.group_id = "grp-b".into();
        sess_b.updated_at_ms = 400;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![proj_a.clone(), proj_b.clone()],
            groups: vec![grp_a.clone(), grp_b.clone()],
            sessions: vec![sess_a.clone(), sess_b.clone()],
            ..WorkspaceSnapshot::default()
        });

        let a_groups: Vec<&str> = state
            .groups_for_session(&sess_a)
            .into_iter()
            .map(|g| g.id.as_str())
            .collect();
        let b_groups: Vec<&str> = state
            .groups_for_session(&sess_b)
            .into_iter()
            .map(|g| g.id.as_str())
            .collect();
        assert_eq!(a_groups, vec!["grp-a"]);
        assert_eq!(b_groups, vec!["grp-b"]);

        // Selecting project "demo" resolves /tmp/a/demo, so grp-b (from /tmp/b/demo) must NOT attach.
        state.select_project(Some("demo".into()));
        state.select_group(Some("grp-b".into()));
        assert!(state.begin_new_session_draft().is_ok());
        let mismatched_draft = state.new_session_draft.as_ref().expect("draft opened");
        assert_eq!(mismatched_draft.workspace_path, "/tmp/a/demo");
        assert_eq!(mismatched_draft.group_id, None);
        assert_eq!(mismatched_draft.group_name, None);

        // Selecting grp-a attaches cleanly for /tmp/a/demo.
        state.cancel_new_session_draft();
        state.select_group(Some("grp-a".into()));
        assert!(state.begin_new_session_draft().is_ok());
        let matched_a_draft = state.new_session_draft.as_ref().expect("draft opened");
        assert_eq!(matched_a_draft.workspace_path, "/tmp/a/demo");
        assert_eq!(matched_a_draft.group_id.as_deref(), Some("grp-a"));
        assert_eq!(matched_a_draft.group_name.as_deref(), Some("Group A"));

        // With no project filter and active session sess-b (/tmp/b/demo), grp-b attaches cleanly.
        state.cancel_new_session_draft();
        state.clear_filters();
        state.select_session("sess-b".into());
        state.select_group(Some("grp-b".into()));
        assert!(state.begin_new_session_draft().is_ok());
        let matched_b_draft = state.new_session_draft.as_ref().expect("draft opened");
        assert_eq!(matched_b_draft.workspace_path, "/tmp/b/demo");
        assert_eq!(matched_b_draft.group_id.as_deref(), Some("grp-b"));
        assert_eq!(matched_b_draft.group_name.as_deref(), Some("Group B"));

        // replace_snapshot_with_overrides normalizes deleted group_id even when synthetic_sessions is empty.
        state.cancel_new_session_draft();
        state.clear_filters();
        assert!(state.synthetic_sessions.is_empty());
        let mut overrides = StateOverrides::default();
        overrides.deleted_groups.insert("grp-a".into());
        state.replace_snapshot_with_overrides(
            WorkspaceSnapshot {
                projects: vec![proj_a, proj_b],
                groups: vec![grp_a, grp_b],
                sessions: vec![sess_a, sess_b],
                ..WorkspaceSnapshot::default()
            },
            Some(&overrides),
        );
        let cleaned_sess_a = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "sess-a")
            .unwrap();
        assert!(cleaned_sess_a.group_id.is_empty());
    }

    #[test]
    fn spotlight_trims_group_ids_for_session_match_and_root_counts() {
        use agent_desk_core::models::SessionGroup;

        let proj_alpha = Project {
            id: "p-alpha".into(),
            name: "Alpha".into(),
            path: "/tmp/alpha".into(),
            ..Project::default()
        };
        let grp_spaced = SessionGroup {
            id: " grp-spaced ".into(),
            project_id: "p-alpha".into(),
            name: "Billing".into(),
        };
        let mut root_s = make_session("root-billing");
        root_s.title = "Invoice Flow".into();
        root_s.project_name = "Alpha".into();
        root_s.workspace_path = "/tmp/alpha".into();
        root_s.group_id = "grp-spaced".into();

        let state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![proj_alpha],
            groups: vec![grp_spaced],
            sessions: vec![root_s],
            ..WorkspaceSnapshot::default()
        });

        let rows = build_spotlight_rows(&state, false, false, "billing");
        let items: Vec<&SpotlightItem> = rows.iter().filter_map(SpotlightRow::as_item).collect();
        assert!(items.iter().any(|item| matches!(
            &item.kind,
            SpotlightItemKind::Group { group_id, .. }
                if group_id == "grp-spaced" && item.subtitle == "Alpha · 1 phiên"
        )));
        assert!(items.iter().any(|item| matches!(
            &item.kind,
            SpotlightItemKind::Session { session_id, .. } if session_id == "root-billing"
        )));
    }

    #[test]
    fn subagent_rollup_demotes_parent_on_stop_guard_and_preserves_raw_running() {
        use agent_desk_core::models::SubagentInfo;
        use agent_desk_core::workspace::{SUBAGENT_STOP_GUARD_MS, WorkspaceSnapshotWithMeta};

        let make_running_parent = |id: &str, sub_id: &str, updated_at: i64| {
            let mut s = make_session(id);
            s.status = SessionStatus::Running;
            s.waiting_subagents = true;
            s.updated_at_ms = updated_at;
            s.subagents = vec![SubagentInfo {
                id: sub_id.into(),
                parent_id: id.into(),
                name: format!("Worker {sub_id}"),
                role: "research".into(),
                status: SessionStatus::Running,
                activity: "Đang chạy: cargo test".into(),
                nesting_depth: 1,
                updated_at_ms: updated_at,
                ..SubagentInfo::default()
            }];
            s
        };

        let p_hint = make_running_parent("p-hint", "sub-hint", 2_000);
        let p_raw = make_running_parent("p-raw", "sub-raw", 1_900);
        let mut p_idle = make_session("p-idle");
        p_idle.status = SessionStatus::Idle;
        p_idle.updated_at_ms = 1_800;

        let build_meta = || WorkspaceSnapshotWithMeta {
            snapshot: WorkspaceSnapshot {
                sessions: vec![p_hint.clone(), p_raw.clone(), p_idle.clone()],
                ..WorkspaceSnapshot::default()
            },
            base_statuses: HashMap::from([
                ("p-hint".to_string(), SessionStatus::Idle),
                ("p-raw".to_string(), SessionStatus::Running),
                ("p-idle".to_string(), SessionStatus::Idle),
            ]),
            waiting_subagents_hints: HashSet::from(["p-hint".to_string()]),
        };

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.replace_snapshot_with_meta(build_meta(), None, 10_000);

        let hint_before = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "p-hint")
            .expect("p-hint exists");
        let raw_before = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "p-raw")
            .expect("p-raw exists");
        assert_eq!(
            state.effective_session_status(hint_before),
            SessionStatus::Running
        );
        assert!(state.effective_waiting_subagents(hint_before));
        assert_eq!(
            state.effective_session_status(raw_before),
            SessionStatus::Running
        );
        assert!(state.effective_waiting_subagents(raw_before));

        // Stop both subagents within < 8_000 ms guard window.
        state.stopped_subagents.insert("sub-hint".into(), 11_000);
        state.stopped_subagents.insert("sub-raw".into(), 11_000);
        state.replace_snapshot_with_meta(build_meta(), None, 11_000 + SUBAGENT_STOP_GUARD_MS - 1);

        let hint_stopped = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "p-hint")
            .expect("p-hint exists");
        let raw_stopped = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "p-raw")
            .expect("p-raw exists");
        assert_eq!(
            state.effective_session_status(hint_stopped),
            SessionStatus::Idle
        );
        assert!(!state.effective_waiting_subagents(hint_stopped));
        assert_eq!(hint_stopped.subagents[0].status, SessionStatus::Idle);
        assert_eq!(hint_stopped.subagents[0].summary, "Stopped by user");

        assert_eq!(
            state.effective_session_status(raw_stopped),
            SessionStatus::Running
        );
        assert!(!state.effective_waiting_subagents(raw_stopped));
        assert_eq!(raw_stopped.subagents[0].status, SessionStatus::Idle);

        // Once the 8_000 ms stop guard expires, disk snapshot resumes driving state.
        state.replace_snapshot_with_meta(build_meta(), None, 11_000 + SUBAGENT_STOP_GUARD_MS);
        let hint_expired = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "p-hint")
            .expect("p-hint exists");
        assert_eq!(
            state.effective_session_status(hint_expired),
            SessionStatus::Running
        );
        assert!(state.effective_waiting_subagents(hint_expired));
        assert!(state.stopped_subagents.is_empty());

        // Hook permission for a subagent immediately marks idle parent as waiting_subagents + WaitingPermission.
        let reload_needed = state.apply_hook_permission_requested(PendingPermissionInfo {
            id: "hook-sub-perm-1".into(),
            session_id: "sub-idle-perm".into(),
            tool_name: "run_command".into(),
            summary: "cargo check".into(),
            args_json: "{}".into(),
            created_at_ms: 19_500,
            questions: Vec::new(),
            parent_session_id: Some("p-idle".into()),
            subagent_name: Some("Verifier".into()),
        });
        assert!(!reload_needed);
        let idle_with_perm = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "p-idle")
            .expect("p-idle exists");
        assert!(state.effective_waiting_subagents(idle_with_perm));
        assert_eq!(
            state.effective_session_status(idle_with_perm),
            SessionStatus::WaitingPermission
        );

        state.apply_hook_permission_resolved("hook-sub-perm-1");
        let idle_resolved = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "p-idle")
            .expect("p-idle exists");
        assert!(!state.effective_waiting_subagents(idle_resolved));
        assert_eq!(
            state.effective_session_status(idle_resolved),
            SessionStatus::Idle
        );
    }

    #[test]
    fn subagent_permission_routing_and_active_filter_between_chat_and_subagent_modes() {
        use agent_desk_core::models::SubagentInfo;
        use agent_desk_core::workspace::WorkspaceSnapshotWithMeta;

        let mut p1 = make_session("p1");
        p1.title = "Parent 1".into();
        p1.updated_at_ms = 2_000;
        p1.subagents = vec![
            SubagentInfo {
                id: "sub-1".into(),
                parent_id: "p1".into(),
                name: "Researcher".into(),
                role: "research".into(),
                status: SessionStatus::Running,
                updated_at_ms: 2_000,
                ..SubagentInfo::default()
            },
            SubagentInfo {
                id: "sub-2".into(),
                parent_id: "p1".into(),
                name: "Tester".into(),
                role: "self".into(),
                status: SessionStatus::Running,
                updated_at_ms: 1_900,
                ..SubagentInfo::default()
            },
        ];
        let mut p2 = make_session("p2");
        p2.title = "Parent 2".into();
        p2.updated_at_ms = 1_000;

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.replace_snapshot_with_meta(
            WorkspaceSnapshotWithMeta {
                snapshot: WorkspaceSnapshot {
                    sessions: vec![p1, p2],
                    ..WorkspaceSnapshot::default()
                },
                base_statuses: HashMap::from([
                    ("p1".to_string(), SessionStatus::Idle),
                    ("p2".to_string(), SessionStatus::Idle),
                ]),
                waiting_subagents_hints: HashSet::new(),
            },
            None,
            3_000,
        );
        state.select_session("p1".into());

        // Parent permission, sub-1 permission, sub-2 permission, and unrelated p2 permission.
        assert!(
            !state.apply_hook_permission_requested(PendingPermissionInfo {
                id: "hook-p1".into(),
                session_id: "p1".into(),
                tool_name: "run_command".into(),
                summary: "parent cmd".into(),
                args_json: "{}".into(),
                created_at_ms: 100,
                questions: Vec::new(),
                parent_session_id: None,
                subagent_name: None,
            })
        );
        assert!(
            !state.apply_hook_permission_requested(PendingPermissionInfo {
                id: "hook-sub-1".into(),
                session_id: "sub-1".into(),
                tool_name: "run_command".into(),
                summary: "sub-1 cmd".into(),
                args_json: "{}".into(),
                created_at_ms: 200,
                questions: Vec::new(),
                parent_session_id: Some("p1".into()),
                subagent_name: Some("Researcher".into()),
            })
        );
        assert!(
            !state.apply_hook_permission_requested(PendingPermissionInfo {
                id: "hook-sub-2".into(),
                session_id: "sub-2".into(),
                tool_name: "run_command".into(),
                summary: "sub-2 cmd".into(),
                args_json: "{}".into(),
                created_at_ms: 300,
                questions: Vec::new(),
                parent_session_id: Some("p1".into()),
                subagent_name: Some("Tester".into()),
            })
        );
        assert!(
            !state.apply_hook_permission_requested(PendingPermissionInfo {
                id: "hook-p2".into(),
                session_id: "p2".into(),
                tool_name: "run_command".into(),
                summary: "p2 cmd".into(),
                args_json: "{}".into(),
                created_at_ms: 400,
                questions: Vec::new(),
                parent_session_id: None,
                subagent_name: None,
            })
        );

        // Unknown parent triggers reload (returns true).
        assert!(
            state.apply_hook_permission_requested(PendingPermissionInfo {
                id: "hook-unknown".into(),
                session_id: "sub-unknown".into(),
                tool_name: "run_command".into(),
                summary: "unknown".into(),
                args_json: "{}".into(),
                created_at_ms: 500,
                questions: Vec::new(),
                parent_session_id: Some("p-missing".into()),
                subagent_name: Some("Ghost".into()),
            })
        );

        // Chat mode: pending_permissions_for_active returns parent + sub-1 + sub-2.
        assert_eq!(state.chat_view_mode, ChatViewMode::Chat);
        let chat_perm_ids: Vec<&str> = state
            .pending_permissions_for_active()
            .into_iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(chat_perm_ids, vec!["hook-p1", "hook-sub-1", "hook-sub-2"]);

        // Parent has streaming turn + messages; sub-1 has 35 messages starting with role == "system".
        let _ = state.apply_acp_event(
            AcpEvent::TurnStarted {
                session_id: "p1".into(),
                prompt: "Run checks".into(),
                attachments: Vec::new(),
            },
            3_100,
        );
        state.set_messages("p1".into(), vec![make_message("pm1", "p1", 1)]);
        let mut sub_msgs = vec![ChatMessage {
            id: "sub-sys-0".into(),
            session_id: "sub-1".into(),
            step_index: 0,
            role: "system".into(),
            content: "Task brief for Researcher".into(),
            ..ChatMessage::default()
        }];
        for idx in 1..=34 {
            sub_msgs.push(make_message(&format!("sub-m-{idx}"), "sub-1", idx));
        }
        state.subagent_loading = Some("sub-1".into());
        state.subagent_error = Some("stale error".into());
        state.set_subagent_messages("sub-1".into(), sub_msgs);

        state.open_subagent("p1".into(), "sub-1".into());
        assert_eq!(
            state.chat_view_mode,
            ChatViewMode::Subagent {
                parent_session_id: "p1".into(),
                subagent_id: "sub-1".into(),
            }
        );
        assert_eq!(state.selected_session_id.as_deref(), Some("p1"));
        assert_eq!(state.subagent_error, None);
        assert_eq!(state.subagent_loading, None);

        let (active_parent, active_sub) = state
            .active_subagent_info()
            .expect("active subagent info available");
        assert_eq!(active_parent.id, "p1");
        assert_eq!(active_sub.map(|s| s.id.as_str()), Some("sub-1"));

        // Subagent mode: only sub-1 permissions are shown.
        let sub_perm_ids: Vec<&str> = state
            .pending_permissions_for_active()
            .into_iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(sub_perm_ids, vec!["hook-sub-1"]);

        // Subagent mode: build_chat_rows reads subagent_messages["sub-1"] with LoadMore and NO StreamingTurn.
        let rows = state.build_chat_rows();
        assert!(!rows.contains(&ChatRow::StreamingTurn));
        assert_eq!(rows.first(), Some(&ChatRow::LoadMore { hidden_older: 5 }));
        assert_eq!(rows.len(), 1 + DEFAULT_VISIBLE_MESSAGES);
        assert_eq!(rows.get(1), Some(&ChatRow::Message { message_index: 5 }));

        state.load_more_messages();
        let expanded_rows = state.build_chat_rows();
        assert!(!expanded_rows.contains(&ChatRow::StreamingTurn));
        assert_eq!(expanded_rows.len(), 35);
        assert_eq!(
            expanded_rows.first(),
            Some(&ChatRow::Message { message_index: 0 })
        );
    }

    #[test]
    fn subagent_navigation_polling_and_mutation_guards() {
        use agent_desk_core::models::SubagentInfo;
        use agent_desk_core::workspace::WorkspaceSnapshotWithMeta;

        let mut p1 = make_session("p1");
        p1.title = "Parent".into();
        p1.updated_at_ms = 2_000;
        p1.subagents = vec![SubagentInfo {
            id: "sub-1".into(),
            parent_id: "p1".into(),
            name: "Worker".into(),
            status: SessionStatus::Idle,
            updated_at_ms: 2_000,
            ..SubagentInfo::default()
        }];
        let mut other = make_session("other");
        other.title = "Other".into();
        other.updated_at_ms = 1_000;

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.replace_snapshot_with_meta(
            WorkspaceSnapshotWithMeta {
                snapshot: WorkspaceSnapshot {
                    sessions: vec![p1.clone(), other.clone()],
                    ..WorkspaceSnapshot::default()
                },
                base_statuses: HashMap::from([
                    ("p1".to_string(), SessionStatus::Idle),
                    ("other".to_string(), SessionStatus::Idle),
                ]),
                waiting_subagents_hints: HashSet::new(),
            },
            None,
            5_000,
        );

        // Idle subagents in Chat or Diff mode do not trigger polling and do not block mutation.
        assert!(!state.has_any_active_subagent_for_poll());
        assert!(!state.is_session_active_for_mutation("p1"));
        state.set_chat_view_mode(ChatViewMode::Diff);
        assert!(!state.has_any_active_subagent_for_poll());

        // Opening subagent viewer enables polling even when subagent is idle.
        state.open_subagent("p1".into(), "sub-1".into());
        state.subagent_loading = Some("sub-1".into());
        state.subagent_error = Some("warn".into());
        assert!(state.has_any_active_subagent_for_poll());

        // close_subagent exits Subagent mode cleanly back to Chat.
        state.close_subagent();
        assert_eq!(state.chat_view_mode, ChatViewMode::Chat);
        assert_eq!(state.subagent_loading, None);
        assert_eq!(state.subagent_error, None);
        assert!(!state.has_any_active_subagent_for_poll());

        // select_session("other") also exits Subagent mode back to Chat.
        state.open_subagent("p1".into(), "sub-1".into());
        assert!(matches!(
            state.chat_view_mode,
            ChatViewMode::Subagent { .. }
        ));
        state.select_session("other".into());
        assert_eq!(state.selected_session_id.as_deref(), Some("other"));
        assert_eq!(state.chat_view_mode, ChatViewMode::Chat);
        assert!(state.active_subagent_info().is_none());

        // Running subagent makes both polling predicate and mutation guard return true.
        let mut p1_running = p1.clone();
        p1_running.status = SessionStatus::Running;
        p1_running.waiting_subagents = true;
        p1_running.subagents[0].status = SessionStatus::Running;
        state.replace_snapshot_with_meta(
            WorkspaceSnapshotWithMeta {
                snapshot: WorkspaceSnapshot {
                    sessions: vec![p1_running.clone(), other.clone()],
                    ..WorkspaceSnapshot::default()
                },
                base_statuses: HashMap::from([
                    ("p1".to_string(), SessionStatus::Idle),
                    ("other".to_string(), SessionStatus::Idle),
                ]),
                waiting_subagents_hints: HashSet::new(),
            },
            None,
            6_000,
        );
        assert!(state.has_any_active_subagent_for_poll());
        assert!(state.is_session_active_for_mutation("p1"));
        assert!(!state.is_session_active_for_mutation("other"));

        // Subagent with pending permission also guards parent mutation, and clears immediately when stopped.
        state.apply_hook_permission_requested(PendingPermissionInfo {
            id: "hook-sub-block".into(),
            session_id: "sub-1".into(),
            tool_name: "run_command".into(),
            summary: "echo hi".into(),
            args_json: "{}".into(),
            created_at_ms: 6_100,
            questions: Vec::new(),
            parent_session_id: Some("p1".into()),
            subagent_name: Some("Worker".into()),
        });
        assert!(state.is_session_active_for_mutation("p1"));
        assert!(state.has_any_active_subagent_for_poll());

        state.stopped_subagents.insert("sub-1".into(), 6_200);
        state.apply_hook_permission_resolved("hook-sub-block");
        state.apply_subagent_overlays_to_snapshot(6_200);
        assert!(!state.is_session_active_for_mutation("p1"));
        assert!(!state.has_any_active_subagent_for_poll());
    }

    #[test]
    fn apply_hook_permission_requested_prunes_expired_stop_guard_between_reloads() {
        use agent_desk_core::models::SubagentInfo;
        use agent_desk_core::workspace::{SUBAGENT_STOP_GUARD_MS, WorkspaceSnapshotWithMeta};

        let mut p1 = make_session("p1");
        p1.title = "Parent".into();
        p1.status = SessionStatus::Running;
        p1.waiting_subagents = true;
        p1.subagents = vec![SubagentInfo {
            id: "sub-1".into(),
            parent_id: "p1".into(),
            name: "Worker".into(),
            status: SessionStatus::Running,
            updated_at_ms: 9_500,
            ..SubagentInfo::default()
        }];

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.replace_snapshot_with_meta(
            WorkspaceSnapshotWithMeta {
                snapshot: WorkspaceSnapshot {
                    sessions: vec![p1],
                    ..WorkspaceSnapshot::default()
                },
                base_statuses: HashMap::from([("p1".to_string(), SessionStatus::Idle)]),
                waiting_subagents_hints: HashSet::new(),
            },
            None,
            10_000,
        );

        state.stopped_subagents.insert("sub-1".into(), 10_000);
        state.apply_subagent_overlays_to_snapshot(10_000);
        assert_eq!(state.last_overlay_now_ms, 10_000);
        assert_eq!(
            state.snapshot.sessions[0].subagents[0].status,
            SessionStatus::Idle
        );

        // Between disk reloads, a new hook permission arrives after >= 8s has elapsed.
        let later_ms = 10_000 + SUBAGENT_STOP_GUARD_MS;
        let unknown = state.apply_hook_permission_requested(PendingPermissionInfo {
            id: "hook-perm-later".into(),
            session_id: "sub-1".into(),
            tool_name: "run_command".into(),
            summary: "cargo test".into(),
            args_json: "{}".into(),
            created_at_ms: later_ms,
            questions: Vec::new(),
            parent_session_id: Some("p1".into()),
            subagent_name: Some("Worker".into()),
        });
        assert!(!unknown);
        assert!(!state.stopped_subagents.contains_key("sub-1"));
        assert_eq!(state.last_overlay_now_ms, later_ms);
        assert_eq!(
            state.snapshot.sessions[0].status,
            SessionStatus::WaitingPermission
        );
        assert!(state.snapshot.sessions[0].waiting_subagents);
        assert_eq!(
            state.snapshot.sessions[0].subagents[0].status,
            SessionStatus::WaitingPermission
        );
        assert!(state.snapshot.sessions[0].subagents[0].has_pending_permission);
    }

    #[test]
    fn active_workflow_locks_composer_only_while_step_running_and_holds_desktop_queue_across_active_run()
     {
        use agent_desk_core::workflow::{
            WorkflowRun, WorkflowRunStatus, WorkflowSessionMode, WorkflowStepKind, WorkflowStepRun,
            WorkflowStepSpec, WorkflowStepStatus,
        };

        const BASE_TS: i64 = 1_700_000_000_000;
        let mut s1 = make_session("s1");
        s1.agent_type = AgentType::Antigravity;
        s1.workspace_path = "/tmp/ws1".into();

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1],
            ..WorkspaceSnapshot::default()
        });
        state.select_session("s1".into());
        state.enqueue_prompt("s1", "queued follow-up".into(), None);

        let make_run = |status: WorkflowRunStatus,
                        waiting_current_turn: bool,
                        step_status: WorkflowStepStatus,
                        step_kind: WorkflowStepKind,
                        step_idx: isize| WorkflowRun {
            id: "wfr-1".into(),
            name: "Run 1".into(),
            project_name: "ws1".into(),
            workspace_path: "/tmp/ws1".into(),
            current_session_id: "s1".into(),
            session_ids: vec!["s1".into()],
            status,
            waiting_current_turn,
            current_step_index: step_idx,
            steps: vec![
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "wfs-0".into(),
                        title: "Implement".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Build it".into(),
                        session_mode: Some(WorkflowSessionMode::Continue),
                        ..Default::default()
                    },
                    status: if step_idx == 0 {
                        step_status
                    } else {
                        WorkflowStepStatus::Completed
                    },
                    session_id: "s1".into(),
                    ..Default::default()
                },
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "wfs-1".into(),
                        title: "Approve".into(),
                        kind: step_kind,
                        ..Default::default()
                    },
                    status: if step_idx == 1 {
                        step_status
                    } else {
                        WorkflowStepStatus::Pending
                    },
                    ..Default::default()
                },
            ],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS + 100,
            ..Default::default()
        };

        // 1. Active Running step on s1 (with local ACP turn active) -> DisabledWorkflowLocked
        //    takes priority over QueueWhileBusy, and TurnCompleted does NOT pop queued_prompts.
        state.replace_workflows(
            Vec::new(),
            vec![make_run(
                WorkflowRunStatus::Running,
                false,
                WorkflowStepStatus::Running,
                WorkflowStepKind::Checkpoint,
                0,
            )],
        );
        state.streaming_turns.insert(
            "s1".into(),
            StreamingTurn {
                user_prompt: "Build it".into(),
                assistant_text: String::new(),
                thinking_text: String::new(),
                activity: String::new(),
                started_at_ms: BASE_TS + 50,
                attachments: Vec::new(),
                baseline_user_count: None,
                ..StreamingTurn::default()
            },
        );
        assert!(state.is_local_turn_active("s1"));
        assert!(state.is_session_locked_by_workflow("s1"));
        assert!(state.has_active_workflow_for_session("s1"));
        assert!(state.is_session_active_for_mutation("s1"));
        assert_eq!(
            state.composer_eligibility(),
            ComposerEligibility::DisabledWorkflowLocked
        );
        assert!(!state.composer_eligibility().is_editable());

        let eff_running = state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s1".into(),
                cancelled: false,
                error: None,
            },
            BASE_TS + 200,
        );
        assert_eq!(eff_running.dispatch_next_queued, None);
        assert_eq!(state.queued_prompts.get("s1").map(|q| q.len()), Some(1));

        // 2. Paused run -> manual chat is Enabled, queue stays held, mutation remains blocked.
        state.replace_workflows(
            Vec::new(),
            vec![make_run(
                WorkflowRunStatus::Paused,
                false,
                WorkflowStepStatus::Failed,
                WorkflowStepKind::Checkpoint,
                0,
            )],
        );
        assert!(!state.is_session_locked_by_workflow("s1"));
        assert!(state.has_active_workflow_for_session("s1"));
        assert!(state.is_session_active_for_mutation("s1"));
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);

        let eff_paused = state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s1".into(),
                cancelled: false,
                error: None,
            },
            BASE_TS + 300,
        );
        assert_eq!(eff_paused.dispatch_next_queued, None);
        assert_eq!(state.queued_prompts.get("s1").map(|q| q.len()), Some(1));

        // 3. WaitingCheckpoint -> manual chat is Enabled, queue stays held, mutation remains blocked.
        state.replace_workflows(
            Vec::new(),
            vec![make_run(
                WorkflowRunStatus::WaitingCheckpoint,
                false,
                WorkflowStepStatus::Waiting,
                WorkflowStepKind::Checkpoint,
                1,
            )],
        );
        assert!(!state.is_session_locked_by_workflow("s1"));
        assert!(state.has_active_workflow_for_session("s1"));
        assert!(state.is_session_active_for_mutation("s1"));
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);

        let eff_cp = state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s1".into(),
                cancelled: false,
                error: None,
            },
            BASE_TS + 400,
        );
        assert_eq!(eff_cp.dispatch_next_queued, None);
        assert_eq!(state.queued_prompts.get("s1").map(|q| q.len()), Some(1));

        // 3b. WaitingCurrentTurn (with local ACP turn active) -> QueueWhileBusy (not locked
        //     by a workflow step yet), and queue stays held across TurnCompleted.
        state.replace_workflows(
            Vec::new(),
            vec![make_run(
                WorkflowRunStatus::Running,
                true,
                WorkflowStepStatus::Pending,
                WorkflowStepKind::Checkpoint,
                -1,
            )],
        );
        state.streaming_turns.insert(
            "s1".into(),
            StreamingTurn {
                user_prompt: "User turn".into(),
                assistant_text: String::new(),
                thinking_text: String::new(),
                activity: String::new(),
                started_at_ms: BASE_TS + 420,
                attachments: Vec::new(),
                baseline_user_count: None,
                ..StreamingTurn::default()
            },
        );
        assert!(!state.is_session_locked_by_workflow("s1"));
        assert!(state.has_active_workflow_for_session("s1"));
        assert_eq!(
            state.composer_eligibility(),
            ComposerEligibility::QueueWhileBusy
        );
        let eff_waiting_turn = state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s1".into(),
                cancelled: false,
                error: None,
            },
            BASE_TS + 450,
        );
        assert_eq!(eff_waiting_turn.dispatch_next_queued, None);
        assert_eq!(state.queued_prompts.get("s1").map(|q| q.len()), Some(1));

        // 4. Terminal Completed run -> unlocked, mutation allowed, TurnCompleted dispatches queue.
        state.replace_workflows(
            Vec::new(),
            vec![make_run(
                WorkflowRunStatus::Completed,
                false,
                WorkflowStepStatus::Completed,
                WorkflowStepKind::Checkpoint,
                1,
            )],
        );
        assert!(!state.is_session_locked_by_workflow("s1"));
        assert!(!state.has_active_workflow_for_session("s1"));
        assert!(!state.is_session_active_for_mutation("s1"));
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);

        let eff_done = state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s1".into(),
                cancelled: false,
                error: None,
            },
            BASE_TS + 500,
        );
        assert!(eff_done.dispatch_next_queued.is_some());
        assert!(!state.queued_prompts.contains_key("s1"));
    }

    #[test]
    fn open_workflows_switches_view_mode_and_select_session_exits_to_chat() {
        use crate::workflow_state::{WorkflowRunFilter, WorkflowTab};
        use agent_desk_core::workflow::{
            WorkflowRun, WorkflowRunStatus, WorkflowStepKind, WorkflowStepRun, WorkflowStepSpec,
            WorkflowStepStatus,
        };

        const BASE_TS: i64 = 1_700_000_000_000;
        let mut s1 = make_session("s1");
        s1.agent_type = AgentType::Antigravity;
        s1.workspace_path = "/tmp/ws1".into();

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1],
            ..WorkspaceSnapshot::default()
        });
        let active_run = WorkflowRun {
            id: "wfr-active".into(),
            name: "Active Run".into(),
            status: WorkflowRunStatus::WaitingCheckpoint,
            current_session_id: "s1".into(),
            current_step_index: 1,
            steps: vec![
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "wfs-0".into(),
                        title: "Draft".into(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Draft".into(),
                        ..Default::default()
                    },
                    status: WorkflowStepStatus::Completed,
                    ..Default::default()
                },
                WorkflowStepRun {
                    spec: WorkflowStepSpec {
                        id: "wfs-1".into(),
                        title: "Approve".into(),
                        kind: WorkflowStepKind::Checkpoint,
                        ..Default::default()
                    },
                    status: WorkflowStepStatus::Waiting,
                    ..Default::default()
                },
            ],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS + 20,
            ..Default::default()
        };
        let done_run = WorkflowRun {
            id: "wfr-done".into(),
            name: "Done Run".into(),
            status: WorkflowRunStatus::Completed,
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS + 10,
            finished_at_ms: Some(BASE_TS + 10),
            ..Default::default()
        };
        state.replace_workflows(Vec::new(), vec![done_run, active_run]);

        assert_eq!(state.active_workflow_runs_count(), 1);
        assert_eq!(
            state
                .active_workflow_for_session("s1")
                .map(|r| r.id.as_str()),
            Some("wfr-active")
        );
        assert_eq!(state.filtered_workflow_runs().len(), 1);
        assert_eq!(
            WorkspaceState::checkpoint_retry_targets(
                state.active_workflow_for_session("s1").unwrap()
            ),
            vec![(0, "Bước 1: Draft".to_string())]
        );

        state.open_workflows(WorkflowTab::Templates, None);
        assert_eq!(state.chat_view_mode, ChatViewMode::Workflows);
        assert_eq!(state.workflows.tab, WorkflowTab::Templates);

        // Background default selection does not yank user out of Workflows view.
        state.select_default_session();
        assert_eq!(state.chat_view_mode, ChatViewMode::Workflows);

        // Opening a specific terminal run reveals it by switching filter to All.
        state.open_workflows(WorkflowTab::Runs, Some("wfr-done".into()));
        assert_eq!(state.workflows.tab, WorkflowTab::Runs);
        assert_eq!(state.workflows.selected_run_id.as_deref(), Some("wfr-done"));
        assert_eq!(state.workflows.filter, WorkflowRunFilter::All);
        assert_eq!(state.filtered_workflow_runs().len(), 2);

        // Explicitly selecting the currently selected session exits Workflows back to Chat.
        state.select_session("s1".into());
        assert_eq!(state.chat_view_mode, ChatViewMode::Chat);

        // Workflow modals track targets and prune deleted attach sessions safely.
        state.open_modal(ActiveModal::WorkflowTemplateEditor {
            template_id: Some("wft-1".into()),
        });
        assert!(matches!(
            state.active_modal,
            ActiveModal::WorkflowTemplateEditor { .. }
        ));
        state.open_modal(ActiveModal::WorkflowRunLauncher {
            template_id: None,
            attach_session_id: Some("s1".into()),
        });
        state.workflows.run_launcher.attach_session_id = Some("s1".into());
        state.prune_deleted_session("s1");
        assert_eq!(
            state.active_modal,
            ActiveModal::WorkflowRunLauncher {
                template_id: None,
                attach_session_id: None,
            }
        );
        assert_eq!(state.workflows.run_launcher.attach_session_id, None);
    }

    #[test]
    fn prune_deleted_session_and_replace_snapshot_clear_run_launcher_session_refs() {
        let mut s1 = make_session("s1");
        s1.agent_type = AgentType::Antigravity;
        let mut s2 = make_session("s2");
        s2.agent_type = AgentType::Antigravity;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1, s2.clone()],
            ..WorkspaceSnapshot::default()
        });

        state.open_modal(ActiveModal::WorkflowRunLauncher {
            template_id: None,
            attach_session_id: Some("s1".into()),
        });
        state.workflows.run_launcher.attach_session_id = Some("s1".into());
        state.workflows.run_launcher.parent_session_id = Some("s1".into());

        state.prune_deleted_session("s1");
        assert_eq!(state.workflows.run_launcher.attach_session_id, None);
        assert_eq!(state.workflows.run_launcher.parent_session_id, None);

        // When replace_snapshot removes s2 remotely, both attach_session_id and parent_session_id prune cleanly.
        state.open_modal(ActiveModal::WorkflowRunLauncher {
            template_id: None,
            attach_session_id: Some("s2".into()),
        });
        state.workflows.run_launcher.attach_session_id = Some("s2".into());
        state.workflows.run_launcher.parent_session_id = Some("s2".into());

        state.replace_snapshot(WorkspaceSnapshot::default());
        assert_eq!(
            state.active_modal,
            ActiveModal::WorkflowRunLauncher {
                template_id: None,
                attach_session_id: None,
            }
        );
        assert_eq!(state.workflows.run_launcher.attach_session_id, None);
        assert_eq!(state.workflows.run_launcher.parent_session_id, None);
    }

    #[test]
    fn select_session_clears_attach_draft_when_switching_sessions() {
        use crate::workflow_state::WorkflowAttachDraft;

        let mut s1 = make_session("s1");
        s1.agent_type = AgentType::Antigravity;
        let mut s2 = make_session("s2");
        s2.agent_type = AgentType::Antigravity;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1, s2],
            ..WorkspaceSnapshot::default()
        });

        state.select_session("s1".into());
        state
            .workflows
            .set_attach(Some(WorkflowAttachDraft::from_custom()));
        state.toggle_workflow_attach_popover();
        assert!(state.workflows.attach.is_some());
        assert!(state.workflows.attach_popover_open);

        // Selecting the same session keeps the attach draft intact while closing composer pickers.
        state.select_session("s1".into());
        assert!(state.workflows.attach.is_some());
        assert!(!state.workflows.attach_popover_open);

        // Opening and closing WorkflowAttachEditor preserves the attach draft.
        state.open_modal(ActiveModal::WorkflowAttachEditor);
        assert_eq!(state.active_modal, ActiveModal::WorkflowAttachEditor);
        state.close_modal();
        assert_eq!(state.active_modal, ActiveModal::None);
        assert!(state.workflows.attach.is_some());

        // Switching to a different session clears the attach draft.
        state.select_session("s2".into());
        assert_eq!(state.workflows.attach, None);
    }

    #[test]
    fn attach_popover_mutual_exclusion_and_close_modal_closes_run_editor() {
        use crate::workflow_state::WorkflowAttachDraft;
        use agent_desk_core::workflow::{
            WorkflowRun, WorkflowRunStatus, WorkflowStepKind, WorkflowStepRun, WorkflowStepSpec,
            WorkflowStepStatus,
        };

        let mut s1 = make_session("s1");
        s1.agent_type = AgentType::Antigravity;
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1],
            ..WorkspaceSnapshot::default()
        });
        state.select_session("s1".into());
        state
            .workflows
            .set_attach(Some(WorkflowAttachDraft::from_custom()));

        // Opening attach popover closes model/skill/header popovers and vice versa.
        state.toggle_model_picker();
        assert!(state.model_picker_open);
        state.toggle_workflow_attach_popover();
        assert!(state.workflows.attach_popover_open);
        assert!(!state.model_picker_open);
        state.toggle_skill_picker();
        assert!(state.skill_picker_open);
        assert!(!state.workflows.attach_popover_open);
        state.toggle_workflow_attach_popover();
        assert!(state.workflows.attach_popover_open);
        assert!(!state.skill_picker_open);
        state.close_composer_pickers();
        assert!(!state.workflows.attach_popover_open);

        // close_modal closes run_editor while preserving attach draft.
        let run = WorkflowRun {
            id: "wfr-1".into(),
            status: WorkflowRunStatus::Running,
            current_step_index: 0,
            steps: vec![WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "step-0".into(),
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: "Work".into(),
                    ..Default::default()
                },
                status: WorkflowStepStatus::Pending,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(state.workflows.open_run_editor(&run));
        assert!(state.workflows.run_editor.is_some());
        state.open_modal(ActiveModal::WorkflowAttachEditor);
        state.close_modal();
        assert_eq!(state.workflows.run_editor, None);
        assert!(state.workflows.attach.is_some());
    }

    #[test]
    fn select_default_session_and_attach_editor_cancel_handle_attach_draft_safely() {
        use crate::workflow_state::WorkflowAttachDraft;

        let mut s1 = make_session("s1");
        s1.agent_type = AgentType::Antigravity;
        s1.project_name = "proj-a".into();
        s1.workspace_path = "/tmp/proj-a".into();

        let mut s2 = make_session("s2");
        s2.agent_type = AgentType::Antigravity;
        s2.project_name = "proj-b".into();
        s2.workspace_path = "/tmp/proj-b".into();

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s1, s2],
            ..WorkspaceSnapshot::default()
        });
        state.select_session("s1".into());

        let mut valid_draft = WorkflowAttachDraft::from_custom();
        valid_draft.steps[0].title = "Verify".into();
        valid_draft.steps[0].prompt = "Run checks".into();
        state.workflows.set_attach(Some(valid_draft.clone()));

        // Selecting a project that still contains s1 keeps selected_session_id and attach.
        state.select_project(Some("proj-a".into()));
        assert_eq!(state.selected_session_id.as_deref(), Some("s1"));
        assert_eq!(state.workflows.attach.as_ref(), Some(&valid_draft));

        // Selecting a project that filters out s1 switches default session and clears attach.
        state.select_project(Some("proj-b".into()));
        assert_eq!(state.selected_session_id.as_deref(), Some("s2"));
        assert_eq!(state.workflows.attach, None);

        // Opening WorkflowAttachEditor with a new draft and closing modal (Cancel/Esc)
        // restores None rather than leaving an uncommitted draft attached.
        assert!(
            state
                .workflows
                .begin_attach_editor(Some(WorkflowAttachDraft::from_custom()))
        );
        state.open_modal(ActiveModal::WorkflowAttachEditor);
        state.close_modal();
        assert_eq!(state.active_modal, ActiveModal::None);
        assert_eq!(state.workflows.attach, None);

        // Editing an existing valid draft and closing modal (Cancel/Esc) restores the original.
        state.workflows.set_attach(Some(valid_draft.clone()));
        assert!(state.workflows.begin_attach_editor(None));
        state.open_modal(ActiveModal::WorkflowAttachEditor);
        if let Some(draft) = &mut state.workflows.attach {
            draft.steps[0].prompt.clear();
        }
        state.close_modal();
        assert_eq!(state.workflows.attach.as_ref(), Some(&valid_draft));

        // Committing valid edits before close_modal keeps the updated draft.
        assert!(state.workflows.begin_attach_editor(None));
        state.open_modal(ActiveModal::WorkflowAttachEditor);
        if let Some(draft) = &mut state.workflows.attach {
            draft.steps[0].title = "Updated".into();
        }
        state
            .workflows
            .commit_attach_editor()
            .expect("valid edits commit");
        state.close_modal();
        assert_eq!(
            state
                .workflows
                .attach
                .as_ref()
                .map(|d| d.steps[0].title.as_str()),
            Some("Updated")
        );
    }

    #[test]
    fn spotlight_empty_state_lists_active_workflow_runs_before_actions() {
        use agent_desk_core::workflow::{
            WorkflowRun, WorkflowRunStatus, WorkflowStepKind, WorkflowStepSpec, WorkflowTemplate,
        };

        let mut active_sess = make_session("s-active");
        active_sess.title = "Active Session".into();
        active_sess.status = SessionStatus::Running;
        active_sess.updated_at_ms = 5_000;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![active_sess],
            ..WorkspaceSnapshot::default()
        });

        let tpl = WorkflowTemplate {
            id: "wft-1".into(),
            name: "Code Review".into(),
            steps: vec![WorkflowStepSpec {
                id: "st-1".into(),
                kind: WorkflowStepKind::AgentPrompt,
                prompt: "Review".into(),
                ..Default::default()
            }],
            ..Default::default()
        };

        let active_run = WorkflowRun {
            id: "wfr-active".into(),
            name: "Nightly Review".into(),
            template_name: "Code Review".into(),
            project_name: "Alpha".into(),
            status: WorkflowRunStatus::Running,
            updated_at_ms: 2_000,
            ..Default::default()
        };
        let done_run = WorkflowRun {
            id: "wfr-done".into(),
            name: "Completed Run".into(),
            template_name: "Code Review".into(),
            project_name: "Alpha".into(),
            status: WorkflowRunStatus::Completed,
            updated_at_ms: 9_000,
            ..Default::default()
        };

        state.replace_workflows(vec![tpl.clone()], vec![done_run.clone(), active_run]);

        let rows = build_spotlight_rows(&state, false, false, "");
        let headers: Vec<&str> = rows
            .iter()
            .filter_map(|row| match row {
                SpotlightRow::SectionHeader(title) => Some(title.as_str()),
                SpotlightRow::Item(_) => None,
            })
            .collect();
        let active_sess_idx = headers
            .iter()
            .position(|h| *h == "Active & Pinned")
            .expect("active sessions header");
        let wf_idx = headers
            .iter()
            .position(|h| *h == "Workflows")
            .expect("Workflows header");
        let actions_idx = headers
            .iter()
            .position(|h| *h == "Quick Actions")
            .expect("Quick Actions header");
        assert!(active_sess_idx < wf_idx && wf_idx < actions_idx);

        // Extract items inside the "Workflows" section.
        let mut in_workflows = false;
        let mut wf_items = Vec::new();
        for row in &rows {
            match row {
                SpotlightRow::SectionHeader(title) => {
                    in_workflows = title == "Workflows";
                }
                SpotlightRow::Item(item) if in_workflows => {
                    wf_items.push(item);
                }
                _ => {}
            }
        }
        assert_eq!(wf_items.len(), 1);
        assert_eq!(
            wf_items[0].kind,
            SpotlightItemKind::WorkflowRun {
                run_id: "wfr-active".into(),
                status: WorkflowRunStatus::Running,
                template_name: "Code Review".into(),
            }
        );
        assert_eq!(wf_items[0].title, "Nightly Review");
        assert_eq!(wf_items[0].subtitle, "Run · Đang chạy · Alpha");

        // Cap of 5 active runs, sorted by updated_at_ms desc then id asc.
        let many_runs = vec![
            WorkflowRun {
                id: "wfr-b".into(),
                name: "Run B".into(),
                status: WorkflowRunStatus::Paused,
                updated_at_ms: 500,
                ..Default::default()
            },
            WorkflowRun {
                id: "wfr-a".into(),
                name: "Run A".into(),
                status: WorkflowRunStatus::WaitingCheckpoint,
                updated_at_ms: 500,
                ..Default::default()
            },
            WorkflowRun {
                id: "wfr-1".into(),
                name: "Run 1".into(),
                status: WorkflowRunStatus::Running,
                updated_at_ms: 100,
                ..Default::default()
            },
            WorkflowRun {
                id: "wfr-2".into(),
                name: "Run 2".into(),
                status: WorkflowRunStatus::Running,
                updated_at_ms: 200,
                ..Default::default()
            },
            WorkflowRun {
                id: "wfr-3".into(),
                name: "Run 3".into(),
                status: WorkflowRunStatus::Running,
                updated_at_ms: 300,
                ..Default::default()
            },
            WorkflowRun {
                id: "wfr-4".into(),
                name: "Run 4".into(),
                status: WorkflowRunStatus::Running,
                updated_at_ms: 400,
                ..Default::default()
            },
            done_run,
        ];
        state.replace_workflows(vec![tpl], many_runs);
        let capped_rows = build_spotlight_rows(&state, false, false, "   ");
        let mut in_wf = false;
        let mut capped_ids = Vec::new();
        for row in &capped_rows {
            match row {
                SpotlightRow::SectionHeader(title) => in_wf = title == "Workflows",
                SpotlightRow::Item(item) if in_wf => {
                    if let SpotlightItemKind::WorkflowRun { run_id, .. } = &item.kind {
                        capped_ids.push(run_id.as_str());
                    }
                }
                _ => {}
            }
        }
        assert_eq!(
            capped_ids,
            vec!["wfr-a", "wfr-b", "wfr-4", "wfr-3", "wfr-2"]
        );
    }

    #[test]
    fn spotlight_search_matches_workflow_template_and_run_names() {
        use agent_desk_core::workflow::{
            WorkflowRun, WorkflowRunStatus, WorkflowStepKind, WorkflowStepSpec, WorkflowTemplate,
        };

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        let tpl = WorkflowTemplate {
            id: "wft-rev".into(),
            name: "Code Review Flow".into(),
            description: "Inspect pull request".into(),
            default_project_name: "Alpha".into(),
            steps: vec![
                WorkflowStepSpec {
                    id: "s1".into(),
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: "Read diff".into(),
                    ..Default::default()
                },
                WorkflowStepSpec {
                    id: "s2".into(),
                    kind: WorkflowStepKind::Checkpoint,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let run = WorkflowRun {
            id: "wfr-dep".into(),
            name: "Deploy Check".into(),
            template_name: "Release Pipeline".into(),
            project_name: "Beta".into(),
            status: WorkflowRunStatus::WaitingCheckpoint,
            updated_at_ms: 1_000,
            ..Default::default()
        };
        state.replace_workflows(vec![tpl], vec![run]);

        let tpl_rows = build_spotlight_rows(&state, false, false, "review");
        let tpl_item = tpl_rows
            .iter()
            .filter_map(SpotlightRow::as_item)
            .find(|item| matches!(&item.kind, SpotlightItemKind::WorkflowTemplate { template_id } if template_id == "wft-rev"))
            .expect("matching workflow template");
        assert_eq!(tpl_item.title, "Code Review Flow");
        assert!(tpl_item.subtitle.contains("Template"));
        assert_eq!(tpl_item.subtitle, "Template · 2 bước");

        let run_rows = build_spotlight_rows(&state, false, false, "deploy");
        let run_item = run_rows
            .iter()
            .filter_map(SpotlightRow::as_item)
            .find(|item| matches!(&item.kind, SpotlightItemKind::WorkflowRun { run_id, .. } if run_id == "wfr-dep"))
            .expect("matching workflow run");
        assert_eq!(run_item.title, "Deploy Check");
        assert!(run_item.subtitle.contains("Chờ duyệt"));
        assert_eq!(run_item.subtitle, "Run · Chờ duyệt · Beta");

        // Secondary field matches (project, status label, description).
        let beta_rows = build_spotlight_rows(&state, false, false, "beta");
        assert!(beta_rows.iter().any(|row| matches!(
            row.as_item(),
            Some(SpotlightItem {
                kind: SpotlightItemKind::WorkflowRun { run_id, .. },
                ..
            }) if run_id == "wfr-dep"
        )));

        let alpha_rows = build_spotlight_rows(&state, false, false, "alpha");
        assert!(alpha_rows.iter().any(|row| matches!(
            row.as_item(),
            Some(SpotlightItem {
                kind: SpotlightItemKind::WorkflowTemplate { template_id },
                ..
            }) if template_id == "wft-rev"
        )));
    }

    #[test]
    fn spotlight_workflow_identity_keys_are_stable_and_distinct() {
        use agent_desk_core::workflow::{WorkflowRun, WorkflowRunStatus, WorkflowTemplate};

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        let tpl = WorkflowTemplate {
            id: "wft-1".into(),
            name: "Shared Name".into(),
            ..Default::default()
        };
        let run = WorkflowRun {
            id: "wfr-1".into(),
            name: "Shared Name".into(),
            status: WorkflowRunStatus::Running,
            updated_at_ms: 100,
            ..Default::default()
        };
        state.replace_workflows(vec![tpl], vec![run]);

        let first = build_spotlight_rows(&state, false, false, "shared");
        let second = build_spotlight_rows(&state, false, false, "shared");

        let keys_first: Vec<String> = first
            .iter()
            .filter_map(SpotlightRow::as_item)
            .map(SpotlightItem::identity_key)
            .collect();
        let keys_second: Vec<String> = second
            .iter()
            .filter_map(SpotlightRow::as_item)
            .map(SpotlightItem::identity_key)
            .collect();

        assert_eq!(keys_first, keys_second);
        assert!(keys_first.contains(&"workflow-template:wft-1".to_string()));
        assert!(keys_first.contains(&"workflow-run:wfr-1".to_string()));
        assert_ne!("workflow-template:wft-1", "workflow-run:wfr-1");
    }

    #[test]
    fn spotlight_search_includes_enabled_and_disabled_automation_jobs() {
        use agent_desk_core::automation::{AutomationAction, AutomationActionKind, AutomationJob};

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.automations.jobs = vec![
            AutomationJob {
                id: "aut-off".into(),
                name: "Báo cáo sáng".into(),
                enabled: false,
                updated_at_ms: 200,
                action: AutomationAction {
                    kind: AutomationActionKind::Session,
                    project_name: "agent-desk".into(),
                    ..Default::default()
                },
                ..Default::default()
            },
            AutomationJob {
                id: "aut-on".into(),
                name: "Báo cáo sáng".into(),
                enabled: true,
                updated_at_ms: 100,
                action: AutomationAction {
                    kind: AutomationActionKind::Workflow,
                    template_name: "Daily Sync".into(),
                    project_name: "agent-desk".into(),
                    ..Default::default()
                },
                ..Default::default()
            },
        ];

        // Accent-insensitive Vietnamese query matches both, enabled job ranked higher on tie.
        let rows = build_spotlight_rows(&state, false, false, "bao cao sang");
        let keys: Vec<String> = rows
            .iter()
            .filter_map(SpotlightRow::as_item)
            .filter(|item| matches!(item.kind, SpotlightItemKind::AutomationJob { .. }))
            .map(SpotlightItem::identity_key)
            .collect();
        assert_eq!(
            keys,
            vec![
                "automation-job:aut-on".to_string(),
                "automation-job:aut-off".to_string()
            ]
        );
    }

    fn test_upload_attachment(id: &str) -> PromptAttachment {
        PromptAttachment {
            id: id.into(),
            kind: "upload".into(),
            name: format!("{id}.png"),
            rel_path: String::new(),
            mime_type: "image/png".into(),
            size_bytes: 10,
            is_image: true,
        }
    }

    #[test]
    fn image_lightbox_is_independent_of_active_modal() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        assert!(state.image_lightbox.is_none());
        assert_eq!(state.active_modal, ActiveModal::None);

        state.open_modal(ActiveModal::Spotlight);
        state.open_image_lightbox(PathBuf::from("/tmp/pic.png"), "pic.png".into());
        let lb = state.image_lightbox.as_ref().expect("lightbox open");
        assert_eq!(lb.path, PathBuf::from("/tmp/pic.png"));
        assert_eq!(lb.name, "pic.png");
        // Opening the lightbox must NOT replace or close the active modal.
        assert_eq!(state.active_modal, ActiveModal::Spotlight);

        state.close_image_lightbox();
        assert!(state.image_lightbox.is_none());
        assert_eq!(state.active_modal, ActiveModal::Spotlight);

        state.close_modal();
        assert_eq!(state.active_modal, ActiveModal::None);
    }

    #[test]
    fn protected_attachment_upload_ids_aggregate_all_live_holders() {
        use crate::attachment_state::ComposerAttachmentItem;
        use crate::workflow_state::{
            WorkflowAttachDraft, WorkflowRunStepsEditorDraft, WorkflowStepDraft,
        };

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());

        // Composer draft chip.
        state
            .attachments
            .add_ready_item(
                "new",
                ComposerAttachmentItem::ready_upload(0, test_upload_attachment("draft-1"), None),
            )
            .expect("add draft chip");

        // Queued prompt attachment.
        state.queued_prompts.insert(
            "s1".into(),
            VecDeque::from([QueuedPrompt {
                id: 1,
                prompt: "later".into(),
                model: None,
                agent_type: None,
                attachments: vec![test_upload_attachment("queued-1")],
            }]),
        );

        // Workflow attach draft step attachment.
        let mut attach = WorkflowAttachDraft::from_custom();
        attach.steps[0].prompt = "Run".into();
        attach.steps[0].attachments = vec![test_upload_attachment("attach-1")];
        state.workflows.attach = Some(attach);

        // Run launcher custom step attachment.
        state.workflows.run_launcher.custom_steps[0].prompt = "Step".into();
        state.workflows.run_launcher.custom_steps[0].attachments =
            vec![test_upload_attachment("launcher-1")];

        // Run editor tail + locked step attachments.
        let mut tail_step = WorkflowStepDraft::agent_prompt(
            agent_desk_core::workflow::WorkflowSessionMode::Continue,
        );
        tail_step.prompt = "Tail".into();
        tail_step.attachments = vec![test_upload_attachment("editor-1")];
        let mut locked_step = WorkflowStepDraft::agent_prompt(
            agent_desk_core::workflow::WorkflowSessionMode::Continue,
        );
        locked_step.prompt = "Locked".into();
        locked_step.attachments = vec![test_upload_attachment("locked-1")];
        state.workflows.run_editor = Some(WorkflowRunStepsEditorDraft {
            run_id: "wfr-1".into(),
            locked_steps: vec![locked_step],
            steps: vec![tail_step],
            active_step_index: 0,
            workspace_path: "/tmp/ws".into(),
            project_name: "ws".into(),
            error: None,
            submitting: false,
        });

        // Step-editor created draft ids + in-flight submit ids.
        state
            .workflows
            .step_attachment_ui
            .created_draft_upload_ids
            .insert("stepdraft-1".into());
        state
            .workflows
            .in_flight_upload_ids
            .insert("inflight-1".into());

        let ids = state.protected_attachment_upload_ids();
        for expected in [
            "draft-1",
            "queued-1",
            "attach-1",
            "launcher-1",
            "editor-1",
            "locked-1",
            "stepdraft-1",
            "inflight-1",
        ] {
            assert!(ids.contains(expected), "missing protected id {expected}");
        }
        assert_eq!(ids.len(), 8);
    }

    #[test]
    fn multi_agent_model_catalog_isolates_agents_and_resets_draft_selection_on_switch() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![Project {
                id: "p1".into(),
                name: "Alpha".into(),
                path: "/tmp/ws-alpha".into(),
                ..Default::default()
            }],
            sessions: vec![Session {
                id: "codex-1".into(),
                agent_type: AgentType::Codex,
                workspace_path: "/tmp/ws-alpha".into(),
                project_name: "Alpha".into(),
                title: "Codex Chat".into(),
                status: SessionStatus::Idle,
                ..Default::default()
            }],
            ..Default::default()
        });

        let agy_models = vec![AgentModelInfo {
            id: "gemini-2.5-pro".into(),
            name: "Gemini 2.5 Pro".into(),
            provider: String::new(),
            is_default: true,
        }];
        let codex_models = vec![
            AgentModelInfo {
                id: "gpt-5-codex".into(),
                name: "GPT-5 Codex".into(),
                provider: "openai".into(),
                is_default: true,
            },
            AgentModelInfo {
                id: "gpt-5-mini".into(),
                name: "GPT-5 Mini".into(),
                provider: "openai".into(),
                is_default: false,
            },
        ];
        let _ = state.apply_acp_event(
            AcpEvent::ModelsDiscovered {
                agent_type: Some(AgentType::Antigravity),
                session_id: None,
                models: agy_models.clone(),
                current_model_id: Some("gemini-2.5-pro".into()),
            },
            100,
        );
        let _ = state.apply_acp_event(
            AcpEvent::ModelsDiscovered {
                agent_type: Some(AgentType::Codex),
                session_id: Some("codex-1".into()),
                models: codex_models.clone(),
                current_model_id: Some("gpt-5-codex".into()),
            },
            200,
        );

        assert_eq!(state.available_models, agy_models);
        assert_eq!(state.default_model_id.as_deref(), Some("gemini-2.5-pro"));
        assert_eq!(
            state.models_for_agent(&AgentType::Codex),
            codex_models.as_slice()
        );
        assert_eq!(
            state
                .default_model_id_for_agent(&AgentType::Codex)
                .as_deref(),
            Some("gpt-5-codex")
        );
        assert_eq!(
            state.model_display_label_for_agent(&AgentType::Codex, None),
            "Mặc định (Codex)"
        );
        assert_eq!(
            state.model_display_label_for_agent(&AgentType::Codex, Some("gpt-5-mini")),
            "GPT-5 Mini"
        );
        assert_eq!(
            state.effective_model_for_active().as_deref(),
            Some("gpt-5-codex")
        );
        state.set_model_for_active(Some("gpt-5-mini".into()));
        assert_eq!(
            state.effective_model_for_active().as_deref(),
            Some("gpt-5-mini")
        );

        // Switching draft agent clears draft_selected_model and closes picker.
        assert!(state.begin_new_session_draft().is_ok());
        state.set_draft_agent_type(AgentType::Antigravity);
        state.set_model_for_active(Some("gemini-2.5-pro".into()));
        state.model_picker_open = true;
        state.set_draft_agent_type(AgentType::Codex);
        assert_eq!(state.draft_selected_model, None);
        assert!(!state.model_picker_open);
        assert_eq!(
            state.effective_model_for_active().as_deref(),
            Some("gpt-5-codex")
        );

        // apply_models_catalog updates all 6 slices and mirrors Antigravity.
        let mut catalog = AgentModelCatalog::default();
        catalog.set_models_for(
            &AgentType::OpenCode,
            vec![AgentModelInfo {
                id: "anthropic/claude-opus-4".into(),
                name: "claude-opus-4".into(),
                provider: "anthropic".into(),
                is_default: true,
            }],
            None,
            Some(300),
        );
        state.apply_models_catalog(catalog);
        assert_eq!(state.available_models.len(), 0);
        assert_eq!(state.default_model_id, None);
        assert_eq!(
            state.models_for_agent(&AgentType::OpenCode)[0].id,
            "anthropic/claude-opus-4"
        );
    }

    #[test]
    fn mid_session_agent_switch_isolates_models_remembers_per_agent_and_captures_queue_agent() {
        let mut s = make_session("s-handoff");
        s.agent_type = AgentType::Antigravity;
        s.model = "gemini-2.5-pro".into();
        s.workspace_path = "/ws/app".into();
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![s],
            ..WorkspaceSnapshot::default()
        });
        let mut catalog = AgentModelCatalog::default();
        catalog.set_models_for(
            &AgentType::Codex,
            vec![AgentModelInfo {
                id: "gpt-5-codex".into(),
                name: "GPT-5 Codex".into(),
                provider: "openai".into(),
                is_default: true,
            }],
            None,
            Some(100),
        );
        state.apply_models_catalog(catalog);

        // Toggle pickers mutually exclusively.
        state.toggle_agent_picker();
        assert!(state.agent_picker_open);
        assert!(!state.model_picker_open);
        state.toggle_model_picker();
        assert!(!state.agent_picker_open);
        assert!(state.model_picker_open);
        state.toggle_agent_picker();
        assert!(state.agent_picker_open);
        state.close_composer_pickers();
        assert!(!state.agent_picker_open);

        // Remember explicit Antigravity model, then switch to Codex: must NOT leak gemini-2.5-pro.
        state.set_model_for_active(Some("gemini-2.5-flash".into()));
        state.set_session_target_agent("s-handoff", AgentType::Codex);
        assert_eq!(state.active_composer_agent_type(), AgentType::Codex);
        assert_eq!(
            state.effective_model_for_active().as_deref(),
            Some("gpt-5-codex")
        );

        // Queue while switched captures target agent.
        let queued =
            state.enqueue_prompt("s-handoff", "run codex".into(), Some("gpt-5-mini".into()));
        assert_eq!(queued.agent_type, Some(AgentType::Codex));
        assert_eq!(queued.model.as_deref(), Some("gpt-5-mini"));

        // Pick Codex model, switch back to Antigravity -> restores gemini-2.5-flash.
        state.set_model_for_active(Some("gpt-5-mini".into()));
        state.set_session_target_agent("s-handoff", AgentType::Antigravity);
        assert_eq!(state.active_composer_agent_type(), AgentType::Antigravity);
        assert_eq!(
            state.effective_model_for_active().as_deref(),
            Some("gemini-2.5-flash")
        );

        // Switch back to Codex -> restores gpt-5-mini.
        state.set_session_target_agent("s-handoff", AgentType::Codex);
        assert_eq!(
            state.effective_model_for_active().as_deref(),
            Some("gpt-5-mini")
        );

        // When snapshot updates session.agent_type to Codex, redundant override is pruned.
        let mut updated = make_session("s-handoff");
        updated.agent_type = AgentType::Codex;
        updated.is_multi_agent = true;
        updated.model = "gpt-5-mini".into();
        updated.workspace_path = "/ws/app".into();
        state.replace_snapshot(WorkspaceSnapshot {
            sessions: vec![updated],
            ..WorkspaceSnapshot::default()
        });
        assert!(!state.selected_agent_by_session.contains_key("s-handoff"));
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);
    }

    fn make_idle_session(id: &str, completed_at_ms: Option<i64>) -> Session {
        let mut sess = make_session(id);
        sess.status = SessionStatus::Idle;
        sess.last_completed_at_ms = completed_at_ms;
        sess
    }

    fn streaming_turn_for_test() -> StreamingTurn {
        StreamingTurn {
            user_prompt: "hi".into(),
            assistant_text: String::new(),
            thinking_text: String::new(),
            activity: String::new(),
            started_at_ms: 1000,
            attachments: Vec::new(),
            baseline_user_count: None,
            ..StreamingTurn::default()
        }
    }

    #[test]
    fn recently_finished_window_boundaries() {
        let now = 1_700_000_000_000i64;
        // Inside the 10-minute window (599_999ms ago) -> finished.
        assert!(is_recently_finished_session(
            SessionStatus::Idle,
            Some(now - 599_999),
            now
        ));
        // Exactly at the window edge (600_000ms ago) -> excluded.
        assert!(!is_recently_finished_session(
            SessionStatus::Idle,
            Some(now - 600_000),
            now
        ));
        // Future timestamps tolerated up to the 60s clock skew.
        assert!(is_recently_finished_session(
            SessionStatus::Idle,
            Some(now + RECENTLY_FINISHED_CLOCK_SKEW_MS),
            now
        ));
        assert!(!is_recently_finished_session(
            SessionStatus::Idle,
            Some(now + RECENTLY_FINISHED_CLOCK_SKEW_MS + 1),
            now
        ));
        // Effective running/waiting statuses are never "recently finished".
        assert!(!is_recently_finished_session(
            SessionStatus::Running,
            Some(now - 1_000),
            now
        ));
        assert!(!is_recently_finished_session(
            SessionStatus::WaitingPermission,
            Some(now - 1_000),
            now
        ));
        // Missing completion timestamp -> excluded.
        assert!(!is_recently_finished_session(
            SessionStatus::Idle,
            None,
            now
        ));
    }

    #[test]
    fn status_filter_flags_are_mutually_exclusive_and_roundtrip() {
        let snapshot = WorkspaceSnapshot {
            sessions: vec![make_idle_session("s1", Some(1_000))],
            ..WorkspaceSnapshot::default()
        };
        let mut state = WorkspaceState::new(snapshot);
        assert_eq!(state.status_filter(), SessionStatusFilter::All);
        assert!(!state.only_active);
        assert!(!state.finished_only);

        state.set_status_filter(SessionStatusFilter::Running);
        assert!(state.only_active);
        assert!(!state.finished_only);
        assert_eq!(state.status_filter(), SessionStatusFilter::Running);

        state.set_status_filter(SessionStatusFilter::RecentlyFinished);
        assert!(!state.only_active);
        assert!(state.finished_only);
        assert_eq!(state.status_filter(), SessionStatusFilter::RecentlyFinished);

        // Toggling Running on must clear finished_only.
        state.toggle_only_active();
        assert!(state.only_active);
        assert!(!state.finished_only);
        assert_eq!(state.status_filter(), SessionStatusFilter::Running);

        // Setting All must clear finished_only; setting RecentlyFinished clears only_active.
        state.set_status_filter(SessionStatusFilter::RecentlyFinished);
        state.set_status_filter(SessionStatusFilter::All);
        assert!(!state.finished_only);
        assert!(!state.only_active);
        state.set_status_filter(SessionStatusFilter::RecentlyFinished);
        assert!(state.finished_only);
        assert!(!state.only_active);

        state.set_status_filter(SessionStatusFilter::All);
        assert!(!state.only_active);
        assert!(!state.finished_only);
        assert_eq!(state.status_filter(), SessionStatusFilter::All);
    }

    #[test]
    fn recently_finished_and_running_are_mutually_exclusive_with_effective_status() {
        let now = 1_700_000_000_000i64;
        // Raw Idle session with an in-flight turn counts as Running, not finished.
        let mut s_live = make_idle_session("s-live", Some(now - 5_000));
        s_live.status = SessionStatus::Idle;
        // Raw Idle session genuinely finished recently.
        let s_done = make_idle_session("s-done", Some(now - 30_000));
        // Raw Running session (no live overlay) stays Running.
        let mut s_run = make_session("s-run");
        s_run.status = SessionStatus::Running;
        s_run.last_completed_at_ms = Some(now - 10_000);

        let snapshot = WorkspaceSnapshot {
            sessions: vec![s_live, s_done, s_run],
            ..WorkspaceSnapshot::default()
        };
        let mut state = WorkspaceState::new(snapshot);
        state
            .streaming_turns
            .insert("s-live".into(), streaming_turn_for_test());

        assert_eq!(
            state.effective_session_status(&state.snapshot.sessions[0]),
            SessionStatus::Running
        );
        assert_eq!(state.running_session_count(), 2);
        assert_eq!(state.recently_finished_count(now), 1);

        state.set_status_filter(SessionStatusFilter::RecentlyFinished);
        let finished_ids: Vec<&str> = state
            .filtered_sessions_at(now)
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(finished_ids, vec!["s-done"]);

        state.set_status_filter(SessionStatusFilter::Running);
        let running_ids: Vec<&str> = state
            .filtered_sessions_at(now)
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(running_ids, vec!["s-live", "s-run"]);
    }

    #[test]
    fn filtered_sessions_respects_recently_finished_and_other_filters() {
        let now = 1_700_000_000_000i64;
        let mut s_fin_a = make_idle_session("s-fin-a", Some(now - 1_000));
        s_fin_a.project_name = "alpha".into();
        s_fin_a.label_ids = vec!["l1".into()];
        let mut s_fin_b = make_idle_session("s-fin-b", Some(now - 2_000));
        s_fin_b.project_name = "beta".into();
        let s_old = make_idle_session("s-old", Some(now - 700_000));
        let s_no_ts = make_idle_session("s-no-ts", None);
        let mut s_err = make_session("s-err");
        s_err.status = SessionStatus::Error;
        s_err.last_completed_at_ms = Some(now - 500);

        let snapshot = WorkspaceSnapshot {
            labels: vec![SessionLabel {
                id: "l1".into(),
                name: "Bug".into(),
                color: "red".into(),
            }],
            sessions: vec![s_fin_a, s_fin_b, s_old, s_no_ts, s_err],
            ..WorkspaceSnapshot::default()
        };
        let mut state = WorkspaceState::new(snapshot);

        state.set_status_filter(SessionStatusFilter::RecentlyFinished);
        let ids: Vec<&str> = state
            .filtered_sessions_at(now)
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(ids, vec!["s-fin-a", "s-fin-b"]);

        // finished_only combines with project/group/lifecycle/label filters.
        state.select_project(Some("alpha".into()));
        assert!(state.finished_only);
        let ids: Vec<&str> = state
            .filtered_sessions_at(now)
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(ids, vec!["s-fin-a"]);

        state.select_project(None);
        state.select_label(Some("l1".into()));
        let ids: Vec<&str> = state
            .filtered_sessions_at(now)
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(ids, vec!["s-fin-a"]);

        // Clearing label keeps finished_only; clearing all filters removes it.
        state.select_label(None);
        assert!(state.finished_only);
        state.clear_filters();
        assert!(!state.finished_only);
        assert_eq!(state.status_filter(), SessionStatusFilter::All);
    }

    #[test]
    fn has_active_filters_and_clear_filters_cover_finished_only() {
        let snapshot = WorkspaceSnapshot {
            sessions: vec![make_idle_session("s1", Some(1_000))],
            ..WorkspaceSnapshot::default()
        };
        let mut state = WorkspaceState::new(snapshot);
        assert!(!state.has_active_filters());

        state.set_status_filter(SessionStatusFilter::RecentlyFinished);
        assert!(state.finished_only);
        assert!(state.has_active_filters());
        assert_eq!(state.status_filter(), SessionStatusFilter::RecentlyFinished);

        state.clear_filters();
        assert!(!state.finished_only);
        assert!(!state.only_active);
        assert!(!state.has_active_filters());
        assert_eq!(state.status_filter(), SessionStatusFilter::All);

        // Spotlight selection paths that clear competing filters also clear finished_only.
        state.set_status_filter(SessionStatusFilter::RecentlyFinished);
        state.select_project_from_spotlight("alpha");
        assert!(!state.finished_only);
        assert!(!state.only_active);

        state.set_status_filter(SessionStatusFilter::RecentlyFinished);
        state.select_session_from_spotlight("s1");
        // "s1" is visible under finished_only only if its ts is recent; with ts=1000 it is not,
        // so the spotlight path clears competing filters including finished_only.
        assert!(!state.finished_only);
    }

    #[test]
    fn tool_group_and_branch_divider_in_build_chat_rows() {
        use crate::state::{ChatRow, is_tool_only_message, tool_group_summary_badges};
        use agent_desk_core::models::SessionBranchOrigin;

        let tool_1 = ChatMessage {
            id: "t1".into(),
            session_id: "s1".into(),
            role: "tool".into(),
            tool_name: "read_file".into(),
            content: "Tool: read_file".into(),
            step_index: 1,
            ..Default::default()
        };
        let tool_2 = ChatMessage {
            id: "t2".into(),
            session_id: "s1".into(),
            role: "assistant".into(),
            tool_name: "run_command".into(),
            content: "Running command: cargo test".into(),
            step_index: 2,
            ..Default::default()
        };
        let tool_3 = ChatMessage {
            id: "t3".into(),
            session_id: "s1".into(),
            role: "assistant".into(),
            tool_name: "read_file".into(),
            content: "".into(),
            step_index: 3,
            ..Default::default()
        };
        let tool_4 = ChatMessage {
            id: "t4".into(),
            session_id: "s1".into(),
            role: "tool".into(),
            tool_name: "web_search".into(),
            step_index: 4,
            ..Default::default()
        };
        let tool_5 = ChatMessage {
            id: "t5".into(),
            session_id: "s1".into(),
            role: "tool".into(),
            tool_name: "grep".into(),
            step_index: 5,
            ..Default::default()
        };
        let tool_6 = ChatMessage {
            id: "t6".into(),
            session_id: "s1".into(),
            role: "tool".into(),
            tool_name: "".into(),
            step_index: 6,
            ..Default::default()
        };
        let assistant_with_thinking = ChatMessage {
            id: "a_think".into(),
            session_id: "s1".into(),
            role: "assistant".into(),
            thinking: "Considering options".into(),
            content: "".into(),
            step_index: 7,
            ..Default::default()
        };
        let ctx_user = ChatMessage {
            id: "u0".into(),
            session_id: "s1".into(),
            role: "user".into(),
            content: "Inherited question".into(),
            is_branch_context: true,
            step_index: 0,
            ..Default::default()
        };
        let reply = ChatMessage {
            id: "a_final".into(),
            session_id: "s1".into(),
            role: "assistant".into(),
            content: "All done.".into(),
            step_index: 8,
            ..Default::default()
        };

        assert!(is_tool_only_message(&tool_1));
        assert!(is_tool_only_message(&tool_2));
        assert!(is_tool_only_message(&tool_3));
        assert!(!is_tool_only_message(&assistant_with_thinking));
        assert!(!is_tool_only_message(&reply));

        let mut sess = make_session("s1");
        sess.branch_origin = Some(SessionBranchOrigin {
            source_session_id: "src".into(),
            source_session_title: "Source Chat".into(),
            source_step_index: 0,
            snapshot_count: 1,
            created_at_ms: 0,
        });
        let snapshot = WorkspaceSnapshot {
            sessions: vec![sess],
            ..WorkspaceSnapshot::default()
        };
        let mut state = WorkspaceState::new(snapshot);
        state.selected_session_id = Some("s1".into());
        state.set_messages(
            "s1".into(),
            vec![
                ctx_user,
                tool_1,
                tool_2,
                tool_3,
                tool_4,
                tool_5,
                tool_6,
                assistant_with_thinking,
                reply,
            ],
        );

        let rows = state.build_chat_rows();
        assert_eq!(
            rows,
            vec![
                ChatRow::Message { message_index: 0 },
                ChatRow::BranchDivider,
                ChatRow::ToolGroup {
                    message_indices: vec![1, 2, 3, 4, 5, 6]
                },
                ChatRow::Message { message_index: 7 },
                ChatRow::Message { message_index: 8 },
            ]
        );

        let msgs = state.messages_by_session.get("s1").expect("messages");
        let badges = tool_group_summary_badges(msgs, &[1, 2, 3, 4, 5, 6]);
        assert_eq!(
            badges,
            vec![
                ("read_file".to_string(), 2),
                ("run_command".to_string(), 1),
                ("web_search".to_string(), 1),
                ("grep".to_string(), 1),
            ]
        );
        let thinking_badges = tool_group_summary_badges(msgs, &[6]);
        assert_eq!(thinking_badges, vec![("thinking".to_string(), 1)]);

        // Branched session without any is_branch_context messages inserts BranchDivider at top.
        state.set_messages("s1".into(), vec![make_message("m_only", "s1", 1)]);
        assert_eq!(
            state.build_chat_rows(),
            vec![
                ChatRow::BranchDivider,
                ChatRow::Message { message_index: 0 },
            ]
        );

        assert!(!state.is_tool_group_expanded("t1"));
        state.toggle_tool_group("t1");
        assert!(state.is_tool_group_expanded("t1"));
        state.toggle_tool_group("t1");
        assert!(!state.is_tool_group_expanded("t1"));
    }

    #[test]
    fn spotlight_type_filter_preview_and_context_actions() {
        use crate::state::{
            SpotlightContextActionId, SpotlightItemKind, SpotlightPaneFocus, SpotlightRow,
            SpotlightState, SpotlightTypeFilter, build_spotlight_context_actions,
            build_spotlight_preview, build_spotlight_rows, filter_spotlight_rows_by_type,
        };

        let mut sess = make_session("s1");
        sess.title = "Fix auth bug".into();
        sess.project_name = "alpha".into();
        sess.workspace_path = "/tmp/alpha".into();
        let snapshot = WorkspaceSnapshot {
            sessions: vec![sess],
            ..WorkspaceSnapshot::default()
        };
        let state = WorkspaceState::new(snapshot);
        let all_rows = build_spotlight_rows(&state, false, false, "");

        let session_rows =
            filter_spotlight_rows_by_type(all_rows.clone(), SpotlightTypeFilter::Sessions);
        assert!(session_rows.iter().all(|r| match r {
            SpotlightRow::SectionHeader(_) => true,
            SpotlightRow::Item(it) => {
                matches!(it.kind, SpotlightItemKind::Session { .. })
            }
        }));
        let project_rows =
            filter_spotlight_rows_by_type(all_rows.clone(), SpotlightTypeFilter::Projects);
        assert!(project_rows.iter().any(|r| {
            matches!(
                r.as_item().map(|i| &i.kind),
                Some(SpotlightItemKind::Project { .. })
            )
        }));
        let action_rows = filter_spotlight_rows_by_type(all_rows, SpotlightTypeFilter::Actions);
        assert!(action_rows.iter().any(|r| {
            matches!(
                r.as_item().map(|i| &i.kind),
                Some(SpotlightItemKind::Action { .. })
            )
        }));

        let sess_item = session_rows
            .iter()
            .find_map(|r| r.as_item())
            .expect("session item");
        let preview = build_spotlight_preview(&state, sess_item);
        assert_eq!(preview.title, "Fix auth bug");
        let actions = build_spotlight_context_actions(&state, sess_item);
        assert!(
            actions
                .iter()
                .any(|a| a.id == SpotlightContextActionId::OpenSession)
        );
        assert!(
            actions
                .iter()
                .any(|a| a.id == SpotlightContextActionId::OpenInSplit)
        );
        assert!(
            actions
                .iter()
                .any(|a| a.id == SpotlightContextActionId::DeleteSession)
        );

        let mut sp = SpotlightState::default();
        assert_eq!(sp.active_pane, SpotlightPaneFocus::Results);
        sp.set_type_filter(SpotlightTypeFilter::Sessions);
        assert_eq!(sp.type_filter, SpotlightTypeFilter::Sessions);
        sp.focus_actions_pane_for(&actions);
        assert_eq!(sp.active_pane, SpotlightPaneFocus::Actions);
        sp.move_action_selection(1, &actions);
        assert!(sp.selected_action_index < actions.len());
        sp.focus_results_pane();
        assert_eq!(sp.active_pane, SpotlightPaneFocus::Results);
    }

    #[test]
    fn spotlight_go_parity_counts_preview_actions_and_hover_state() {
        use crate::state::{
            SpotlightBadgeTone, SpotlightContextActionId, SpotlightPaneFocus, SpotlightStatusDot,
            SpotlightTypeFilter, build_spotlight_context_actions, build_spotlight_preview,
        };

        // Filter chip order matches Go: All, Projects, Groups, Sessions, Actions
        assert_eq!(
            SpotlightTypeFilter::ALL,
            [
                SpotlightTypeFilter::All,
                SpotlightTypeFilter::Projects,
                SpotlightTypeFilter::Groups,
                SpotlightTypeFilter::Sessions,
                SpotlightTypeFilter::Actions,
            ]
        );

        let mut sess = make_session("s1");
        sess.title = "Fix spotlight".into();
        sess.project_name = "Alpha".into();
        sess.workspace_path = "/tmp/alpha".into();
        sess.status = SessionStatus::Running;
        sess.pinned_at_ms = Some(10_000);
        sess.label_ids = vec!["lbl-1".into()];
        sess.summary = "Investigating Spotlight UI differences".into();

        let mut sub = make_session("s2");
        sub.title = "Sub investigation".into();
        sub.project_name = "Alpha".into();
        sub.parent_session_id = "s1".into();
        sub.status = SessionStatus::WaitingPermission;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![Project {
                id: "p1".into(),
                name: "Alpha".into(),
                path: "/tmp/alpha".into(),
                ..Project::default()
            }],
            labels: vec![SessionLabel {
                id: "lbl-1".into(),
                name: "UI".into(),
                color: "blue".into(),
            }],
            sessions: vec![sess, sub],
            ..WorkspaceSnapshot::default()
        });
        state.auto_approve.projects.insert("alpha".into(), true);

        state.refresh_spotlight(false, false, "");
        assert_eq!(state.spotlight.type_counts.sessions, 2);
        assert_eq!(state.spotlight.type_counts.projects, 1);
        assert_eq!(state.spotlight.type_counts.actions, 27);
        assert_eq!(state.spotlight.type_counts.all, 2 + 1 + 27);

        // Filtering to Sessions keeps unfiltered chip counts intact (like Go)
        state
            .spotlight
            .set_type_filter(SpotlightTypeFilter::Sessions);
        state.refresh_spotlight(false, false, "");
        assert_eq!(state.spotlight.type_counts.projects, 1);
        assert_eq!(state.spotlight.type_counts.sessions, 2);

        // Preview metadata matches Go semantic tones, status dot, labels & summary
        let s1_item = state
            .spotlight
            .rows
            .iter()
            .filter_map(SpotlightRow::as_item)
            .find(|it| it.identity_key() == "session:s1")
            .expect("s1 item");
        let preview = build_spotlight_preview(&state, s1_item);
        assert_eq!(preview.status_dot, Some(SpotlightStatusDot::Run));
        assert_eq!(preview.label_ids, vec!["lbl-1".to_string()]);
        assert_eq!(
            preview.summary_text.as_deref(),
            Some("Investigating Spotlight UI differences")
        );
        assert!(
            preview
                .badges
                .iter()
                .any(|b| b.label == "Pinned" && b.tone == SpotlightBadgeTone::Warn)
        );
        assert_eq!(preview.project_name_for_color.as_deref(), Some("Alpha"));

        // Session actions include SplitDown and Pin badge
        let actions = build_spotlight_context_actions(&state, s1_item);
        assert!(
            actions
                .iter()
                .any(|a| a.id == SpotlightContextActionId::SplitDown)
        );
        let pin_act = actions
            .iter()
            .find(|a| a.id == SpotlightContextActionId::TogglePin)
            .expect("toggle pin");
        assert_eq!(pin_act.badge.as_deref(), Some("Pinned"));

        // Project preview carries Positive Auto-Approve badge & Warn dot (because s2 is waiting)
        state
            .spotlight
            .set_type_filter(SpotlightTypeFilter::Projects);
        state.refresh_spotlight(false, false, "");
        let proj_item = state.active_spotlight_item().expect("project item").clone();
        let proj_preview = build_spotlight_preview(&state, &proj_item);
        assert_eq!(proj_preview.status_dot, Some(SpotlightStatusDot::Warn));
        assert!(
            proj_preview
                .badges
                .iter()
                .any(|b| b.label == "Auto-Approve: On" && b.tone == SpotlightBadgeTone::Positive)
        );
        let proj_actions = build_spotlight_context_actions(&state, &proj_item);
        let auto_act = proj_actions
            .iter()
            .find(|a| a.id == SpotlightContextActionId::ToggleProjectAutoApprove)
            .expect("auto approve action");
        assert_eq!(auto_act.badge.as_deref(), Some("On"));

        // Hover row / action updates selection cleanly
        state.spotlight.set_type_filter(SpotlightTypeFilter::All);
        state.refresh_spotlight(false, false, "");
        let second_item_ix = state
            .spotlight
            .rows
            .iter()
            .enumerate()
            .filter_map(|(ix, r)| r.is_selectable().then_some(ix))
            .nth(1)
            .expect("second selectable row");
        assert!(state.spotlight.highlight_row(second_item_ix));
        assert_eq!(state.spotlight.selected_row_index, Some(second_item_ix));
        assert_eq!(state.spotlight.active_pane, SpotlightPaneFocus::Results);
        // Header row index is ignored by highlight_row
        assert!(!state.spotlight.highlight_row(0));
        // focus_actions_pane_for skips disabled first actions
        let mut fake_actions = actions.clone();
        fake_actions[0].disabled = true;
        state.spotlight.focus_actions_pane_for(&fake_actions);
        assert_eq!(state.spotlight.active_pane, SpotlightPaneFocus::Actions);
        assert_eq!(state.spotlight.selected_action_index, 1);
    }

    #[test]
    fn streaming_user_bubble_deduplicates_persisted_image_and_text_messages() {
        let img = PromptAttachment {
            id: "att-img-1".to_string(),
            kind: "upload".to_string(),
            name: "screenshot.png".to_string(),
            rel_path: String::new(),
            mime_type: "image/png".to_string(),
            size_bytes: 2048,
            is_image: true,
        };

        // 1. Brand-new session with image-only prompt: shown before persisted, hidden once persisted.
        let image_only_turn = StreamingTurn {
            user_prompt: String::new(),
            assistant_text: String::new(),
            thinking_text: String::new(),
            activity: String::new(),
            started_at_ms: 10_000,
            attachments: vec![img.clone()],
            baseline_user_count: Some(0),
            ..StreamingTurn::default()
        };
        assert!(should_render_streaming_user_bubble(&[], &image_only_turn));

        let persisted_image_only = ChatMessage {
            id: "m0".into(),
            session_id: "s1".into(),
            step_index: 0,
            role: "user".into(),
            content: String::new(),
            attachments: vec![img.clone()],
            created_at_ms: 10_050,
            ..ChatMessage::default()
        };
        assert!(!should_render_streaming_user_bubble(
            std::slice::from_ref(&persisted_image_only),
            &image_only_turn
        ));

        // Also hidden if Antigravity transcript still shows EMPTY_ATTACHMENT_PROMPT_FALLBACK before rehydration.
        let unhydrated_fallback = ChatMessage {
            id: "m0".into(),
            session_id: "s1".into(),
            step_index: 0,
            role: "user".into(),
            content: agent_desk_core::attachments::EMPTY_ATTACHMENT_PROMPT_FALLBACK.to_string(),
            attachments: Vec::new(),
            created_at_ms: 10_050,
            ..ChatMessage::default()
        };
        assert!(!should_render_streaming_user_bubble(
            std::slice::from_ref(&unhydrated_fallback),
            &image_only_turn
        ));

        // 2. Follow-up turn repeating the exact same text + image:
        //    must STILL render before turn 2's user message is persisted (count == baseline),
        //    and hide as soon as turn 2's user message is persisted — even when an assistant/tool
        //    message has already been appended after it!
        let prior_user = ChatMessage {
            id: "m0".into(),
            session_id: "s1".into(),
            step_index: 0,
            role: "user".into(),
            content: "check this".into(),
            attachments: vec![img.clone()],
            created_at_ms: 5_000,
            ..ChatMessage::default()
        };
        let prior_assistant = ChatMessage {
            id: "m1".into(),
            session_id: "s1".into(),
            step_index: 1,
            role: "assistant".into(),
            content: "looks good".into(),
            created_at_ms: 6_000,
            ..ChatMessage::default()
        };
        let repeat_turn = StreamingTurn {
            user_prompt: "check this".into(),
            assistant_text: String::new(),
            thinking_text: String::new(),
            activity: String::new(),
            started_at_ms: 20_000,
            attachments: vec![img.clone()],
            baseline_user_count: Some(1),
            ..StreamingTurn::default()
        };
        assert!(should_render_streaming_user_bubble(
            &[prior_user.clone(), prior_assistant.clone()],
            &repeat_turn
        ));

        let new_user = ChatMessage {
            id: "m2".into(),
            session_id: "s1".into(),
            step_index: 2,
            role: "user".into(),
            content: "check this".into(),
            attachments: vec![img.clone()],
            created_at_ms: 20_020,
            ..ChatMessage::default()
        };
        let mid_turn_tool = ChatMessage {
            id: "m3".into(),
            session_id: "s1".into(),
            step_index: 3,
            role: "assistant".into(),
            tool_name: "view_file".into(),
            created_at_ms: 20_100,
            ..ChatMessage::default()
        };
        assert!(!should_render_streaming_user_bubble(
            &[
                prior_user.clone(),
                prior_assistant.clone(),
                new_user.clone()
            ],
            &repeat_turn
        ));
        assert!(!should_render_streaming_user_bubble(
            &[prior_user, prior_assistant, new_user, mid_turn_tool],
            &repeat_turn
        ));

        // 3. Unknown baseline (None): hides when last message matches or recent user message matches.
        let unknown_baseline_turn = StreamingTurn {
            baseline_user_count: None,
            ..repeat_turn
        };
        assert!(!should_render_streaming_user_bubble(
            std::slice::from_ref(&ChatMessage {
                id: "m-last".into(),
                session_id: "s1".into(),
                step_index: 0,
                role: "user".into(),
                content: "check this".into(),
                attachments: vec![img],
                created_at_ms: 20_010,
                ..ChatMessage::default()
            }),
            &unknown_baseline_turn
        ));
    }

    #[test]
    fn manual_attachment_dispatch_guard_marks_session_busy_and_protects_upload_ids() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![Session {
                id: "s1".into(),
                agent_type: AgentType::Antigravity,
                workspace_path: "/tmp/ws".into(),
                status: SessionStatus::Idle,
                ..Session::default()
            }],
            ..WorkspaceSnapshot::default()
        });
        state.selected_session_id = Some("s1".into());
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);
        assert!(!state.is_local_turn_active("s1"));

        state.dispatching_manual_sessions.insert("s1".into());
        state.in_flight_manual_upload_ids.insert("up-img-1".into());

        assert!(state.is_local_turn_active("s1"));
        assert_eq!(
            state.composer_eligibility(),
            ComposerEligibility::QueueWhileBusy
        );
        assert!(state.protected_attachment_upload_ids().contains("up-img-1"));

        state.dispatching_manual_sessions.remove("s1");
        state.in_flight_manual_upload_ids.remove("up-img-1");
        assert!(!state.is_local_turn_active("s1"));
        assert_eq!(state.composer_eligibility(), ComposerEligibility::Enabled);
        assert!(!state.protected_attachment_upload_ids().contains("up-img-1"));
    }

    #[test]
    fn streaming_turn_separates_chunks_across_tool_activity_and_dedups_in_progress_assistant() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![Session {
                id: "codex-1".into(),
                agent_type: AgentType::Codex,
                workspace_path: "/tmp/ws".into(),
                status: SessionStatus::Running,
                ..Session::default()
            }],
            ..WorkspaceSnapshot::default()
        });
        state.selected_session_id = Some("codex-1".into());
        state.set_messages("codex-1".into(), Vec::new());

        state.apply_acp_event(
            AcpEvent::TurnStarted {
                session_id: "codex-1".into(),
                prompt: "Fix bug".into(),
                attachments: Vec::new(),
            },
            1_000,
        );
        state.apply_acp_event(
            AcpEvent::Update {
                session_id: "codex-1".into(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "Checking files.".into(),
                tool: None,
            },
            1_010,
        );
        state.apply_acp_event(
            AcpEvent::Update {
                session_id: "codex-1".into(),
                kind: AcpUpdateKind::ToolActivity,
                text: "read_file: main.rs".into(),
                tool: None,
            },
            1_020,
        );
        state.apply_acp_event(
            AcpEvent::Update {
                session_id: "codex-1".into(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "Found the root cause.".into(),
                tool: None,
            },
            1_030,
        );

        let turn = state
            .active_streaming_turn()
            .expect("active streaming turn");
        assert_eq!(
            turn.assistant_text,
            "Checking files.\n\nFound the root cause."
        );

        // Simulate background reload loading the persisted user + in-progress assistant row
        // written by agent_store while StreamingTurn is still active.
        state.set_messages(
            "codex-1".into(),
            vec![
                ChatMessage {
                    id: "codex-1:msg-0".into(),
                    session_id: "codex-1".into(),
                    step_index: 0,
                    role: "user".into(),
                    content: "Fix bug".into(),
                    created_at_ms: 1_005,
                    ..ChatMessage::default()
                },
                ChatMessage {
                    id: "codex-1:msg-1".into(),
                    session_id: "codex-1".into(),
                    step_index: 1,
                    role: "assistant".into(),
                    content: "Checking files.Found the root cause.".into(),
                    created_at_ms: 1_030,
                    ..ChatMessage::default()
                },
            ],
        );

        // While streaming, the duplicate in-progress assistant ChatRow::Message must be suppressed
        // so only the persisted user row + ChatRow::StreamingTurn appear.
        let rows_streaming = state.build_chat_rows();
        assert_eq!(
            rows_streaming,
            vec![
                ChatRow::Message { message_index: 0 },
                ChatRow::StreamingTurn,
            ]
        );

        // Once TurnCompleted removes StreamingTurn, the persisted assistant row renders normally.
        state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "codex-1".into(),
                cancelled: false,
                error: None,
            },
            1_100,
        );
        let rows_done = state.build_chat_rows();
        assert_eq!(
            rows_done,
            vec![
                ChatRow::Message { message_index: 0 },
                ChatRow::Message { message_index: 1 },
            ]
        );
    }

    #[test]
    fn turn_started_baseline_handles_pre_persisted_user_message_without_hiding_repeat_turn() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![Session {
                id: "codex-1".into(),
                agent_type: AgentType::Codex,
                workspace_path: "/tmp/ws".into(),
                status: SessionStatus::Running,
                ..Session::default()
            }],
            ..WorkspaceSnapshot::default()
        });
        state.selected_session_id = Some("codex-1".into());

        // Case 1: Race condition — reload already inserted the new user message as the last row
        // before TurnStarted reached the UI thread.
        let prior_user = ChatMessage {
            id: "codex-1:msg-0".into(),
            session_id: "codex-1".into(),
            step_index: 0,
            role: "user".into(),
            content: "Hello".into(),
            created_at_ms: 1_000,
            ..ChatMessage::default()
        };
        let prior_assistant = ChatMessage {
            id: "codex-1:msg-1".into(),
            session_id: "codex-1".into(),
            step_index: 1,
            role: "assistant".into(),
            content: "Hi there".into(),
            created_at_ms: 1_500,
            ..ChatMessage::default()
        };
        let pre_persisted_new_user = ChatMessage {
            id: "codex-1:msg-2".into(),
            session_id: "codex-1".into(),
            step_index: 2,
            role: "user".into(),
            content: "Second prompt".into(),
            created_at_ms: 2_000,
            ..ChatMessage::default()
        };
        state.set_messages(
            "codex-1".into(),
            vec![
                prior_user.clone(),
                prior_assistant.clone(),
                pre_persisted_new_user.clone(),
            ],
        );

        state.apply_acp_event(
            AcpEvent::TurnStarted {
                session_id: "codex-1".into(),
                prompt: "Second prompt".into(),
                attachments: Vec::new(),
            },
            2_010,
        );
        let turn = state
            .active_streaming_turn()
            .expect("active streaming turn");
        assert_eq!(turn.baseline_user_count, Some(1));
        assert!(!should_render_streaming_user_bubble(
            &[
                prior_user.clone(),
                prior_assistant.clone(),
                pre_persisted_new_user
            ],
            turn
        ));

        // Case 2: Repeat prompt right after a completed assistant reply (even within 5s)
        // must still set baseline to 1 and show the optimistic streaming user bubble.
        state.set_messages(
            "codex-1".into(),
            vec![prior_user.clone(), prior_assistant.clone()],
        );
        state.apply_acp_event(
            AcpEvent::TurnStarted {
                session_id: "codex-1".into(),
                prompt: "Hello".into(),
                attachments: Vec::new(),
            },
            2_100,
        );
        let repeat_turn = state.active_streaming_turn().expect("repeat turn");
        assert_eq!(repeat_turn.baseline_user_count, Some(1));
        assert!(should_render_streaming_user_bubble(
            &[prior_user, prior_assistant],
            repeat_turn
        ));
    }

    #[test]
    fn streaming_user_bubble_matches_unhydrated_attached_workspace_files_suffix() {
        let ws_file = PromptAttachment {
            id: String::new(),
            kind: ATTACHMENT_KIND_WORKSPACE.to_string(),
            name: "main.rs".to_string(),
            rel_path: "src/main.rs".to_string(),
            mime_type: "text/plain".to_string(),
            size_bytes: 120,
            is_image: false,
        };
        let turn = StreamingTurn {
            user_prompt: "Review this file".into(),
            assistant_text: String::new(),
            thinking_text: String::new(),
            activity: String::new(),
            started_at_ms: 10_000,
            attachments: vec![ws_file],
            baseline_user_count: Some(0),
            ..StreamingTurn::default()
        };
        let persisted_before_rehydrate = ChatMessage {
            id: "m0".into(),
            session_id: "s1".into(),
            step_index: 0,
            role: "user".into(),
            content: "Review this file\n\nAttached workspace file(s):\n- src/main.rs".into(),
            attachments: Vec::new(),
            created_at_ms: 10_020,
            ..ChatMessage::default()
        };
        assert!(!should_render_streaming_user_bubble(
            std::slice::from_ref(&persisted_before_rehydrate),
            &turn
        ));
    }

    #[test]
    fn coding_agent_settings_state_defaults_guardrails_and_overrides() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.snapshot.projects.push(Project {
            id: "p1".into(),
            name: "demo".into(),
            path: "/tmp/demo".into(),
            ..Project::default()
        });

        let catalog = AgentModelCatalog {
            antigravity: vec![
                AgentModelInfo {
                    id: "cli-default".into(),
                    name: "CLI Default".into(),
                    provider: String::new(),
                    is_default: true,
                },
                AgentModelInfo {
                    id: "user-pick".into(),
                    name: "User Pick".into(),
                    provider: String::new(),
                    is_default: false,
                },
            ],
            ..Default::default()
        };
        state.apply_models_catalog(catalog.clone());
        assert_eq!(
            state.default_model_id_for_agent(&AgentType::Antigravity),
            Some("cli-default".into())
        );

        let mut settings = CodingAgentSettings::default();
        settings
            .set_default_agent(AgentType::Codex)
            .expect("set default codex");
        settings
            .set_default_model(&AgentType::Antigravity, Some("user-pick"))
            .expect("set override");
        state.apply_coding_agent_settings(settings);

        assert_eq!(
            state.default_model_id_for_agent(&AgentType::Antigravity),
            Some("user-pick".into())
        );
        // Refreshing catalog never overwrites the user's saved default model.
        state.apply_models_catalog_with_statuses(catalog, Vec::new());
        assert_eq!(
            state.default_model_id_for_agent(&AgentType::Antigravity),
            Some("user-pick".into())
        );

        // New draft inherits effective_default_agent.
        state.begin_new_session_draft().expect("begin draft");
        assert_eq!(
            state.new_session_draft.as_ref().map(|d| &d.agent_type),
            Some(&AgentType::Codex)
        );

        // Cannot disable default agent.
        assert!(state.can_disable_agent(&AgentType::Codex).is_err());
        // Can disable Antigravity when idle, blocked when active workflow exists.
        assert!(state.can_disable_agent(&AgentType::Antigravity).is_ok());
        state
            .workflows
            .runs
            .push(agent_desk_core::workflow::WorkflowRun {
                status: agent_desk_core::workflow::WorkflowRunStatus::Running,
                ..agent_desk_core::workflow::WorkflowRun::default()
            });
        assert!(state.can_disable_agent(&AgentType::Antigravity).is_err());
    }

    #[test]
    fn build_chat_rows_interleaves_subagents_chronologically_and_handles_edge_cases() {
        use agent_desk_core::models::{SpawnedSubagentRef, SubagentInfo};

        let make_sub = |id: &str,
                        name: &str,
                        role: &str,
                        status: SessionStatus,
                        parent_step_index: Option<i64>,
                        spawn_order: usize| SubagentInfo {
            id: id.into(),
            parent_id: "p1".into(),
            name: name.into(),
            role: role.into(),
            status,
            parent_step_index,
            spawn_order,
            ..SubagentInfo::default()
        };

        let make_chat = |id: &str,
                         step: i64,
                         role: &str,
                         content: &str,
                         tool_name: &str,
                         spawned: Vec<SpawnedSubagentRef>| ChatMessage {
            id: id.into(),
            session_id: "p1".into(),
            step_index: step,
            role: role.into(),
            content: content.into(),
            tool_name: tool_name.into(),
            spawned_subagents: spawned,
            ..ChatMessage::default()
        };

        let pure_launch = make_chat(
            "m-pure",
            10,
            "assistant",
            "Tool: invoke_subagent",
            "invoke_subagent",
            vec![
                SpawnedSubagentRef {
                    id: "SUB-A".into(),
                    name: "Alpha".into(),
                    role: "research".into(),
                },
                SpawnedSubagentRef {
                    id: "sub-b".into(),
                    name: "Beta".into(),
                    role: "coder".into(),
                },
            ],
        );
        let mixed_step = make_chat(
            "m-mix",
            11,
            "assistant",
            "read_file: a.rs",
            "read_file",
            vec![SpawnedSubagentRef {
                id: "sub-mix".into(),
                name: "Mixer".into(),
                role: "worker".into(),
            }],
        );
        let prose_step = make_chat(
            "m-prose",
            14,
            "assistant",
            "Launching worker",
            "invoke_subagent",
            vec![SpawnedSubagentRef {
                id: "sub-prose".into(),
                name: "Proser".into(),
                role: "helper".into(),
            }],
        );
        let midflight_step = make_chat(
            "m-mid",
            15,
            "assistant",
            "Tool: invoke_subagent",
            "invoke_subagent",
            Vec::new(),
        );
        let mut branch_ctx = make_chat(
            "m-ctx",
            -1,
            "assistant",
            "Tool: invoke_subagent",
            "invoke_subagent",
            vec![SpawnedSubagentRef {
                id: "sub-branch".into(),
                name: "BranchSub".into(),
                role: "old".into(),
            }],
        );
        branch_ctx.is_branch_context = true;

        assert!(is_subagent_launch_only_message(&pure_launch));
        assert!(should_hide_redundant_subagent_tool_block(&pure_launch));
        assert!(!is_subagent_launch_only_message(&mixed_step));
        assert!(!should_hide_redundant_subagent_tool_block(&mixed_step));
        assert!(!is_subagent_launch_only_message(&prose_step));
        assert!(should_hide_redundant_subagent_tool_block(&prose_step));
        assert!(!is_subagent_launch_only_message(&midflight_step));
        assert!(!is_subagent_launch_only_message(&branch_ctx));
        assert!(!should_hide_redundant_subagent_tool_block(&branch_ctx));

        let mut sess = make_session("p1");
        sess.branch_origin = Some(SessionBranchOrigin {
            source_session_id: "src".into(),
            source_session_title: "Source".into(),
            source_step_index: 0,
            snapshot_count: 1,
            created_at_ms: 1_000,
        });
        sess.subagents = vec![
            make_sub(
                "sub-a",
                "Alpha",
                "research",
                SessionStatus::Idle,
                Some(10),
                0,
            ),
            make_sub(
                "sub-b",
                "Beta",
                "coder",
                SessionStatus::Running,
                Some(10),
                1,
            ),
            make_sub(
                "sub-mix",
                "Mixer",
                "worker",
                SessionStatus::Idle,
                Some(11),
                0,
            ),
            make_sub(
                "sub-gap",
                "Gapper",
                "scout",
                SessionStatus::Idle,
                Some(12),
                0,
            ),
            make_sub(
                "sub-prose",
                "Proser",
                "helper",
                SessionStatus::Idle,
                Some(14),
                0,
            ),
            make_sub(
                "sub-branch-anchor",
                "NegAnchor",
                "old",
                SessionStatus::Idle,
                Some(-1),
                0,
            ),
            make_sub(
                "sub-unanchored",
                "Unanchored",
                "misc",
                SessionStatus::Idle,
                None,
                0,
            ),
            make_sub(
                "sub-tail",
                "Tailer",
                "scout",
                SessionStatus::Idle,
                Some(20),
                0,
            ),
        ];

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![sess],
            ..WorkspaceSnapshot::default()
        });
        state.selected_session_id = Some("p1".into());
        state.set_messages(
            "p1".into(),
            vec![
                branch_ctx,
                pure_launch,
                mixed_step,
                prose_step,
                midflight_step,
            ],
        );

        let rows = state.build_chat_rows();
        assert_eq!(
            rows,
            vec![
                ChatRow::ToolGroup {
                    message_indices: vec![0],
                },
                ChatRow::BranchDivider,
                ChatRow::SubagentGroup {
                    entries: vec![
                        InlineSubagentEntry {
                            id: "sub-a".into(),
                            fallback_name: "Alpha".into(),
                            fallback_role: "research".into(),
                        },
                        InlineSubagentEntry {
                            id: "sub-b".into(),
                            fallback_name: "Beta".into(),
                            fallback_role: "coder".into(),
                        },
                    ],
                },
                ChatRow::ToolGroup {
                    message_indices: vec![2],
                },
                ChatRow::SubagentGroup {
                    entries: vec![InlineSubagentEntry {
                        id: "sub-mix".into(),
                        fallback_name: "Mixer".into(),
                        fallback_role: "worker".into(),
                    }],
                },
                ChatRow::SubagentGroup {
                    entries: vec![InlineSubagentEntry {
                        id: "sub-gap".into(),
                        fallback_name: "Gapper".into(),
                        fallback_role: "scout".into(),
                    }],
                },
                ChatRow::Message { message_index: 3 },
                ChatRow::SubagentGroup {
                    entries: vec![InlineSubagentEntry {
                        id: "sub-prose".into(),
                        fallback_name: "Proser".into(),
                        fallback_role: "helper".into(),
                    }],
                },
                ChatRow::ToolGroup {
                    message_indices: vec![4],
                },
                ChatRow::SubagentGroup {
                    entries: vec![InlineSubagentEntry {
                        id: "sub-tail".into(),
                        fallback_name: "Tailer".into(),
                        fallback_role: "scout".into(),
                    }],
                },
                ChatRow::SubagentsFallback {
                    subagent_ids: vec!["sub-unanchored".into()],
                },
            ]
        );

        // LoadMore pagination + evicted historical subagent + active older subagent + StreamingTurn ordering.
        let mut paged_sess = make_session("p2");
        paged_sess.status = SessionStatus::Running;
        paged_sess.subagents = vec![
            make_sub(
                "sub-old-active",
                "OldActive",
                "worker",
                SessionStatus::Running,
                Some(2),
                0,
            ),
            make_sub(
                "sub-old-finished",
                "OldFinished",
                "worker",
                SessionStatus::Idle,
                Some(3),
                0,
            ),
            make_sub(
                "sub-no-anchor",
                "NoAnchor",
                "misc",
                SessionStatus::Idle,
                None,
                0,
            ),
        ];
        let mut paged_msgs = Vec::new();
        for i in 0..35i64 {
            if i == 2 {
                paged_msgs.push(make_chat(
                    "pm-2",
                    2,
                    "assistant",
                    "Tool: invoke_subagent",
                    "invoke_subagent",
                    vec![
                        SpawnedSubagentRef {
                            id: "sub-old-active".into(),
                            name: "OldActive".into(),
                            role: "worker".into(),
                        },
                        SpawnedSubagentRef {
                            id: "sub-evicted-top10".into(),
                            name: "EvictedHist".into(),
                            role: "archivist".into(),
                        },
                    ],
                ));
            } else {
                paged_msgs.push(make_chat(
                    &format!("pm-{i}"),
                    i,
                    "user",
                    &format!("msg {i}"),
                    "",
                    Vec::new(),
                ));
            }
        }
        let mut paged_state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![paged_sess],
            ..WorkspaceSnapshot::default()
        });
        paged_state.selected_session_id = Some("p2".into());
        paged_state.set_messages("p2".into(), paged_msgs);
        paged_state.apply_acp_event(
            AcpEvent::TurnStarted {
                session_id: "p2".into(),
                prompt: "live".into(),
                attachments: Vec::new(),
            },
            5_000,
        );
        let before_load = paged_state.build_chat_rows();
        assert_eq!(before_load[0], ChatRow::LoadMore { hidden_older: 5 });
        let fallback_idx = before_load
            .iter()
            .position(|r| matches!(r, ChatRow::SubagentsFallback { .. }))
            .expect("fallback row before load more");
        let stream_idx = before_load
            .iter()
            .position(|r| matches!(r, ChatRow::StreamingTurn))
            .expect("streaming turn row");
        assert!(fallback_idx < stream_idx);
        assert_eq!(
            before_load[fallback_idx],
            ChatRow::SubagentsFallback {
                subagent_ids: vec!["sub-old-active".into(), "sub-no-anchor".into()],
            }
        );

        paged_state.load_more_messages();
        let after_load = paged_state.build_chat_rows();
        assert_eq!(
            after_load[2],
            ChatRow::SubagentGroup {
                entries: vec![
                    InlineSubagentEntry {
                        id: "sub-old-active".into(),
                        fallback_name: "OldActive".into(),
                        fallback_role: "worker".into(),
                    },
                    InlineSubagentEntry {
                        id: "sub-evicted-top10".into(),
                        fallback_name: "EvictedHist".into(),
                        fallback_role: "archivist".into(),
                    },
                ],
            }
        );
        assert_eq!(
            after_load[after_load.len() - 2],
            ChatRow::SubagentsFallback {
                subagent_ids: vec!["sub-no-anchor".into()],
            }
        );
        assert_eq!(after_load.last(), Some(&ChatRow::StreamingTurn));

        // Empty visible messages + non-empty session.subagents -> SubagentsFallback.
        let mut empty_sess = make_session("p3");
        empty_sess.subagents = vec![make_sub(
            "sub-empty",
            "Waiting",
            "worker",
            SessionStatus::Idle,
            Some(5),
            0,
        )];
        let mut empty_state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![empty_sess],
            ..WorkspaceSnapshot::default()
        });
        empty_state.selected_session_id = Some("p3".into());
        assert_eq!(
            empty_state.build_chat_rows(),
            vec![ChatRow::SubagentsFallback {
                subagent_ids: vec!["sub-empty".into()],
            }]
        );

        // ChatViewMode::Subagent -> emits NO SubagentGroup and NO SubagentsFallback.
        empty_state.set_subagent_messages(
            "sub-empty".into(),
            vec![make_chat(
                "sm-1",
                0,
                "assistant",
                "Tool: invoke_subagent",
                "invoke_subagent",
                vec![SpawnedSubagentRef {
                    id: "sub-child".into(),
                    name: "Child".into(),
                    role: "worker".into(),
                }],
            )],
        );
        empty_state.open_subagent("p3".into(), "sub-empty".into());
        assert_eq!(
            empty_state.build_chat_rows(),
            vec![ChatRow::ToolGroup {
                message_indices: vec![0],
            }]
        );
    }

    #[test]
    fn swarm_subagent_launch_detection_requires_action_add() {
        use agent_desk_core::models::SpawnedSubagentRef;

        let make_swarm = |id: &str, role: &str, content: &str, tool_args: &str| ChatMessage {
            id: id.into(),
            session_id: "p1".into(),
            step_index: 10,
            role: role.into(),
            content: content.into(),
            tool_name: "swarm".into(),
            tool_args: tool_args.into(),
            spawned_subagents: vec![SpawnedSubagentRef {
                id: "sub-1".into(),
                name: "Worker".into(),
                role: "coder".into(),
            }],
            ..ChatMessage::default()
        };

        let swarm_list = make_swarm("m-list", "tool", "Tool: swarm", r#"{"action":"list"}"#);
        let swarm_list_prose = make_swarm(
            "m-list-prose",
            "assistant",
            "Checking swarm status",
            r#"{"action":"list"}"#,
        );
        let swarm_empty_args = make_swarm("m-empty", "tool", "Tool: swarm", "");
        let swarm_bad_json = make_swarm("m-bad", "tool", "Tool: swarm", "{not-json");
        let swarm_add = make_swarm("m-add", "tool", "Tool: swarm", r#"{"action":"add"}"#);
        let swarm_add_upper = make_swarm(
            "m-add-upper",
            "tool",
            "Tool: swarm",
            r#"{"action":" ADD "}"#,
        );
        let swarm_add_prose = make_swarm(
            "m-add-prose",
            "assistant",
            "Spawning worker",
            r#"{"action":"add"}"#,
        );

        assert!(!is_subagent_launch_only_message(&swarm_list));
        assert!(!should_hide_redundant_subagent_tool_block(&swarm_list));
        assert!(!should_hide_redundant_subagent_tool_block(
            &swarm_list_prose
        ));
        assert!(!is_subagent_launch_only_message(&swarm_empty_args));
        assert!(!should_hide_redundant_subagent_tool_block(
            &swarm_empty_args
        ));
        assert!(!is_subagent_launch_only_message(&swarm_bad_json));
        assert!(!should_hide_redundant_subagent_tool_block(&swarm_bad_json));

        let list_rows = build_chat_rows_with_subagents(
            std::slice::from_ref(&swarm_list),
            0,
            std::slice::from_ref(&swarm_list),
            &[],
            false,
            None,
            false,
        );
        assert_eq!(
            list_rows,
            vec![
                ChatRow::ToolGroup {
                    message_indices: vec![0],
                },
                ChatRow::SubagentGroup {
                    entries: vec![InlineSubagentEntry {
                        id: "sub-1".into(),
                        fallback_name: "Worker".into(),
                        fallback_role: "coder".into(),
                    }],
                },
            ]
        );

        assert!(is_subagent_launch_only_message(&swarm_add));
        assert!(should_hide_redundant_subagent_tool_block(&swarm_add));
        assert!(is_subagent_launch_only_message(&swarm_add_upper));
        assert!(should_hide_redundant_subagent_tool_block(&swarm_add_upper));
        assert!(!is_subagent_launch_only_message(&swarm_add_prose));
        assert!(should_hide_redundant_subagent_tool_block(&swarm_add_prose));

        let add_rows = build_chat_rows_with_subagents(
            std::slice::from_ref(&swarm_add),
            0,
            std::slice::from_ref(&swarm_add),
            &[],
            false,
            None,
            false,
        );
        assert_eq!(
            add_rows,
            vec![ChatRow::SubagentGroup {
                entries: vec![InlineSubagentEntry {
                    id: "sub-1".into(),
                    fallback_name: "Worker".into(),
                    fallback_role: "coder".into(),
                }],
            }]
        );
    }

    #[test]
    fn secondary_pane_subagent_slots_match_primary_interleaving() {
        use agent_desk_core::models::SpawnedSubagentRef;

        let make_sub = |id: &str,
                        name: &str,
                        role: &str,
                        status: SessionStatus,
                        parent_step: Option<i64>,
                        spawn_order: usize| SubagentInfo {
            id: id.into(),
            parent_id: "p1".into(),
            name: name.into(),
            role: role.into(),
            status,
            parent_step_index: parent_step,
            spawn_order,
            ..SubagentInfo::default()
        };
        let make_chat = |id: &str,
                         step_index: i64,
                         role: &str,
                         content: &str,
                         tool_name: &str,
                         spawned: Vec<SpawnedSubagentRef>| ChatMessage {
            id: id.into(),
            session_id: "p1".into(),
            step_index,
            role: role.into(),
            content: content.into(),
            tool_name: tool_name.into(),
            spawned_subagents: spawned,
            ..ChatMessage::default()
        };

        let visible_msgs = vec![
            make_chat(
                "m-pure",
                10,
                "assistant",
                "Tool: invoke_subagent",
                "invoke_subagent",
                vec![SpawnedSubagentRef {
                    id: "SUB-A".into(),
                    name: "Alpha".into(),
                    role: "research".into(),
                }],
            ),
            make_chat(
                "m-mix",
                11,
                "assistant",
                "read_file: a.rs",
                "read_file",
                vec![SpawnedSubagentRef {
                    id: "sub-mix".into(),
                    name: "Mixer".into(),
                    role: "worker".into(),
                }],
            ),
            make_chat(
                "m-tool-1",
                12,
                "assistant",
                "read_file: b.rs",
                "read_file",
                Vec::new(),
            ),
            make_chat(
                "m-tool-2",
                13,
                "assistant",
                "read_file: c.rs",
                "read_file",
                Vec::new(),
            ),
            make_chat(
                "m-prose",
                14,
                "assistant",
                "Starting reviewer",
                "invoke_subagent",
                vec![SpawnedSubagentRef {
                    id: "sub-prose".into(),
                    name: "Reviewer".into(),
                    role: "review".into(),
                }],
            ),
        ];

        let subagents = vec![
            make_sub(
                "sub-old-active",
                "OldActive",
                "worker",
                SessionStatus::Running,
                Some(2),
                0,
            ),
            make_sub(
                "sub-old-done",
                "OldDone",
                "worker",
                SessionStatus::Idle,
                Some(3),
                0,
            ),
            make_sub(
                "sub-a",
                "Alpha",
                "research",
                SessionStatus::Running,
                Some(10),
                0,
            ),
            make_sub(
                "sub-mix",
                "Mixer",
                "worker",
                SessionStatus::Idle,
                Some(11),
                0,
            ),
            make_sub(
                "sub-prose",
                "Reviewer",
                "review",
                SessionStatus::Idle,
                Some(14),
                0,
            ),
            make_sub(
                "sub-tail",
                "Tailer",
                "scout",
                SessionStatus::Idle,
                Some(20),
                0,
            ),
            make_sub(
                "sub-unanchored",
                "Legacy",
                "helper",
                SessionStatus::Idle,
                None,
                0,
            ),
        ];

        let slots = build_secondary_pane_subagent_slots(&visible_msgs, &subagents);
        assert_eq!(
            slots,
            vec![
                // Pure launch step (index 0) is suppressed; its subagent group renders inline.
                SecondaryPaneChatSlot::SubagentGroup {
                    entries: vec![InlineSubagentEntry {
                        id: "sub-a".into(),
                        fallback_name: "Alpha".into(),
                        fallback_role: "research".into(),
                    }],
                },
                // Mixed tool step (index 1) stays visible, followed by its inline subagent.
                SecondaryPaneChatSlot::Message { message_index: 1 },
                SecondaryPaneChatSlot::SubagentGroup {
                    entries: vec![InlineSubagentEntry {
                        id: "sub-mix".into(),
                        fallback_name: "Mixer".into(),
                        fallback_role: "worker".into(),
                    }],
                },
                // Consecutive pure tool steps stay expanded in order as Message slots.
                SecondaryPaneChatSlot::Message { message_index: 2 },
                SecondaryPaneChatSlot::Message { message_index: 3 },
                // Prose launch step (index 4) stays visible, followed by its inline subagent.
                SecondaryPaneChatSlot::Message { message_index: 4 },
                SecondaryPaneChatSlot::SubagentGroup {
                    entries: vec![InlineSubagentEntry {
                        id: "sub-prose".into(),
                        fallback_name: "Reviewer".into(),
                        fallback_role: "review".into(),
                    }],
                },
                // Trailing anchored subagent renders after last visible turn.
                SecondaryPaneChatSlot::SubagentGroup {
                    entries: vec![InlineSubagentEntry {
                        id: "sub-tail".into(),
                        fallback_name: "Tailer".into(),
                        fallback_role: "scout".into(),
                    }],
                },
                // Fallback deduplicates inline IDs and omits evicted finished sub-old-done.
                SecondaryPaneChatSlot::SubagentsFallback {
                    subagent_ids: vec!["sub-old-active".into(), "sub-unanchored".into()],
                },
            ]
        );

        // Empty message window falls back cleanly to all subagents.
        let empty_slots = build_secondary_pane_subagent_slots(&[], &subagents[..2]);
        assert_eq!(
            empty_slots,
            vec![SecondaryPaneChatSlot::SubagentsFallback {
                subagent_ids: vec!["sub-old-active".into(), "sub-old-done".into()],
            }]
        );
    }

    #[test]
    fn filter_agent_models_matches_id_name_and_provider_case_insensitively() {
        let models = vec![
            AgentModelInfo {
                id: "anthropic/claude-sonnet-4".into(),
                name: "Claude Sonnet 4".into(),
                provider: String::new(),
                is_default: true,
            },
            AgentModelInfo {
                id: "gpt-5-codex".into(),
                name: "GPT-5 Codex".into(),
                provider: "OpenAI".into(),
                is_default: false,
            },
            AgentModelInfo {
                id: "gemini-2.5-pro".into(),
                name: "Gemini 2.5 Pro".into(),
                provider: "google".into(),
                is_default: false,
            },
        ];

        assert_eq!(WorkspaceState::filter_agent_models(&models, "").len(), 3);
        assert_eq!(WorkspaceState::filter_agent_models(&models, "   ").len(), 3);

        let by_derived_provider = WorkspaceState::filter_agent_models(&models, "ANTHROPIC");
        assert_eq!(by_derived_provider.len(), 1);
        assert_eq!(by_derived_provider[0].id, "anthropic/claude-sonnet-4");

        let by_explicit_provider = WorkspaceState::filter_agent_models(&models, "openai");
        assert_eq!(by_explicit_provider.len(), 1);
        assert_eq!(by_explicit_provider[0].id, "gpt-5-codex");

        let by_name = WorkspaceState::filter_agent_models(&models, "gemini 2.5");
        assert_eq!(by_name.len(), 1);
        assert_eq!(by_name[0].id, "gemini-2.5-pro");

        let by_id = WorkspaceState::filter_agent_models(&models, "sonnet-4");
        assert_eq!(by_id.len(), 1);
        assert_eq!(by_id[0].id, "anthropic/claude-sonnet-4");

        assert!(WorkspaceState::filter_agent_models(&models, "nonexistent").is_empty());
    }

    #[test]
    fn model_picker_search_clears_on_toggle_close_agent_switch_and_model_select() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.snapshot.sessions.push(Session {
            id: "s-search".into(),
            title: "Search test".into(),
            agent_type: AgentType::Antigravity,
            status: SessionStatus::Idle,
            workspace_path: "/tmp/ws".into(),
            ..Session::default()
        });
        state.selected_session_id = Some("s-search".into());

        state.toggle_agent_picker();
        state.model_picker_search = "claude".into();
        state.close_composer_pickers();
        assert!(state.model_picker_search.is_empty());

        state.toggle_model_picker();
        state.model_picker_search = "gpt".into();
        state.toggle_model_picker();
        assert!(state.model_picker_search.is_empty());

        state.toggle_agent_picker();
        state.model_picker_search = "gemini".into();
        state.set_session_target_agent("s-search", AgentType::Codex);
        assert!(state.model_picker_search.is_empty());

        state.toggle_model_picker();
        state.model_picker_search = "mini".into();
        state.set_model_for_active(Some("gpt-5-mini".into()));
        assert!(!state.model_picker_open);
        assert!(!state.agent_picker_open);
        assert!(state.model_picker_search.is_empty());

        // Unified AgentModelPicker on an existing session opens via `toggle_agent_picker`;
        // picking a model must also close `agent_picker_open` and clear search.
        state.toggle_agent_picker();
        assert!(state.agent_picker_open);
        state.model_picker_search = "codex".into();
        state.set_model_for_active(Some("gpt-5-codex".into()));
        assert!(!state.agent_picker_open);
        assert!(!state.model_picker_open);
        assert!(state.model_picker_search.is_empty());
    }

    #[test]
    fn begin_new_session_draft_for_project_sets_project_and_workspace_without_group() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![Project {
                id: "proj-1".into(),
                name: "alpha".into(),
                path: "/tmp/alpha".into(),
                ..Project::default()
            }],
            ..WorkspaceSnapshot::default()
        });
        state.selected_project = Some("other".into());
        state.selected_group_id = Some("grp-1".into());

        state
            .begin_new_session_draft_for_project("alpha")
            .expect("draft for project should open");

        let draft = state.new_session_draft.as_ref().expect("draft exists");
        assert_eq!(draft.project_name, "alpha");
        assert_eq!(draft.workspace_path, "/tmp/alpha");
        assert_eq!(draft.group_id, None);
        assert_eq!(draft.group_name, None);
        assert_eq!(state.selected_project.as_deref(), Some("other"));
        assert_eq!(state.selected_group_id.as_deref(), Some("grp-1"));
    }

    #[test]
    fn begin_new_session_draft_for_group_sets_project_workspace_and_group() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![Project {
                id: "proj-1".into(),
                name: "alpha".into(),
                path: "/tmp/alpha".into(),
                ..Project::default()
            }],
            groups: vec![SessionGroup {
                id: "grp-1".into(),
                project_id: "proj-1".into(),
                name: "Backend".into(),
            }],
            ..WorkspaceSnapshot::default()
        });
        state.selected_project = Some("other".into());
        state.selected_group_id = None;

        state
            .begin_new_session_draft_for_group("alpha", "grp-1")
            .expect("draft for group should open");

        let draft = state.new_session_draft.as_ref().expect("draft exists");
        assert_eq!(draft.project_name, "alpha");
        assert_eq!(draft.workspace_path, "/tmp/alpha");
        assert_eq!(draft.group_id.as_deref(), Some("grp-1"));
        assert_eq!(draft.group_name.as_deref(), Some("Backend"));
        assert_eq!(state.selected_project.as_deref(), Some("other"));
        assert_eq!(state.selected_group_id, None);
    }

    #[test]
    fn begin_new_session_draft_for_group_rejects_missing_workspace_or_group() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![Project {
                id: "proj-1".into(),
                name: "alpha".into(),
                path: "".into(),
                ..Project::default()
            }],
            groups: vec![SessionGroup {
                id: "grp-1".into(),
                project_id: "proj-1".into(),
                name: "Backend".into(),
            }],
            ..WorkspaceSnapshot::default()
        });

        assert!(
            state
                .begin_new_session_draft_for_group("alpha", "grp-1")
                .is_err()
        );
        state.snapshot.projects[0].path = "/tmp/alpha".into();
        assert!(
            state
                .begin_new_session_draft_for_group("alpha", "missing")
                .is_err()
        );
    }

    #[test]
    fn clear_draft_group_removes_group_from_editable_draft() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![Project {
                id: "proj-1".into(),
                name: "alpha".into(),
                path: "/tmp/alpha".into(),
                ..Project::default()
            }],
            groups: vec![SessionGroup {
                id: "grp-1".into(),
                project_id: "proj-1".into(),
                name: "UI/UX".into(),
            }],
            ..WorkspaceSnapshot::default()
        });

        assert!(!state.clear_draft_group());

        state
            .begin_new_session_draft_for_group("alpha", "grp-1")
            .expect("draft for group should open");
        assert!(state.clear_draft_group());
        let draft = state.new_session_draft.as_ref().expect("draft remains");
        assert_eq!(draft.group_id, None);
        assert_eq!(draft.group_name, None);
        assert!(!state.clear_draft_group());

        state
            .begin_new_session_draft_for_group("alpha", "grp-1")
            .expect("draft for group should reopen");
        state.new_session_draft.as_mut().expect("draft").submitting = true;
        assert!(!state.clear_draft_group());
        assert_eq!(
            state
                .new_session_draft
                .as_ref()
                .and_then(|d| d.group_id.as_deref()),
            Some("grp-1")
        );
    }

    #[test]
    fn prompt_mention_popup_state_sync_dismiss_and_wrap() {
        use crate::prompt_mention_picker::{
            ActivePromptMentionQuery, PromptMentionPopupState, PromptMentionTrigger,
            extract_active_prompt_mention_query,
        };

        assert_eq!(
            extract_active_prompt_mention_query("/", 1),
            Some(ActivePromptMentionQuery {
                trigger: PromptMentionTrigger::Slash,
                start_byte: 0,
                end_byte: 1,
                query: String::new(),
            })
        );
        assert_eq!(
            extract_active_prompt_mention_query("hãy chạy /rev", "hãy chạy /rev".len()),
            Some(ActivePromptMentionQuery {
                trigger: PromptMentionTrigger::Slash,
                start_byte: "hãy chạy ".len(),
                end_byte: "hãy chạy /rev".len(),
                query: "rev".to_string(),
            })
        );
        assert_eq!(
            extract_active_prompt_mention_query("/Users/dev/a.rs", 15),
            None
        );
        assert_eq!(
            extract_active_prompt_mention_query("https://x.com", 13),
            None
        );

        let mut popup = PromptMentionPopupState::default();
        popup.sync_from_composer("/deb", 4);
        assert!(popup.is_open());
        popup.dismiss();
        popup.sync_from_composer("/deb", 4);
        assert!(!popup.is_open());
        popup.sync_from_composer("/debu", 5);
        assert!(popup.is_open());
        popup.move_selection(1, 2);
        assert_eq!(popup.selected_index, 1);
        popup.move_selection(1, 2);
        assert_eq!(popup.selected_index, 0);
    }

    #[test]
    fn live_turn_updates_effective_activity_and_populates_summary_on_completion() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.apply_acp_event(
            AcpEvent::SessionCreated {
                session_id: "agy-live-sum".to_string(),
                workspace_path: "/ws/app".to_string(),
                project_name: "app".to_string(),
                prompt: "Kiểm tra summary live".to_string(),
                attachments: Vec::new(),
            },
            1_000,
        );
        state.apply_acp_event(
            AcpEvent::Update {
                session_id: "agy-live-sum".to_string(),
                kind: AcpUpdateKind::ToolActivity,
                text: "Đang chạy cargo test".to_string(),
                tool: None,
            },
            1_100,
        );
        let running = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "agy-live-sum")
            .unwrap();
        assert_eq!(
            state.effective_session_activity(running),
            "Đang chạy cargo test"
        );

        state.apply_acp_event(
            AcpEvent::Update {
                session_id: "agy-live-sum".to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "Đã hoàn tất cập nhật live summary.\nDòng phụ".to_string(),
                tool: None,
            },
            1_200,
        );
        state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "agy-live-sum".to_string(),
                cancelled: false,
                error: None,
            },
            1_300,
        );
        let done = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "agy-live-sum")
            .unwrap();
        assert_eq!(done.summary, "Đã hoàn tất cập nhật live summary.");
        assert_eq!(state.effective_session_activity(done), "");
    }

    #[test]
    fn live_turn_activity_collapses_multiline_code_to_single_line() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.apply_acp_event(
            AcpEvent::SessionCreated {
                session_id: "agy-multiline-act".to_string(),
                workspace_path: "/ws/app".to_string(),
                project_name: "app".to_string(),
                prompt: "Stream code".to_string(),
                attachments: Vec::new(),
            },
            1_000,
        );
        state.apply_acp_event(
            AcpEvent::Update {
                session_id: "agy-multiline-act".to_string(),
                kind: AcpUpdateKind::ToolActivity,
                text: "```rust\nfn main() {\r\n    println!(\"hi\");\n}\n```".to_string(),
                tool: None,
            },
            1_100,
        );
        let running = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "agy-multiline-act")
            .unwrap();
        let act = state.effective_session_activity(running);
        assert_eq!(act, "```rust fn main() { println!(\"hi\"); } ```");
        assert!(!act.contains('\n'));
        assert!(!act.contains('\r'));

        state.apply_acp_event(
            AcpEvent::Update {
                session_id: "agy-multiline-act".to_string(),
                kind: AcpUpdateKind::OtherSummary,
                text: "  line 1\u{2028}line 2\tline 3  ".to_string(),
                tool: None,
            },
            1_200,
        );
        let running = state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == "agy-multiline-act")
            .unwrap();
        assert_eq!(
            state.effective_session_activity(running),
            "line 1 line 2 line 3"
        );
    }

    #[test]
    fn streaming_turn_builds_chronological_blocks_and_auto_collapse_overrides() {
        use agent_desk_core::acp::{AcpToolStatus, AcpToolUpdate};
        use agent_desk_core::streaming::StreamingBlock;

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.apply_acp_event(
            AcpEvent::SessionCreated {
                session_id: "s-stream".to_string(),
                workspace_path: "/ws/app".to_string(),
                project_name: "app".to_string(),
                prompt: "Investigate bug".to_string(),
                attachments: Vec::new(),
            },
            1_000,
        );
        state.selected_session_id = Some("s-stream".to_string());

        // Add an override on another session to ensure clear_streaming_ui_overrides is session-scoped.
        state.toggle_streaming_tool_step("s-other", "keep-step");
        assert!(state.is_streaming_tool_step_expanded("s-other", "keep-step"));

        state.apply_acp_event(
            AcpEvent::Update {
                session_id: "s-stream".to_string(),
                kind: AcpUpdateKind::AgentThoughtChunk,
                text: "Checking state".to_string(),
                tool: None,
            },
            1_010,
        );
        let think_id = match &state.streaming_turns["s-stream"].blocks[0] {
            StreamingBlock::Thinking { id, .. } => id.clone(),
            other => panic!("expected Thinking, got {other:?}"),
        };
        assert!(state.is_streaming_thinking_expanded("s-stream", &think_id, true));

        state.apply_acp_event(
            AcpEvent::Update {
                session_id: "s-stream".to_string(),
                kind: AcpUpdateKind::ToolActivity,
                text: "run_command: cargo test".to_string(),
                tool: Some(AcpToolUpdate {
                    tool_call_id: "t1".to_string(),
                    tool_name: "run_command".to_string(),
                    title: "run_command: cargo test".to_string(),
                    status: AcpToolStatus::Running,
                    args: "{\"command\":\"cargo test\"}".to_string(),
                    output: String::new(),
                    output_append: false,
                }),
            },
            1_020,
        );
        // Thinking is no longer the last block, so it auto-collapses by default.
        assert!(!state.is_streaming_thinking_expanded("s-stream", &think_id, false));
        // User manually expands it; subsequent chunks must not clobber the override.
        state.toggle_streaming_thinking("s-stream", &think_id, false);
        assert!(state.is_streaming_thinking_expanded("s-stream", &think_id, false));

        let group_id = match &state.streaming_turns["s-stream"].blocks[1] {
            StreamingBlock::ToolGroup { id, .. } => id.clone(),
            other => panic!("expected ToolGroup, got {other:?}"),
        };
        assert!(state.is_streaming_tool_group_expanded("s-stream", &group_id));
        state.toggle_streaming_tool_group("s-stream", &group_id);
        assert!(!state.is_streaming_tool_group_expanded("s-stream", &group_id));

        assert!(!state.is_streaming_tool_step_expanded("s-stream", "t1"));
        state.toggle_streaming_tool_step("s-stream", "t1");
        assert!(state.is_streaming_tool_step_expanded("s-stream", "t1"));

        state.apply_acp_event(
            AcpEvent::Update {
                session_id: "s-stream".to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "All fixed.".to_string(),
                tool: None,
            },
            1_030,
        );
        assert!(state.is_streaming_thinking_expanded("s-stream", &think_id, false));

        let turn = &state.streaming_turns["s-stream"];
        assert_eq!(turn.blocks.len(), 3);
        assert_eq!(turn.assistant_text, "All fixed.");
        assert_eq!(turn.thinking_text, "Checking state");

        // Mid-turn persisted assistant message overlapping turn.assistant_text stays suppressed.
        let persisted = vec![
            ChatMessage {
                id: "u1".to_string(),
                role: "user".to_string(),
                content: "Investigate bug".to_string(),
                created_at_ms: 1_000,
                ..ChatMessage::default()
            },
            ChatMessage {
                id: "a1".to_string(),
                role: "assistant".to_string(),
                content: "All fixed.".to_string(),
                created_at_ms: 1_035,
                ..ChatMessage::default()
            },
        ];
        assert!(is_in_progress_streaming_assistant_message(
            &persisted, 1, turn
        ));

        // TurnCompleted clears overrides for s-stream while keeping s-other intact.
        state.apply_acp_event(
            AcpEvent::TurnCompleted {
                session_id: "s-stream".to_string(),
                cancelled: false,
                error: None,
            },
            1_040,
        );
        assert!(!state.is_streaming_thinking_expanded("s-stream", &think_id, false));
        assert!(state.is_streaming_tool_group_expanded("s-stream", &group_id));
        assert!(!state.is_streaming_tool_step_expanded("s-stream", "t1"));
        assert!(state.is_streaming_tool_step_expanded("s-other", "keep-step"));
    }

    #[test]
    fn optimistic_draft_submission_renders_immediately_and_hands_off_on_session_created() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![Project {
                id: "p-alpha".into(),
                name: "Alpha".into(),
                path: "/tmp/alpha".into(),
                ..Project::default()
            }],
            ..WorkspaceSnapshot::default()
        });
        state.begin_new_session_draft().expect("draft should start");
        assert!(
            state
                .new_session_draft
                .as_ref()
                .expect("draft")
                .optimistic_streaming_turn()
                .is_none()
        );

        state.load_error = Some("stale error".into());
        state.metadata_error = Some("stale meta error".into());
        let att = PromptAttachment {
            kind: ATTACHMENT_KIND_WORKSPACE.to_string(),
            rel_path: "README.md".to_string(),
            name: "README.md".to_string(),
            ..PromptAttachment::default()
        };
        state.begin_draft_submission("Hello first message".to_string(), vec![att.clone()], 1_000);

        assert!(state.load_error.is_none());
        assert!(state.metadata_error.is_none());
        let draft = state.new_session_draft.as_ref().expect("draft active");
        assert!(draft.submitting);
        let turn = draft
            .optimistic_streaming_turn()
            .expect("optimistic turn should be present immediately");
        assert_eq!(turn.user_prompt, "Hello first message");
        assert_eq!(turn.attachments, vec![att.clone()]);
        assert_eq!(turn.started_at_ms, 1_000);
        assert_eq!(turn.baseline_user_count, Some(0));
        assert!(!turn.activity.trim().is_empty());

        // Second begin_draft_submission (after async attachment resolution) preserves original started_at_ms.
        let resolved_att = PromptAttachment {
            size_bytes: 512,
            ..att.clone()
        };
        state.begin_draft_submission(
            "Hello first message".to_string(),
            vec![resolved_att.clone()],
            1_400,
        );
        let updated_turn = state
            .new_session_draft
            .as_ref()
            .expect("draft active")
            .optimistic_streaming_turn()
            .expect("optimistic turn still present");
        assert_eq!(updated_turn.started_at_ms, 1_000);
        assert_eq!(updated_turn.attachments, vec![resolved_att.clone()]);

        // SessionCreated takes over into real StreamingTurn preserving started_at_ms.
        let effect = state.apply_acp_event(
            AcpEvent::SessionCreated {
                session_id: "s-new-1".into(),
                workspace_path: "/tmp/alpha".into(),
                project_name: "Alpha".into(),
                prompt: "Hello first message".into(),
                attachments: vec![resolved_att.clone()],
            },
            3_500,
        );
        assert!(effect.chat_reset);
        assert!(state.new_session_draft.is_none());
        let real_turn = state
            .streaming_turns
            .get("s-new-1")
            .expect("real streaming turn registered");
        assert_eq!(real_turn.user_prompt, "Hello first message");
        assert_eq!(real_turn.started_at_ms, 1_000);
        assert_eq!(real_turn.attachments, vec![resolved_att]);
    }

    #[test]
    fn optimistic_draft_submission_clears_on_failure_and_manual_reset() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![Project {
                id: "p-alpha".into(),
                name: "Alpha".into(),
                path: "/tmp/alpha".into(),
                ..Project::default()
            }],
            ..WorkspaceSnapshot::default()
        });
        state.begin_new_session_draft().expect("draft should start");
        state.begin_draft_submission("First prompt".into(), Vec::new(), 2_000);
        assert!(
            state
                .new_session_draft
                .as_ref()
                .expect("draft")
                .optimistic_streaming_turn()
                .is_some()
        );

        let _ = state.apply_acp_event(
            AcpEvent::SessionCreateFailed {
                workspace_path: "/tmp/alpha".into(),
                prompt: "First prompt".into(),
                error: "spawn failed".into(),
            },
            2_500,
        );
        let draft = state
            .new_session_draft
            .as_ref()
            .expect("draft remains open");
        assert!(!draft.submitting);
        assert!(draft.pending_submission.is_none());
        assert!(draft.optimistic_streaming_turn().is_none());

        // Retry and clear_draft_submitting manually (e.g. sync error before ACP start).
        state.begin_draft_submission("Retry prompt".into(), Vec::new(), 3_000);
        assert!(
            state
                .new_session_draft
                .as_ref()
                .expect("draft")
                .optimistic_streaming_turn()
                .is_some()
        );
        state.clear_draft_submitting();
        let draft = state
            .new_session_draft
            .as_ref()
            .expect("draft remains open");
        assert!(!draft.submitting);
        assert!(draft.pending_submission.is_none());
        assert!(draft.optimistic_streaming_turn().is_none());
    }

    #[test]
    fn prompt_mention_picker_scopes_skills_and_workflows_and_clears_idle_draft_on_project_switch() {
        use agent_desk_core::workflow::{WorkflowStepSpec, WorkflowTemplate};

        let mut s_tad = make_session("s-tad");
        s_tad.project_name = "tad-workspace".into();
        s_tad.workspace_path = "/ws/tad-workspace".into();
        s_tad.agent_type = AgentType::Antigravity;
        s_tad.status = SessionStatus::Idle;
        s_tad.updated_at_ms = 200;

        let mut s_other = make_session("s-other");
        s_other.project_name = "other-proj".into();
        s_other.workspace_path = "/ws/other-proj".into();
        s_other.agent_type = AgentType::Antigravity;
        s_other.status = SessionStatus::Idle;
        s_other.updated_at_ms = 100;

        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            projects: vec![
                Project {
                    id: "p-tad".into(),
                    name: "tad-workspace".into(),
                    path: "/ws/tad-workspace".into(),
                    ..Project::default()
                },
                Project {
                    id: "p-other".into(),
                    name: "other-proj".into(),
                    path: "/ws/other-proj".into(),
                    ..Project::default()
                },
            ],
            sessions: vec![s_tad, s_other],
            ..WorkspaceSnapshot::default()
        });

        state.set_installed_skills(vec![
            SkillInfo {
                name: "brainstorming".into(),
                description: "global".into(),
                source: "global".into(),
                path: "/home/.agents/skills/brainstorming/SKILL.md".into(),
                workspace_path: String::new(),
                model_binding: None,
            },
            SkillInfo {
                name: "tad-cook".into(),
                description: "TAD cook".into(),
                source: "tad-workspace".into(),
                path: "/ws/tad-workspace/.agents/skills/tad-cook/SKILL.md".into(),
                workspace_path: "/ws/tad-workspace".into(),
                model_binding: None,
            },
            SkillInfo {
                name: "other-skill".into(),
                description: "Other".into(),
                source: "other-proj".into(),
                path: "/ws/other-proj/.agents/skills/other-skill/SKILL.md".into(),
                workspace_path: "/ws/other-proj".into(),
                model_binding: None,
            },
        ]);

        state.workflows.templates = vec![
            WorkflowTemplate {
                id: "wft-tad".into(),
                name: "TAD ship".into(),
                default_project_name: "tad-workspace".into(),
                steps: vec![WorkflowStepSpec::default()],
                ..WorkflowTemplate::default()
            },
            WorkflowTemplate {
                id: "wft-global".into(),
                name: "Merge code".into(),
                default_project_name: String::new(),
                steps: vec![WorkflowStepSpec::default()],
                ..WorkflowTemplate::default()
            },
        ];

        // 1. In other-proj, typing `/tad-` must NOT return tad-workspace skills or workflows.
        state.select_session("s-other".into());
        let text = "/tad-";
        state
            .prompt_mention_popup
            .sync_from_composer(text, text.len());
        let other_res = state.build_prompt_mention_sections_for_composer(text);
        assert!(
            other_res.flat_items.is_empty(),
            "expected no tad-workspace skills or workflows in other-proj, got: {:?}",
            other_res.flat_items
        );

        // 2. Opening a non-submitting draft in tad-workspace and then switching project via
        //    select_project must exit the stale draft so tad-* skills do not leak into other-proj.
        state.select_project(Some("tad-workspace".into()));
        assert_eq!(state.begin_new_session_draft(), Ok(()));
        assert!(
            state.active_skills().iter().any(|s| s.name == "tad-cook"),
            "tad-workspace draft should see tad-cook"
        );

        state.select_project(Some("other-proj".into()));
        assert!(
            state.new_session_draft.is_none(),
            "switching projects must clear non-submitting draft"
        );
        assert!(
            !state.active_skills().iter().any(|s| s.name == "tad-cook"),
            "tad-cook must not leak into other-proj after project switch"
        );
    }

    #[test]
    fn install_state_helpers_track_tools_and_phase() {
        use agent_desk_core::coding_agent_install::InstallPhase;

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        assert!(!state.is_agent_installing(&AgentType::OpenCode));
        assert!(state.install_state_for(&AgentType::OpenCode).is_none());

        state.apply_available_install_tools(BTreeSet::from(["brew".to_string()]));
        assert!(state.available_install_tools.contains("brew"));

        state.apply_install_state(
            &AgentType::OpenCode,
            AgentInstallState {
                phase: InstallPhase::Installing,
                method_id: Some("brew".to_string()),
                message: Some("Installing...".to_string()),
                log: "downloading".to_string(),
                started_at_ms: Some(1),
                finished_at_ms: None,
            },
        );
        assert!(state.is_agent_installing(&AgentType::OpenCode));
        assert_eq!(
            state
                .install_state_for(&AgentType::OpenCode)
                .and_then(|s| s.method_id.as_deref()),
            Some("brew")
        );

        state.apply_install_state(
            &AgentType::OpenCode,
            AgentInstallState {
                phase: InstallPhase::Success,
                method_id: Some("brew".to_string()),
                message: Some("Done".to_string()),
                log: "ok".to_string(),
                started_at_ms: Some(1),
                finished_at_ms: Some(2),
            },
        );
        assert!(!state.is_agent_installing(&AgentType::OpenCode));
    }

    #[test]
    fn active_context_usage_prefers_exact_and_falls_back_to_estimate() {
        use agent_desk_core::context_usage::{ContextUsageSource, SessionContextUsage};

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        assert_eq!(state.active_context_usage(), None);

        let session_id = "ctx-sess-1".to_string();
        state.snapshot.sessions.push(Session {
            id: session_id.clone(),
            model: "claude-sonnet-4".to_string(),
            ..Session::default()
        });
        state.selected_session_id = Some(session_id.clone());
        assert_eq!(state.active_context_usage(), None);

        state.set_messages(
            session_id.clone(),
            vec![ChatMessage {
                role: "user".to_string(),
                content: "a".repeat(400),
                ..ChatMessage::default()
            }],
        );
        let est = state
            .active_context_usage()
            .expect("expected estimated usage");
        assert_eq!(est.source, ContextUsageSource::Estimated);
        assert_eq!(est.input_tokens, 100);
        assert_eq!(est.total_tokens, 100);
        assert_eq!(est.context_window_limit, Some(200_000));

        let exact = SessionContextUsage {
            source: ContextUsageSource::Exact,
            input_tokens: 1_200,
            output_tokens: 300,
            reasoning_tokens: 50,
            cache_read_tokens: 400,
            total_tokens: 1_550,
            context_window_limit: Some(200_000),
            model: Some("claude-sonnet-4".to_string()),
            updated_at_ms: Some(1_700_000_000_000),
        };
        state.snapshot.sessions[0].context_usage = Some(exact.clone());
        assert_eq!(state.active_context_usage(), Some(exact.clone()));

        let breakdown = WorkspaceState::format_context_usage_breakdown(&exact);
        assert!(breakdown.contains("Exact"));
        assert!(breakdown.contains("1.2k"));
        assert!(breakdown.contains("300"));
        assert!(breakdown.contains("50"));
        assert!(breakdown.contains("400"));

        state.new_session_draft = Some(NewSessionDraft::default());
        assert_eq!(state.active_context_usage(), None);
    }

    #[test]
    fn dismiss_reply_suggestions_only_hides_matching_message_key() {
        let sess = Session {
            id: "sess-rs-1".to_string(),
            workspace_path: "/tmp/ws".to_string(),
            agent_type: AgentType::Antigravity,
            status: SessionStatus::Idle,
            ..Default::default()
        };
        let snap = WorkspaceSnapshot {
            sessions: vec![sess.clone()],
            ..Default::default()
        };
        let mut state = WorkspaceState::new(snap);
        let msg1 = ChatMessage {
            id: "m1".to_string(),
            session_id: sess.id.clone(),
            step_index: 3,
            role: "assistant".to_string(),
            content: "Should I commit?".to_string(),
            ..ChatMessage::default()
        };
        let key1 = WorkspaceState::reply_suggestion_message_key(&sess.id, &msg1);
        assert_eq!(key1, format!("{}:m1:3", sess.id));
        assert!(!state.is_reply_suggestions_dismissed(&sess.id, &key1));

        state.dismiss_reply_suggestions(&sess.id, key1.clone());
        assert!(state.is_reply_suggestions_dismissed(&sess.id, &key1));

        let msg2 = ChatMessage {
            id: "m2".to_string(),
            step_index: 4,
            ..msg1
        };
        let key2 = WorkspaceState::reply_suggestion_message_key(&sess.id, &msg2);
        assert!(!state.is_reply_suggestions_dismissed(&sess.id, &key2));
    }

    #[test]
    fn active_reply_suggestions_respects_visibility_guards() {
        let sess = Session {
            id: "sess-rs-2".to_string(),
            workspace_path: "/tmp/ws".to_string(),
            agent_type: AgentType::Antigravity,
            status: SessionStatus::Idle,
            ..Default::default()
        };
        let snap = WorkspaceSnapshot {
            sessions: vec![sess.clone()],
            ..Default::default()
        };
        let mut state = WorkspaceState::new(snap);
        state.selected_session_id = Some(sess.id.clone());
        let messages = vec![ChatMessage {
            id: "m1".to_string(),
            session_id: sess.id.clone(),
            step_index: 1,
            role: "assistant".to_string(),
            content: "Should I run the tests?".to_string(),
            ..ChatMessage::default()
        }];

        // Eligible idle state
        let (key, res) = state
            .active_reply_suggestions(&sess, &messages, true)
            .expect("expected reply suggestions");
        assert_eq!(res.suggestions.len(), 2);

        // Non-empty draft hides suggestions
        assert!(
            state
                .active_reply_suggestions(&sess, &messages, false)
                .is_none()
        );

        // Queued prompt hides suggestions
        state
            .queued_prompts
            .entry(sess.id.clone())
            .or_default()
            .push_back(QueuedPrompt {
                id: 1,
                prompt: "later".to_string(),
                agent_type: None,
                model: None,
                attachments: Vec::new(),
            });
        assert!(
            state
                .active_reply_suggestions(&sess, &messages, true)
                .is_none()
        );
        state.queued_prompts.clear();

        // Pending permission keyed by perm_id (matching production) hides suggestions
        state.pending_permissions.insert(
            "perm-1".to_string(),
            PendingPermissionInfo {
                id: "perm-1".to_string(),
                session_id: sess.id.clone(),
                tool_name: "run_command".to_string(),
                summary: "cargo test".to_string(),
                args_json: "{}".to_string(),
                created_at_ms: 1_000,
                questions: Vec::new(),
                parent_session_id: None,
                subagent_name: None,
            },
        );
        assert!(
            state
                .active_reply_suggestions(&sess, &messages, true)
                .is_none()
        );
        state.pending_permissions.clear();

        // Effective waiting subagents hides suggestions even without hint set
        let mut waiting_sub = sess.clone();
        waiting_sub.waiting_subagents = true;
        assert!(
            state
                .active_reply_suggestions(&waiting_sub, &messages, true)
                .is_none()
        );

        // Skill picker, voice listening, and dispatching queued session hide suggestions
        state.skill_picker_open = true;
        assert!(
            state
                .active_reply_suggestions(&sess, &messages, true)
                .is_none()
        );
        state.skill_picker_open = false;

        state.voice.listening = true;
        assert!(
            state
                .active_reply_suggestions(&sess, &messages, true)
                .is_none()
        );
        state.voice.listening = false;

        state.dispatching_queued_sessions.insert(sess.id.clone());
        assert!(
            state
                .active_reply_suggestions(&sess, &messages, true)
                .is_none()
        );
        state.dispatching_queued_sessions.clear();

        // Running status hides suggestions
        let mut running = sess.clone();
        running.status = SessionStatus::Running;
        assert!(
            state
                .active_reply_suggestions(&running, &messages, true)
                .is_none()
        );

        // Dismissed hides only that key
        state.dismiss_reply_suggestions(&sess.id, key);
        assert!(
            state
                .active_reply_suggestions(&sess, &messages, true)
                .is_none()
        );
    }

    #[test]
    fn worktree_nudge_silent_when_clean_and_no_active_sibling() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.new_session_draft = Some(NewSessionDraft {
            project_name: "ProjA".into(),
            workspace_path: "/tmp/proj-a".into(),
            ..NewSessionDraft::default()
        });
        let nudge = state.worktree_nudge_for_draft();
        assert_eq!(nudge.active_sibling_count, 0);
        assert!(!nudge.workspace_dirty);
        assert!(!nudge.should_suggest());
        assert!(nudge.message().is_none());
    }

    #[test]
    fn worktree_nudge_suggests_when_active_session_shares_workspace() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.snapshot.sessions.push(Session {
            id: "s-run".into(),
            workspace_path: "/tmp/proj-a".into(),
            status: SessionStatus::Running,
            ..Session::default()
        });
        state.new_session_draft = Some(NewSessionDraft {
            project_name: "ProjA".into(),
            workspace_path: "/tmp/proj-a".into(),
            ..NewSessionDraft::default()
        });
        let nudge = state.worktree_nudge_for_draft();
        assert_eq!(nudge.active_sibling_count, 1);
        assert!(nudge.should_suggest());
        let msg = nudge.message().expect("expected nudge message");
        assert!(msg.contains("other session"));
        assert_eq!(nudge.short_message().as_deref(), Some("1 active"));
    }

    #[test]
    fn worktree_nudge_suggests_when_workspace_git_dirty() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.new_session_draft = Some(NewSessionDraft {
            project_name: "ProjA".into(),
            workspace_path: "/tmp/proj-a".into(),
            workspace_git_dirty: true,
            ..NewSessionDraft::default()
        });
        let nudge = state.worktree_nudge_for_draft();
        assert!(nudge.workspace_dirty);
        assert!(nudge.should_suggest());
        let msg = nudge.message().expect("expected nudge message");
        assert!(msg.contains("uncommitted changes"));
        assert_eq!(
            nudge.short_message().as_deref(),
            Some("Uncommitted changes")
        );
    }

    #[test]
    fn worktree_nudge_ignores_other_workspaces_and_idle_sessions() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.snapshot.sessions.push(Session {
            id: "s-idle".into(),
            workspace_path: "/tmp/proj-a".into(),
            status: SessionStatus::Idle,
            ..Session::default()
        });
        state.snapshot.sessions.push(Session {
            id: "s-other".into(),
            workspace_path: "/tmp/proj-b".into(),
            status: SessionStatus::Running,
            ..Session::default()
        });
        state.new_session_draft = Some(NewSessionDraft {
            project_name: "ProjA".into(),
            workspace_path: "/tmp/proj-a".into(),
            ..NewSessionDraft::default()
        });
        let nudge = state.worktree_nudge_for_draft();
        assert_eq!(nudge.active_sibling_count, 0);
        assert!(!nudge.should_suggest());
        assert!(nudge.message().is_none());
    }

    #[test]
    fn worktree_nudge_returns_default_for_branch_and_sub_session_drafts() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.snapshot.sessions.push(Session {
            id: "s-run".into(),
            workspace_path: "/tmp/proj-a".into(),
            status: SessionStatus::Running,
            ..Session::default()
        });
        state.new_session_draft = Some(NewSessionDraft {
            project_name: "ProjA".into(),
            workspace_path: "/tmp/proj-a".into(),
            parent_session_id: Some("s-run".into()),
            workspace_git_dirty: true,
            ..NewSessionDraft::default()
        });
        assert!(!state.worktree_nudge_for_draft().should_suggest());

        state.new_session_draft = Some(NewSessionDraft {
            project_name: "ProjA".into(),
            workspace_path: "/tmp/proj-a".into(),
            branch_source: Some(BranchDraftSource {
                session_id: "s-run".into(),
                session_title: "Run".into(),
                step_index: 1,
                preview_snippet: "hi".into(),
                snapshot_count: 1,
            }),
            workspace_git_dirty: true,
            ..NewSessionDraft::default()
        });
        assert!(!state.worktree_nudge_for_draft().should_suggest());
    }

    #[test]
    fn set_draft_project_clears_stale_workspace_git_dirty() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.new_session_draft = Some(NewSessionDraft {
            project_name: "ProjA".into(),
            workspace_path: "/tmp/proj-a".into(),
            workspace_git_dirty: true,
            ..NewSessionDraft::default()
        });
        assert!(state.set_draft_project("ProjB".into(), "/tmp/proj-b".into()));
        let draft = state.new_session_draft.as_ref().unwrap();
        assert_eq!(draft.workspace_path, "/tmp/proj-b");
        assert!(!draft.workspace_git_dirty);
    }

    #[test]
    fn uncommitted_files_scan_rejects_stale_generation_and_clears_zero_entries() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        let gen1 = state.begin_uncommitted_files_scan();
        assert!(state.session_uncommitted_scan_in_flight);
        let gen2 = state.begin_uncommitted_files_scan();
        assert!(gen2 > gen1);

        let mut stale = HashMap::new();
        stale.insert("s-1".to_string(), 5);
        assert!(!state.apply_uncommitted_files_scan(gen1, stale));
        assert!(state.session_uncommitted_scan_in_flight);
        assert_eq!(state.uncommitted_file_count("s-1"), 0);

        let mut fresh = HashMap::new();
        fresh.insert("s-1".to_string(), 2);
        fresh.insert("s-2".to_string(), 0);
        assert!(state.apply_uncommitted_files_scan(gen2, fresh));
        assert!(!state.session_uncommitted_scan_in_flight);
        assert_eq!(state.uncommitted_file_count("s-1"), 2);
        assert_eq!(state.uncommitted_file_count("s-2"), 0);
        assert!(!state.session_uncommitted_files.contains_key("s-2"));

        let mut cleared = HashMap::new();
        cleared.insert("s-1".to_string(), 0);
        let gen3 = state.begin_uncommitted_files_scan();
        assert!(state.apply_uncommitted_files_scan(gen3, cleared));
        assert_eq!(state.uncommitted_file_count("s-1"), 0);
        assert!(!state.session_uncommitted_files.contains_key("s-1"));
    }

    #[test]
    fn apply_diff_summary_result_syncs_uncommitted_file_count() {
        use agent_desk_core::gitdiff::{DiffFileSummary, DiffSource, SessionDiffSummary};

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        let gen1 = state.begin_diff_summary_load("s-1");
        let summary = SessionDiffSummary {
            session_id: "s-1".to_string(),
            is_git_repo: true,
            source: DiffSource::WorkingTree,
            files: vec![
                DiffFileSummary {
                    path: "a.rs".to_string(),
                    touched_by_task: true,
                    ..DiffFileSummary::default()
                },
                DiffFileSummary {
                    path: "b.rs".to_string(),
                    touched_by_task: true,
                    ..DiffFileSummary::default()
                },
                DiffFileSummary {
                    path: "other.rs".to_string(),
                    touched_by_task: false,
                    ..DiffFileSummary::default()
                },
            ],
            ..SessionDiffSummary::default()
        };
        assert!(state.apply_diff_summary_result("s-1", gen1, Ok(summary)));
        assert_eq!(state.uncommitted_file_count("s-1"), 2);

        let gen2 = state.begin_diff_summary_load("s-1");
        let clean_summary = SessionDiffSummary {
            session_id: "s-1".to_string(),
            is_git_repo: true,
            source: DiffSource::Committed,
            files: vec![DiffFileSummary {
                path: "a.rs".to_string(),
                touched_by_task: true,
                ..DiffFileSummary::default()
            }],
            ..SessionDiffSummary::default()
        };
        assert!(state.apply_diff_summary_result("s-1", gen2, Ok(clean_summary)));
        assert_eq!(state.uncommitted_file_count("s-1"), 0);
    }

    #[test]
    fn gitforge_review_modals_open_switch_and_close_cleanly() {
        use agent_desk_core::gitforge::{PRReviewDraft, PRReviewVerdict};

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.gitforge.review_draft = Some(PRReviewDraft {
            head_sha: "abc123".to_string(),
            verdict: PRReviewVerdict::RequestChanges,
            overall_body: "Please revisit error handling".to_string(),
            ..PRReviewDraft::default()
        });

        // Pre-populated agent_review_modal is preserved when opening GitForgeAgentReview.
        state
            .gitforge
            .open_agent_review_modal(Some("codex".to_string()), Some("gpt-5".to_string()));
        state.open_modal(ActiveModal::GitForgeAgentReview);
        assert_eq!(state.active_modal, ActiveModal::GitForgeAgentReview);
        assert_eq!(
            state
                .gitforge
                .agent_review_modal
                .as_ref()
                .and_then(|m| m.agent.as_deref()),
            Some("codex")
        );
        assert!(state.gitforge.submit_review_modal.is_none());

        // Auto-initializes agent_review_modal if it was None.
        state.gitforge.close_agent_review_modal();
        state.open_modal(ActiveModal::GitForgeAgentReview);
        assert!(state.gitforge.agent_review_modal.is_some());

        // Switching to GitForgeSubmitReview clears agent_review_modal and seeds from review_draft.
        state.open_modal(ActiveModal::GitForgeSubmitReview);
        assert_eq!(state.active_modal, ActiveModal::GitForgeSubmitReview);
        assert!(state.gitforge.agent_review_modal.is_none());
        let submit = state.gitforge.submit_review_modal.as_ref().unwrap();
        assert_eq!(submit.verdict, PRReviewVerdict::RequestChanges);
        assert_eq!(submit.overall_body_draft, "Please revisit error handling");

        // Switching to an unrelated modal clears both review modals.
        state.open_modal(ActiveModal::Settings);
        assert_eq!(state.active_modal, ActiveModal::Settings);
        assert!(state.gitforge.agent_review_modal.is_none());
        assert!(state.gitforge.submit_review_modal.is_none());

        // close_modal clears transient review modals while preserving review_draft.
        state.open_modal(ActiveModal::GitForgeSubmitReview);
        assert!(state.gitforge.submit_review_modal.is_some());
        state.close_modal();
        assert_eq!(state.active_modal, ActiveModal::None);
        assert!(state.gitforge.agent_review_modal.is_none());
        assert!(state.gitforge.submit_review_modal.is_none());
        assert!(state.gitforge.review_draft.is_some());
    }
}
