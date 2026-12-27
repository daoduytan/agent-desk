use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::branch::normalize_branch_snapshot;
pub use crate::hub_reader::SessionProjectOverride;
use crate::hub_reader::{clean_unix_path, dedupe_trimmed_non_empty, path_basename, read_hub_data};
use crate::models::{
    ChatMessage, CoreError, Project, Session, SessionBranchOrigin, SessionGroup, SessionLabel,
    SessionLifecycleState, SessionStatus, SessionWorktreeInfo, WorkspaceSnapshot,
};
use crate::settings_store::{SettingsStore, SettingsTx};
use crate::workspace::{WorkspacePaths, compare_name_then_id, workspace_basename};

/// Allowed label palette colors shared across `state.db`, server API, and UI.
pub const VALID_LABEL_COLORS: [&str; 8] = [
    "blue", "red", "purple", "amber", "green", "teal", "pink", "slate",
];

/// Maximum number of Unicode scalar values allowed in a custom session title.
pub const MAX_SESSION_TITLE_CHARS: usize = 200;

/// Maximum number of Unicode scalar values allowed in a label name.
pub const MAX_LABEL_NAME_CHARS: usize = 32;

/// Maximum number of Unicode scalar values allowed in a session group name.
pub const MAX_GROUP_NAME_CHARS: usize = 48;

/// Maximum number of labels that may be assigned to a single session.
pub const MAX_LABELS_PER_SESSION: usize = 10;

const SETTING_BUCKET: &str = "setting";
const SETTING_LABELS_SEEDED: &str = "labels_seeded";

pub(crate) const BUCKET_PROJECT: &str = "project";
pub(crate) const BUCKET_DELETED_PROJECT: &str = "deleted_project";
pub(crate) const BUCKET_HIDDEN_PROJECT: &str = "hidden_project";
const BUCKET_SESSION_TITLE: &str = "session_title";
const BUCKET_SESSION_PIN: &str = "session_pin";
const BUCKET_SESSION_COMPLETED_AT: &str = "session_completed_at";
const BUCKET_SESSION_LIFECYCLE: &str = "session_lifecycle";
const BUCKET_SESSION_LABEL_DEF: &str = "session_label_def";
const BUCKET_DELETED_LABEL: &str = "deleted_label";
const BUCKET_SESSION_LABELS: &str = "session_labels";
const BUCKET_SESSION_PROJECT: &str = "session_project";
const BUCKET_DELETED_SESSION: &str = "deleted_session";
pub(crate) const BUCKET_SESSION_GROUP_DEF: &str = "session_group_def";
pub(crate) const BUCKET_DELETED_GROUP: &str = "deleted_group";
pub(crate) const BUCKET_SESSION_GROUP: &str = "session_group";
const BUCKET_SESSION_PARENT: &str = "session_parent";
const BUCKET_SESSION_BRANCH: &str = "session_branch";
const BUCKET_SESSION_WORKTREE: &str = "session_worktree";

const DEFAULT_SEED_LABELS: [(&str, &str); 4] = [
    ("Work", "blue"),
    ("Bug", "red"),
    ("Research", "purple"),
    ("Feature", "green"),
];

static LABEL_ID_SEQ: AtomicU64 = AtomicU64::new(1);
static GROUP_ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// Errors returned by writable metadata CRUD operations backed by `state.db`.
#[derive(Debug)]
pub enum MetadataError {
    InvalidInput { code: &'static str, message: String },
    NotFound { code: &'static str, message: String },
    Conflict { code: &'static str, message: String },
    Core(CoreError),
}

impl MetadataError {
    /// Returns the machine-readable error code for API and UI consumers, if any.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::InvalidInput { code, .. }
            | Self::NotFound { code, .. }
            | Self::Conflict { code, .. } => Some(code),
            Self::Core(_) => None,
        }
    }
}

impl fmt::Display for MetadataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput { message, .. }
            | Self::NotFound { message, .. }
            | Self::Conflict { message, .. } => f.write_str(message),
            Self::Core(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for MetadataError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Core(err) => Some(err),
            Self::InvalidInput { .. } | Self::NotFound { .. } | Self::Conflict { .. } => None,
        }
    }
}

impl From<CoreError> for MetadataError {
    fn from(err: CoreError) -> Self {
        Self::Core(err)
    }
}

/// Title override persisted in `state.db`'s `session_title` bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TitleOverride {
    Set(String),
    Cleared,
}

/// Session completion timestamp override persisted in `state.db`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionCompletedAtOverride {
    pub completed_at_ms: Option<i64>,
    pub updated_at_ms: i64,
}

/// Writable project/session/label/group/hierarchy overrides and tombstones read from `state.db`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StateOverrides {
    pub projects: HashMap<String, Project>,
    pub deleted_projects: HashSet<String>,
    pub hidden_project_overrides: HashMap<String, bool>,
    pub session_titles: HashMap<String, TitleOverride>,
    pub session_pins: HashMap<String, Option<i64>>,
    pub session_completed_at: HashMap<String, SessionCompletedAtOverride>,
    pub session_lifecycles: HashMap<String, Option<SessionLifecycleState>>,
    pub labels: HashMap<String, SessionLabel>,
    pub deleted_labels: HashSet<String>,
    pub session_labels: HashMap<String, Vec<String>>,
    pub session_projects: HashMap<String, SessionProjectOverride>,
    pub deleted_sessions: HashSet<String>,
    pub groups: HashMap<String, SessionGroup>,
    pub deleted_groups: HashSet<String>,
    pub session_groups: HashMap<String, Option<String>>,
    pub session_parents: HashMap<String, Option<String>>,
    pub session_branch_origins: HashMap<String, SessionBranchOrigin>,
    pub session_worktrees: HashMap<String, SessionWorktreeInfo>,
}

pub(crate) struct ParsedStateOverrides {
    pub(crate) overrides: StateOverrides,
    label_created_at: HashMap<String, i64>,
    group_created_at: HashMap<String, i64>,
    warnings: Vec<String>,
}

/// Reads all metadata overrides and tombstones from `state.db`, collecting non-fatal
/// parse warnings for any corrupt JSON rows.
pub fn read_state_overrides(
    store: &SettingsStore,
) -> Result<(StateOverrides, Vec<String>), CoreError> {
    let parsed = store.with_transaction(read_state_overrides_tx)?;
    Ok((parsed.overrides, parsed.warnings))
}

/// Returns `true` when `session_id` has a `deleted_session` tombstone in `overrides`.
pub fn is_deleted_in_state_overrides(overrides: &StateOverrides, session_id: &str) -> bool {
    let trimmed = session_id.trim();
    !trimmed.is_empty() && overrides.deleted_sessions.contains(trimmed)
}

/// Applies `state.db` overrides and tombstones on top of a single hydrated `Session`.
///
/// `base_title` must capture the pre-overlay title (from Antigravity summaries or the raw
/// `hub.db` `session` bucket) so `TitleOverride::Cleared` restores it without leaking any
/// `hub.db` `session_title` override.
pub fn apply_state_overrides_to_session(
    sess: &mut Session,
    base_title: &str,
    overrides: &StateOverrides,
    valid_label_ids: &HashSet<String>,
) {
    if let Some(title_override) = overrides.session_titles.get(&sess.id) {
        match title_override {
            TitleOverride::Set(title) => {
                let trimmed = title.trim();
                if !trimmed.is_empty() {
                    sess.title = trimmed.to_string();
                } else {
                    sess.title = resolve_base_title_or_fallback(base_title, &sess.id);
                }
            }
            TitleOverride::Cleared => {
                sess.title = resolve_base_title_or_fallback(base_title, &sess.id);
            }
        }
    } else if sess.title.trim().is_empty() {
        sess.title = resolve_base_title_or_fallback(base_title, &sess.id);
    }

    if let Some(proj_override) = overrides.session_projects.get(&sess.id) {
        sess.workspace_path = proj_override.workspace_path.clone();
        sess.project_name = proj_override.project_name.clone();
        sess.group_id.clear();
    }
    if sess.project_name.trim().is_empty() && !sess.workspace_path.trim().is_empty() {
        sess.project_name = workspace_basename(&sess.workspace_path);
    }

    if let Some(&pin_opt) = overrides.session_pins.get(&sess.id) {
        sess.pinned_at_ms = pin_opt;
    }

    if let Some(&lifecycle_opt) = overrides.session_lifecycles.get(&sess.id) {
        sess.lifecycle_state = lifecycle_opt;
    }

    if let Some(label_ids) = overrides.session_labels.get(&sess.id) {
        sess.label_ids = label_ids.clone();
    }
    filter_and_dedupe_session_labels(&mut sess.label_ids, valid_label_ids);

    if let Some(group_override) = overrides.session_groups.get(&sess.id) {
        match group_override {
            Some(gid) => sess.group_id = gid.trim().to_string(),
            None => sess.group_id.clear(),
        }
    }

    if let Some(parent_override) = overrides.session_parents.get(&sess.id) {
        match parent_override {
            Some(pid) => sess.parent_session_id = pid.trim().to_string(),
            None => sess.parent_session_id.clear(),
        }
    }

    if !sess.parent_session_id.is_empty()
        && (is_deleted_in_state_overrides(overrides, &sess.parent_session_id)
            || sess.parent_session_id == sess.id)
    {
        sess.parent_session_id.clear();
    }

    if let Some(origin) = overrides.session_branch_origins.get(&sess.id) {
        sess.branch_origin = Some(origin.clone());
    }

    if let Some(wt) = overrides.session_worktrees.get(&sess.id) {
        if !overrides.session_projects.contains_key(&sess.id) && !wt.repo_root.trim().is_empty() {
            sess.project_name = workspace_basename(&wt.repo_root);
        }
        sess.worktree = Some(wt.clone());
    } else if !overrides.session_projects.contains_key(&sess.id)
        && let Some(repo_root) = infer_repo_root_from_managed_worktree(&sess.workspace_path)
    {
        sess.project_name = workspace_basename(repo_root);
    }

    if let Some(&completed_override) = overrides.session_completed_at.get(&sess.id) {
        match completed_override.completed_at_ms {
            Some(completed_ms) if completed_ms > 0 => {
                let effective = sess
                    .last_completed_at_ms
                    .map_or(completed_ms, |existing| existing.max(completed_ms));
                sess.last_completed_at_ms = Some(effective);
                if sess.status == SessionStatus::Running && effective >= sess.updated_at_ms {
                    sess.status = SessionStatus::Idle;
                    sess.activity.clear();
                }
            }
            _ => {
                if sess
                    .last_completed_at_ms
                    .is_some_and(|existing| existing <= completed_override.updated_at_ms)
                {
                    sess.last_completed_at_ms = None;
                }
            }
        }
    }
}

/// Seeds the four default labels (`Work`, `Bug`, `Research`, `Feature`) once when both `hub.db`
/// and `state.db` have no effective labels yet.
///
/// Returns `Ok(true)` if default labels were inserted during this call, or `Ok(false)` when
/// already seeded or skipped because `hub.db` / `state.db` already contains labels.
pub fn ensure_default_labels_seeded(
    store: &SettingsStore,
    paths: &WorkspacePaths,
    now_ms: i64,
) -> Result<bool, CoreError> {
    store.with_transaction(|tx| {
        if tx.get_kv(SETTING_BUCKET, SETTING_LABELS_SEEDED)?.as_deref() == Some("true") {
            return Ok(false);
        }

        let (parsed, effective) = load_effective_labels_tx(tx, paths)?;
        if !effective.is_empty() {
            tx.set_kv(SETTING_BUCKET, SETTING_LABELS_SEEDED, "true")?;
            return Ok(false);
        }

        let mut occupied = collect_occupied_label_ids(&effective, &parsed.overrides);
        for (idx, (name, color)) in DEFAULT_SEED_LABELS.iter().enumerate() {
            let id = next_label_id(&occupied);
            occupied.insert(id.clone());
            let created_at = now_ms.saturating_add(i64::try_from(idx).unwrap_or(0));
            let rec = SessionLabelDefRecord {
                id: id.clone(),
                name: (*name).to_string(),
                color: (*color).to_string(),
                created_at,
            };
            let payload = to_json_string(&rec, BUCKET_SESSION_LABEL_DEF)?;
            tx.set_kv(BUCKET_SESSION_LABEL_DEF, &id, &payload)?;
        }

        tx.set_kv(SETTING_BUCKET, SETTING_LABELS_SEEDED, "true")?;
        Ok(true)
    })
}

/// Lists all effective session labels after merging `hub.db`, `state.db` overrides,
/// and `deleted_label` tombstones, sorted deterministically by name then ID.
pub fn list_effective_labels(
    store: &SettingsStore,
    paths: &WorkspacePaths,
) -> Result<Vec<SessionLabel>, CoreError> {
    let hub_data = read_hub_data(&paths.hub_db)?;
    let (overrides, _) = read_state_overrides(store)?;
    Ok(merge_effective_labels(hub_data.labels, &overrides))
}

/// Creates a new session label in `state.db`, auto-picking the least-used palette color when
/// `color` is `None` or blank.
pub fn create_label(
    store: &SettingsStore,
    paths: &WorkspacePaths,
    name: &str,
    color: Option<&str>,
    now_ms: i64,
) -> Result<SessionLabel, MetadataError> {
    let clean_name = validate_label_name(name)?;
    let requested_color = match color.map(str::trim).filter(|c| !c.is_empty()) {
        Some(raw) => Some(validate_label_color(raw)?),
        None => None,
    };

    store.with_transaction(|tx| {
        let (parsed, effective) = load_effective_labels_tx(tx, paths)?;
        if has_label_name_conflict(&effective, &clean_name, None) {
            return Ok(Err(MetadataError::Conflict {
                code: "duplicate_label",
                message: format!("Label '{clean_name}' already exists"),
            }));
        }

        let chosen_color = requested_color.unwrap_or_else(|| pick_least_used_color(&effective));
        let occupied = collect_occupied_label_ids(&effective, &parsed.overrides);
        let id = next_label_id(&occupied);
        let rec = SessionLabelDefRecord {
            id: id.clone(),
            name: clean_name.clone(),
            color: chosen_color.clone(),
            created_at: now_ms,
        };
        let payload = to_json_string(&rec, BUCKET_SESSION_LABEL_DEF)?;
        tx.set_kv(BUCKET_SESSION_LABEL_DEF, &id, &payload)?;

        Ok(Ok(SessionLabel {
            id,
            name: clean_name,
            color: chosen_color,
        }))
    })?
}

/// Updates an existing label (originating from either `hub.db` or `state.db`) by writing its
/// definition into `state.db`'s `session_label_def` bucket.
pub fn update_label(
    store: &SettingsStore,
    paths: &WorkspacePaths,
    label_id: &str,
    name: &str,
    color: &str,
    now_ms: i64,
) -> Result<SessionLabel, MetadataError> {
    let lid = label_id.trim();
    if lid.is_empty() {
        return Err(MetadataError::NotFound {
            code: "label_not_found",
            message: "Label not found".to_string(),
        });
    }
    let clean_name = validate_label_name(name)?;
    let clean_color = validate_label_color(color)?;

    store.with_transaction(|tx| {
        let (parsed, effective) = load_effective_labels_tx(tx, paths)?;
        if !effective.contains_key(lid) {
            return Ok(Err(MetadataError::NotFound {
                code: "label_not_found",
                message: format!("Label '{lid}' not found"),
            }));
        }
        if has_label_name_conflict(&effective, &clean_name, Some(lid)) {
            return Ok(Err(MetadataError::Conflict {
                code: "duplicate_label",
                message: format!("Label '{clean_name}' already exists"),
            }));
        }

        let created_at = parsed
            .label_created_at
            .get(lid)
            .copied()
            .filter(|&ts| ts > 0)
            .unwrap_or(now_ms);
        let rec = SessionLabelDefRecord {
            id: lid.to_string(),
            name: clean_name.clone(),
            color: clean_color.clone(),
            created_at,
        };
        let payload = to_json_string(&rec, BUCKET_SESSION_LABEL_DEF)?;
        tx.set_kv(BUCKET_SESSION_LABEL_DEF, lid, &payload)?;

        Ok(Ok(SessionLabel {
            id: lid.to_string(),
            name: clean_name,
            color: clean_color,
        }))
    })?
}

/// Deletes a label atomically by removing `session_label_def/{id}`, recording a
/// `deleted_label/{id}` tombstone, and stripping `{id}` from all `state.db` `session_labels` rows.
pub fn delete_label(
    store: &SettingsStore,
    paths: &WorkspacePaths,
    label_id: &str,
    now_ms: i64,
) -> Result<(), MetadataError> {
    let lid = label_id.trim();
    if lid.is_empty() {
        return Err(MetadataError::NotFound {
            code: "label_not_found",
            message: "Label not found".to_string(),
        });
    }

    store.with_transaction(|tx| {
        let (_parsed, effective) = load_effective_labels_tx(tx, paths)?;
        if !effective.contains_key(lid) {
            return Ok(Err(MetadataError::NotFound {
                code: "label_not_found",
                message: format!("Label '{lid}' not found"),
            }));
        }

        tx.delete_kv(BUCKET_SESSION_LABEL_DEF, lid)?;
        let tombstone_payload = to_json_string(
            &DeletedAtRecord { deleted_at: now_ms },
            BUCKET_DELETED_LABEL,
        )?;
        tx.set_kv(BUCKET_DELETED_LABEL, lid, &tombstone_payload)?;

        for (sess_id, raw_payload) in tx.list_bucket(BUCKET_SESSION_LABELS)? {
            let Ok(rec) = serde_json::from_str::<SessionLabelsRecord>(&raw_payload) else {
                continue;
            };
            let deduped = dedupe_trimmed_non_empty(&rec.label_ids);
            if !deduped.iter().any(|id| id == lid) {
                continue;
            }
            let filtered: Vec<String> = deduped.into_iter().filter(|id| id != lid).collect();
            let updated_payload = to_json_string(
                &SessionLabelsRecord {
                    label_ids: filtered,
                },
                BUCKET_SESSION_LABELS,
            )?;
            tx.set_kv(BUCKET_SESSION_LABELS, &sess_id, &updated_payload)?;
        }

        Ok(Ok(()))
    })?
}

/// Persists a custom session title (`<= 200` Unicode chars), or writes `{"cleared": true}` when
/// `title` is blank so the original base title is restored.
pub fn set_session_title(
    store: &SettingsStore,
    session_id: &str,
    title: &str,
) -> Result<(), MetadataError> {
    let sid = validate_session_id(session_id)?;
    if title.contains('\0') {
        return Err(MetadataError::InvalidInput {
            code: "invalid_title",
            message: "Session title cannot contain NUL bytes".to_string(),
        });
    }
    let trimmed = title.trim();
    if trimmed.chars().count() > MAX_SESSION_TITLE_CHARS {
        return Err(MetadataError::InvalidInput {
            code: "invalid_title",
            message: format!("Session title must be at most {MAX_SESSION_TITLE_CHARS} characters"),
        });
    }

    let payload = if trimmed.is_empty() {
        to_json_string(
            &SessionTitleClearedRecord { cleared: true },
            BUCKET_SESSION_TITLE,
        )?
    } else {
        to_json_string(
            &SessionTitleSetRecord { title: trimmed },
            BUCKET_SESSION_TITLE,
        )?
    };
    store.set_kv(BUCKET_SESSION_TITLE, sid, &payload)?;
    Ok(())
}

/// Pins or unpins a session in `state.db`, keeping `existing_pinned_at` unchanged when already
/// pinned and writing `{"pinnedAt": null}` when unpinned so `hub.db` pins are shadowed.
pub fn set_session_pin(
    store: &SettingsStore,
    session_id: &str,
    pinned: bool,
    existing_pinned_at: Option<i64>,
    now_ms: i64,
) -> Result<Option<i64>, MetadataError> {
    let sid = validate_session_id(session_id)?;
    let pinned_at = if pinned {
        Some(
            existing_pinned_at
                .filter(|&ts| ts > 0)
                .unwrap_or_else(|| now_ms.max(1)),
        )
    } else {
        None
    };

    let payload = to_json_string(&SessionPinRecord { pinned_at }, BUCKET_SESSION_PIN)?;
    store.set_kv(BUCKET_SESSION_PIN, sid, &payload)?;
    Ok(pinned_at)
}

/// Records or clears a session's last completion timestamp in `state.db`.
///
/// Storing `Some(ts)` suppresses stale disk `Running` states older than or equal to `ts` across
/// workspace reloads and restarts. Storing `None` records a clear marker timestamped at `now_ms`
/// so an earlier `hub.db` completion is cleared when a new turn starts without shadowing newer
/// completions written externally.
pub fn set_session_completed_at(
    store: &SettingsStore,
    session_id: &str,
    completed_at_ms: Option<i64>,
    now_ms: i64,
) -> Result<Option<i64>, MetadataError> {
    let sid = validate_session_id(session_id)?;
    let completed_at = completed_at_ms.map(|ts| ts.max(1));
    let updated_at = now_ms.max(1);
    let payload = to_json_string(
        &SessionCompletedAtRecord {
            completed_at,
            updated_at,
        },
        BUCKET_SESSION_COMPLETED_AT,
    )?;
    store.set_kv(BUCKET_SESSION_COMPLETED_AT, sid, &payload)?;
    Ok(completed_at)
}

/// Persists a session workflow lifecycle state in `state.db`, mapping `""` to `{"state": null}`
/// (`None`) to override any lifecycle state in `hub.db`.
pub fn set_session_lifecycle(
    store: &SettingsStore,
    session_id: &str,
    raw_state: &str,
) -> Result<Option<SessionLifecycleState>, MetadataError> {
    let sid = validate_session_id(session_id)?;
    let normalized = raw_state.trim().to_ascii_lowercase();
    let stored_state = match normalized.as_str() {
        "" => None,
        "active" => Some(SessionLifecycleState::Active),
        "on_hold" => Some(SessionLifecycleState::OnHold),
        "complete" => Some(SessionLifecycleState::Complete),
        "dropped" => Some(SessionLifecycleState::Dropped),
        _ => {
            return Err(MetadataError::InvalidInput {
                code: "invalid_lifecycle",
                message: format!("Invalid session lifecycle state '{raw_state}'"),
            });
        }
    };

    let payload = to_json_string(
        &SessionLifecycleWriteRecord {
            state: stored_state,
        },
        BUCKET_SESSION_LIFECYCLE,
    )?;
    store.set_kv(BUCKET_SESSION_LIFECYCLE, sid, &payload)?;
    Ok(stored_state)
}

/// Replaces the assigned labels for `session_id` in `state.db`, deduplicating while preserving
/// order, enforcing at most `10` labels, and rejecting unknown or deleted label IDs.
pub fn set_session_labels(
    store: &SettingsStore,
    paths: &WorkspacePaths,
    session_id: &str,
    label_ids: &[String],
) -> Result<Vec<String>, MetadataError> {
    let sid = validate_session_id(session_id)?;

    let mut seen = HashSet::with_capacity(label_ids.len());
    let mut deduped = Vec::with_capacity(label_ids.len());
    for raw in label_ids {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(MetadataError::InvalidInput {
                code: "unknown_label",
                message: "Label ID cannot be empty".to_string(),
            });
        }
        if seen.insert(trimmed.to_string()) {
            deduped.push(trimmed.to_string());
        }
    }

    if deduped.len() > MAX_LABELS_PER_SESSION {
        return Err(MetadataError::InvalidInput {
            code: "too_many_labels",
            message: format!("Each session can have at most {MAX_LABELS_PER_SESSION} labels"),
        });
    }

    store.with_transaction(|tx| {
        let (_parsed, effective) = load_effective_labels_tx(tx, paths)?;

        for lid in &deduped {
            if !effective.contains_key(lid) {
                return Ok(Err(MetadataError::InvalidInput {
                    code: "unknown_label",
                    message: format!("Unknown label '{lid}'"),
                }));
            }
        }

        let payload = to_json_string(
            &SessionLabelsRecord {
                label_ids: deduped.clone(),
            },
            BUCKET_SESSION_LABELS,
        )?;
        tx.set_kv(BUCKET_SESSION_LABELS, sid, &payload)?;
        Ok(Ok(deduped))
    })?
}

/// Reassigns `session_id` to an existing visible project directory in `snapshot.projects`,
/// rejecting active or queued sessions and invalid/missing project directories.
pub fn set_session_project(
    store: &SettingsStore,
    snapshot: &WorkspaceSnapshot,
    session_id: &str,
    project_id: Option<&str>,
    workspace_path: Option<&str>,
    is_active: bool,
    has_queue: bool,
) -> Result<SessionProjectOverride, MetadataError> {
    let sid = validate_session_id(session_id)?;
    if is_active {
        return Err(MetadataError::Conflict {
            code: "session_active",
            message: "Cannot move project while session is active".to_string(),
        });
    }
    if has_queue {
        return Err(MetadataError::Conflict {
            code: "session_has_queue",
            message: "Cannot move project while session has queued prompts".to_string(),
        });
    }

    let target = resolve_target_project(&snapshot.projects, project_id, workspace_path)
        .ok_or_else(|| MetadataError::InvalidInput {
            code: "invalid_project",
            message: "Target project is invalid or not found".to_string(),
        })?;

    let raw_path = target.path.trim();
    if raw_path.is_empty() || raw_path.contains('\0') {
        return Err(MetadataError::InvalidInput {
            code: "invalid_project",
            message: "Target project path is empty or invalid".to_string(),
        });
    }
    let clean_path = clean_unix_path(raw_path);
    if clean_path.is_empty() || !Path::new(&clean_path).is_dir() {
        return Err(MetadataError::InvalidInput {
            code: "invalid_project",
            message: format!("Project directory '{clean_path}' does not exist"),
        });
    }

    let pn_trimmed = target.name.trim();
    let project_name = if pn_trimmed.is_empty() {
        path_basename(&clean_path)
    } else {
        pn_trimmed.to_string()
    };

    let payload = to_json_string(
        &SessionProjectRecord {
            workspace_path: clean_path.clone(),
            project_name: project_name.clone(),
        },
        BUCKET_SESSION_PROJECT,
    )?;
    let clear_group_payload = to_json_string(
        &SessionGroupAssignRecord { group_id: None },
        BUCKET_SESSION_GROUP,
    )?;
    store.with_transaction(|tx| {
        tx.set_kv(BUCKET_SESSION_PROJECT, sid, &payload)?;
        tx.set_kv(BUCKET_SESSION_GROUP, sid, &clear_group_payload)?;
        unhide_project_tx(tx, &project_name, &clean_path)?;
        Ok(())
    })?;

    Ok(SessionProjectOverride {
        workspace_path: clean_path,
        project_name,
    })
}

/// Atomically writes `{"hidden": false}` into `state.db`'s `hidden_project` bucket for
/// `project_name`, normalized `workspace_path`, and workspace basename so read-only `hub.db`
/// hidden entries are cleanly overridden.
pub(crate) fn unhide_project_tx(
    tx: &SettingsTx<'_>,
    project_name: &str,
    workspace_path: &str,
) -> Result<(), CoreError> {
    let payload = to_json_string(
        &HiddenProjectRecord { hidden: false },
        BUCKET_HIDDEN_PROJECT,
    )?;
    let mut keys = BTreeSet::new();
    let name_key = project_name.trim().to_lowercase();
    if !name_key.is_empty() {
        keys.insert(name_key);
    }
    let ws_trimmed = workspace_path.trim();
    if !ws_trimmed.is_empty() {
        let ws_clean = clean_unix_path(ws_trimmed);
        if !ws_clean.is_empty() {
            keys.insert(ws_clean.to_lowercase());
            let base_key = workspace_basename(&ws_clean).to_lowercase();
            if !base_key.is_empty() {
                keys.insert(base_key);
            }
        }
        keys.insert(ws_trimmed.to_lowercase());
    }
    for key in keys {
        tx.set_kv(BUCKET_HIDDEN_PROJECT, &key, &payload)?;
    }
    Ok(())
}

/// Atomically tombstones `session_ids`, clears their writable override buckets and message
/// attachment bindings, detaches workflow-owned uploads, and returns unbound upload IDs for
/// post-commit directory cleanup.
pub(crate) fn tombstone_sessions_tx(
    tx: &SettingsTx<'_>,
    session_ids: &[String],
    now_ms: i64,
) -> Result<Vec<String>, CoreError> {
    let mut target_set = HashSet::new();
    for raw in session_ids {
        let sid = raw.trim();
        if !sid.is_empty() {
            target_set.insert(sid.to_string());
        }
    }
    if target_set.is_empty() {
        return Ok(Vec::new());
    }

    let tombstone_payload = to_json_string(
        &DeletedAtRecord { deleted_at: now_ms },
        BUCKET_DELETED_SESSION,
    )?;
    for sid in &target_set {
        tx.set_kv(BUCKET_DELETED_SESSION, sid, &tombstone_payload)?;
        for bucket in [
            BUCKET_SESSION_TITLE,
            BUCKET_SESSION_PIN,
            BUCKET_SESSION_COMPLETED_AT,
            BUCKET_SESSION_LIFECYCLE,
            BUCKET_SESSION_LABELS,
            BUCKET_SESSION_PROJECT,
            BUCKET_SESSION_GROUP,
            BUCKET_SESSION_PARENT,
            BUCKET_SESSION_BRANCH,
            BUCKET_SESSION_WORKTREE,
            crate::attachments::BUCKET_SESSION_MSG_ATTACHMENTS,
        ] {
            tx.delete_kv(bucket, sid)?;
        }
    }

    let mut removed_ids = Vec::new();
    for (att_id, raw) in tx.list_bucket(crate::attachments::BUCKET_ATTACHMENT)? {
        let Ok(mut rec) = serde_json::from_str::<crate::attachments::AttachmentRecord>(&raw) else {
            continue;
        };
        if !target_set.contains(rec.session_id.trim()) {
            continue;
        }
        if !rec.workflow_run_id.trim().is_empty() {
            rec.session_id.clear();
            if let Ok(payload) = serde_json::to_string(&rec) {
                tx.set_kv(crate::attachments::BUCKET_ATTACHMENT, &att_id, &payload)?;
            }
            continue;
        }
        tx.delete_kv(crate::attachments::BUCKET_ATTACHMENT, &att_id)?;
        removed_ids.push(att_id);
    }

    Ok(removed_ids)
}

/// Atomically hides/deletes `session_id` via a `deleted_session` tombstone and removes its
/// writable override buckets, `session_msg_attachments` bindings, and unbound session upload
/// records from `state.db` without modifying `hub.db`, `~/.agent-manager/`, or Antigravity files.
/// Managed upload directories under `<state.db parent>/attachments/<id>` are removed after commit.
pub fn delete_session(
    store: &SettingsStore,
    session_id: &str,
    is_active: bool,
    now_ms: i64,
) -> Result<(), MetadataError> {
    let sid = validate_session_id(session_id)?;
    if is_active {
        return Err(MetadataError::Conflict {
            code: "session_active",
            message: "Cannot delete an active session".to_string(),
        });
    }

    let target_ids = [sid.to_string()];
    let removed_attachment_ids =
        store.with_transaction(|tx| tombstone_sessions_tx(tx, &target_ids, now_ms))?;

    let attachments_dir = store.attachments_dir();
    for att_id in &removed_attachment_ids {
        let _ = crate::attachments::remove_managed_attachment_dir(&attachments_dir, att_id);
    }

    Ok(())
}

/// Resolves `session_id` to its root session ID within `sessions`, guarding against cycles
/// and returning `None` if `session_id` is empty or missing from `sessions`.
pub fn resolve_root_session_id(sessions: &[Session], session_id: &str) -> Option<String> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return None;
    }

    let by_id: HashMap<&str, &Session> = sessions
        .iter()
        .filter_map(|sess| {
            let id = sess.id.trim();
            (!id.is_empty()).then_some((id, sess))
        })
        .collect();
    if !by_id.contains_key(sid) {
        return None;
    }

    let mut visited: HashSet<&str> = HashSet::new();
    visited.insert(sid);
    let mut cur = sid;
    while let Some(sess) = by_id.get(cur) {
        let parent_id = sess.parent_session_id.trim();
        if parent_id.is_empty() || visited.contains(parent_id) || !by_id.contains_key(parent_id) {
            break;
        }
        visited.insert(parent_id);
        cur = parent_id;
    }
    Some(cur.to_string())
}

/// Infers the parent repository root when `raw_path` points directly to a managed Agent Desk
/// worktree directory (`<repo_root>/.worktrees/ad-<name>`).
pub(crate) fn infer_repo_root_from_managed_worktree(raw_path: &str) -> Option<&str> {
    let trimmed = raw_path.trim().trim_end_matches('/');
    let marker = format!("/{}/", crate::worktree::WORKTREE_DIR_NAME);
    let (repo_root, wt_name) = trimmed.rsplit_once(&marker)?;
    if repo_root.is_empty()
        || wt_name.contains('/')
        || !wt_name.starts_with(crate::worktree::WORKTREE_PREFIX)
    {
        return None;
    }
    Some(repo_root)
}

/// Returns the path used to associate `sess` with a project: `worktree.repo_root` when isolated
/// (and not explicitly moved via `session_projects`), otherwise the inferred repo root for a
/// managed `.worktrees/ad-*` directory, otherwise `sess.workspace_path`.
pub(crate) fn effective_session_project_path(sess: &Session) -> &str {
    if let Some(wt) = sess.worktree.as_ref()
        && !wt.repo_root.trim().is_empty()
        && (wt.worktree_path.trim().is_empty()
            || normalize_project_path(&sess.workspace_path)
                == normalize_project_path(&wt.worktree_path))
    {
        return wt.repo_root.trim();
    }
    if let Some(repo_root) = infer_repo_root_from_managed_worktree(&sess.workspace_path) {
        return repo_root;
    }
    &sess.workspace_path
}

/// Returns `true` when `sess` belongs to `proj` by matching normalized workspace paths (when
/// usable) or case-insensitive project names.
pub fn session_belongs_to_project(sess: &Session, proj: &Project) -> bool {
    let sess_path = effective_session_project_path(sess);
    if is_usable_workspace_path(sess_path) && is_usable_workspace_path(&proj.path) {
        return normalize_project_path(sess_path) == normalize_project_path(&proj.path);
    }
    if is_usable_workspace_path(sess_path) && !proj.path.trim().is_empty() {
        return normalize_project_path(sess_path) == normalize_project_path(&proj.path);
    }

    let sess_name = effective_session_project_name(sess);
    let proj_name = proj.name.trim();
    !sess_name.is_empty()
        && !proj_name.is_empty()
        && sess_name.to_lowercase() == proj_name.to_lowercase()
}

/// Enforces the 1-level parent-child invariant and clears invalid, orphaned, child, or
/// project-mismatched `group_id` assignments across `sessions`.
pub fn normalize_session_hierarchy_and_groups(
    sessions: &mut [Session],
    groups: &[SessionGroup],
    projects: &[Project],
) {
    normalize_parent_links(sessions);

    let group_by_id: HashMap<&str, &SessionGroup> = groups
        .iter()
        .filter_map(|grp| {
            let id = grp.id.trim();
            (!id.is_empty()).then_some((id, grp))
        })
        .collect();
    let project_by_id: HashMap<&str, &Project> = projects
        .iter()
        .filter_map(|proj| {
            let id = proj.id.trim();
            (!id.is_empty()).then_some((id, proj))
        })
        .collect();

    for sess in sessions.iter_mut() {
        if !sess.parent_session_id.is_empty() {
            sess.group_id.clear();
            continue;
        }
        let gid = sess.group_id.trim().to_string();
        if gid.is_empty() {
            sess.group_id.clear();
            continue;
        }
        let Some(grp) = group_by_id.get(gid.as_str()) else {
            sess.group_id.clear();
            continue;
        };
        let Some(proj) = project_by_id.get(grp.project_id.trim()) else {
            sess.group_id.clear();
            continue;
        };
        if session_belongs_to_project(sess, proj) {
            sess.group_id = gid;
        } else {
            sess.group_id.clear();
        }
    }
}

/// Creates a named session group scoped to `project_id` in `state.db`, optionally assigning
/// initial member sessions (resolved to root sessions and verified to belong to `project_id`).
pub fn create_group(
    store: &SettingsStore,
    snapshot: &WorkspaceSnapshot,
    project_id: &str,
    name: &str,
    session_ids: &[String],
    now_ms: i64,
) -> Result<SessionGroup, MetadataError> {
    let clean_pid = project_id.trim();
    if clean_pid.is_empty() {
        return Err(MetadataError::NotFound {
            code: "project_not_found",
            message: "Project not found".to_string(),
        });
    }
    let clean_name = validate_group_name(name)?;

    store.with_transaction(|tx| {
        let Some(proj) = snapshot.projects.iter().find(|p| p.id.trim() == clean_pid) else {
            return Ok(Err(MetadataError::NotFound {
                code: "project_not_found",
                message: format!("Project '{clean_pid}' not found"),
            }));
        };

        let parsed = read_state_overrides_tx(tx)?;
        let effective_groups = effective_groups_in_tx(snapshot, &parsed.overrides);
        if has_group_name_conflict(&effective_groups, clean_pid, &clean_name, None) {
            return Ok(Err(MetadataError::Conflict {
                code: "duplicate_group",
                message: format!("Group '{clean_name}' already exists in this project"),
            }));
        }

        let effective_sessions =
            build_effective_sessions_for_tx(&snapshot.sessions, &parsed.overrides);
        let (resolved_roots, stale_child_keys) =
            match resolve_group_member_roots(&effective_sessions, proj, session_ids) {
                Ok(res) => res,
                Err(err) => return Ok(Err(err)),
            };

        let mut occupied: HashSet<String> = effective_groups.keys().cloned().collect();
        occupied.extend(parsed.overrides.groups.keys().cloned());
        occupied.extend(parsed.overrides.deleted_groups.iter().cloned());
        let gid = next_group_id(&occupied);

        let rec = SessionGroupDefRecord {
            id: gid.clone(),
            project_id: clean_pid.to_string(),
            name: clean_name.clone(),
            created_at: now_ms,
            updated_at: now_ms,
        };
        let def_payload = to_json_string(&rec, BUCKET_SESSION_GROUP_DEF)?;
        tx.set_kv(BUCKET_SESSION_GROUP_DEF, &gid, &def_payload)?;
        tx.delete_kv(BUCKET_DELETED_GROUP, &gid)?;

        for child_id in stale_child_keys {
            tx.delete_kv(BUCKET_SESSION_GROUP, &child_id)?;
        }
        let assign_payload = to_json_string(
            &SessionGroupAssignRecord {
                group_id: Some(gid.clone()),
            },
            BUCKET_SESSION_GROUP,
        )?;
        for root_id in resolved_roots {
            tx.set_kv(BUCKET_SESSION_GROUP, &root_id, &assign_payload)?;
        }

        Ok(Ok(SessionGroup {
            id: gid,
            project_id: clean_pid.to_string(),
            name: clean_name,
        }))
    })?
}

/// Renames an existing session group (originating from either `hub.db` or `state.db`) by
/// writing its updated definition into `state.db`'s `session_group_def` bucket.
pub fn rename_group(
    store: &SettingsStore,
    snapshot: &WorkspaceSnapshot,
    group_id: &str,
    name: &str,
    now_ms: i64,
) -> Result<SessionGroup, MetadataError> {
    let gid = validate_group_id(group_id)?;
    let clean_name = validate_group_name(name)?;

    store.with_transaction(|tx| {
        let parsed = read_state_overrides_tx(tx)?;
        let effective_groups = effective_groups_in_tx(snapshot, &parsed.overrides);
        let Some(existing) = effective_groups.get(gid) else {
            return Ok(Err(MetadataError::NotFound {
                code: "group_not_found",
                message: format!("Group '{gid}' not found"),
            }));
        };
        if has_group_name_conflict(
            &effective_groups,
            &existing.project_id,
            &clean_name,
            Some(gid),
        ) {
            return Ok(Err(MetadataError::Conflict {
                code: "duplicate_group",
                message: format!("Group '{clean_name}' already exists in this project"),
            }));
        }

        write_group_def_tx(tx, &parsed, gid, &existing.project_id, &clean_name, now_ms)?;

        Ok(Ok(SessionGroup {
            id: gid.to_string(),
            project_id: existing.project_id.clone(),
            name: clean_name,
        }))
    })?
}

/// Atomically renames `group_id` and replaces its member root sessions in one `state.db`
/// transaction, rolling back all writes if either name or member validation fails.
pub fn update_group_and_sessions(
    store: &SettingsStore,
    snapshot: &WorkspaceSnapshot,
    group_id: &str,
    name: &str,
    session_ids: &[String],
    now_ms: i64,
) -> Result<SessionGroup, MetadataError> {
    let gid = validate_group_id(group_id)?;
    let clean_name = validate_group_name(name)?;

    store.with_transaction(|tx| {
        let parsed = read_state_overrides_tx(tx)?;
        let effective_groups = effective_groups_in_tx(snapshot, &parsed.overrides);
        let Some(existing) = effective_groups.get(gid).cloned() else {
            return Ok(Err(MetadataError::NotFound {
                code: "group_not_found",
                message: format!("Group '{gid}' not found"),
            }));
        };
        if has_group_name_conflict(
            &effective_groups,
            &existing.project_id,
            &clean_name,
            Some(gid),
        ) {
            return Ok(Err(MetadataError::Conflict {
                code: "duplicate_group",
                message: format!("Group '{clean_name}' already exists in this project"),
            }));
        }
        let Some(proj) = snapshot
            .projects
            .iter()
            .find(|p| p.id.trim() == existing.project_id.trim())
        else {
            return Ok(Err(MetadataError::NotFound {
                code: "project_not_found",
                message: format!("Project '{}' not found", existing.project_id),
            }));
        };

        let effective_sessions =
            build_effective_sessions_for_tx(&snapshot.sessions, &parsed.overrides);
        let (desired_roots, stale_child_keys) =
            match resolve_group_member_roots(&effective_sessions, proj, session_ids) {
                Ok(res) => res,
                Err(err) => return Ok(Err(err)),
            };

        write_group_def_tx(tx, &parsed, gid, &existing.project_id, &clean_name, now_ms)?;
        apply_group_sessions_tx(
            tx,
            snapshot,
            &parsed.overrides,
            gid,
            desired_roots,
            stale_child_keys,
        )?;

        Ok(Ok(SessionGroup {
            id: gid.to_string(),
            project_id: existing.project_id,
            name: clean_name,
        }))
    })?
}

/// Atomically deletes a group via `deleted_group/{id}` tombstone and clears `groupId` to `null`
/// on every member session across `snapshot.sessions` and `state.db`.
pub fn delete_group(
    store: &SettingsStore,
    snapshot: &WorkspaceSnapshot,
    group_id: &str,
    now_ms: i64,
) -> Result<(), MetadataError> {
    let gid = validate_group_id(group_id)?;

    store.with_transaction(|tx| {
        let parsed = read_state_overrides_tx(tx)?;
        let effective_groups = effective_groups_in_tx(snapshot, &parsed.overrides);
        if !effective_groups.contains_key(gid) {
            return Ok(Err(MetadataError::NotFound {
                code: "group_not_found",
                message: format!("Group '{gid}' not found"),
            }));
        }

        tx.delete_kv(BUCKET_SESSION_GROUP_DEF, gid)?;
        let tombstone_payload = to_json_string(
            &DeletedAtRecord { deleted_at: now_ms },
            BUCKET_DELETED_GROUP,
        )?;
        tx.set_kv(BUCKET_DELETED_GROUP, gid, &tombstone_payload)?;

        let affected_sessions =
            collect_group_member_ids_in_tx(&snapshot.sessions, &parsed.overrides, gid);
        let clear_payload = to_json_string(
            &SessionGroupAssignRecord { group_id: None },
            BUCKET_SESSION_GROUP,
        )?;
        for sid in affected_sessions {
            tx.set_kv(BUCKET_SESSION_GROUP, &sid, &clear_payload)?;
        }

        Ok(Ok(()))
    })?
}

/// Atomically replaces the member sessions of `group_id` in `state.db`, resolving child IDs
/// to roots and writing `{"groupId": null}` tombstones for removed members.
pub fn set_group_sessions(
    store: &SettingsStore,
    snapshot: &WorkspaceSnapshot,
    group_id: &str,
    session_ids: &[String],
    now_ms: i64,
) -> Result<SessionGroup, MetadataError> {
    let _ = now_ms;
    let gid = validate_group_id(group_id)?;

    store.with_transaction(|tx| {
        let parsed = read_state_overrides_tx(tx)?;
        let effective_groups = effective_groups_in_tx(snapshot, &parsed.overrides);
        let Some(grp) = effective_groups.get(gid).cloned() else {
            return Ok(Err(MetadataError::NotFound {
                code: "group_not_found",
                message: format!("Group '{gid}' not found"),
            }));
        };
        let Some(proj) = snapshot
            .projects
            .iter()
            .find(|p| p.id.trim() == grp.project_id.trim())
        else {
            return Ok(Err(MetadataError::NotFound {
                code: "project_not_found",
                message: format!("Project '{}' not found", grp.project_id),
            }));
        };

        let effective_sessions =
            build_effective_sessions_for_tx(&snapshot.sessions, &parsed.overrides);
        let (desired_roots, stale_child_keys) =
            match resolve_group_member_roots(&effective_sessions, proj, session_ids) {
                Ok(res) => res,
                Err(err) => return Ok(Err(err)),
            };

        apply_group_sessions_tx(
            tx,
            snapshot,
            &parsed.overrides,
            gid,
            desired_roots,
            stale_child_keys,
        )?;

        Ok(Ok(grp))
    })?
}

fn validate_group_id(group_id: &str) -> Result<&str, MetadataError> {
    let gid = group_id.trim();
    if gid.is_empty() {
        return Err(MetadataError::NotFound {
            code: "group_not_found",
            message: "Group not found".to_string(),
        });
    }
    Ok(gid)
}

fn write_group_def_tx(
    tx: &SettingsTx<'_>,
    parsed: &ParsedStateOverrides,
    gid: &str,
    project_id: &str,
    clean_name: &str,
    now_ms: i64,
) -> Result<(), CoreError> {
    let created_at = parsed
        .group_created_at
        .get(gid)
        .copied()
        .filter(|&ts| ts > 0)
        .unwrap_or(now_ms);
    let rec = SessionGroupDefRecord {
        id: gid.to_string(),
        project_id: project_id.to_string(),
        name: clean_name.to_string(),
        created_at,
        updated_at: now_ms,
    };
    let payload = to_json_string(&rec, BUCKET_SESSION_GROUP_DEF)?;
    tx.set_kv(BUCKET_SESSION_GROUP_DEF, gid, &payload)
}

fn apply_group_sessions_tx(
    tx: &SettingsTx<'_>,
    snapshot: &WorkspaceSnapshot,
    overrides: &StateOverrides,
    gid: &str,
    desired_roots: Vec<String>,
    stale_child_keys: Vec<String>,
) -> Result<(), CoreError> {
    let desired_set: HashSet<&str> = desired_roots.iter().map(String::as_str).collect();
    let current_members = collect_group_member_ids_in_tx(&snapshot.sessions, overrides, gid);

    let cleared_child_set: HashSet<String> = stale_child_keys.iter().cloned().collect();
    for child_id in stale_child_keys {
        tx.delete_kv(BUCKET_SESSION_GROUP, &child_id)?;
    }
    let clear_payload = to_json_string(
        &SessionGroupAssignRecord { group_id: None },
        BUCKET_SESSION_GROUP,
    )?;
    for sid in current_members {
        if !desired_set.contains(sid.as_str()) && !cleared_child_set.contains(&sid) {
            tx.set_kv(BUCKET_SESSION_GROUP, &sid, &clear_payload)?;
        }
    }
    let assign_payload = to_json_string(
        &SessionGroupAssignRecord {
            group_id: Some(gid.to_string()),
        },
        BUCKET_SESSION_GROUP,
    )?;
    for root_id in desired_roots {
        tx.set_kv(BUCKET_SESSION_GROUP, &root_id, &assign_payload)?;
    }
    Ok(())
}

/// Assigns or clears the group for `session_id` (automatically resolved to its root session),
/// returning the effective root session ID that was updated.
pub fn set_session_group(
    store: &SettingsStore,
    snapshot: &WorkspaceSnapshot,
    session_id: &str,
    group_id: Option<&str>,
    now_ms: i64,
) -> Result<String, MetadataError> {
    let _ = now_ms;
    let sid = session_id.trim();
    if sid.contains('\0') {
        return Err(MetadataError::InvalidInput {
            code: "invalid_session_id",
            message: "Session ID cannot contain NUL bytes".to_string(),
        });
    }
    if sid.is_empty() {
        return Err(MetadataError::NotFound {
            code: "session_not_found",
            message: "Session not found".to_string(),
        });
    }
    let clean_gid = group_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    store.with_transaction(|tx| {
        let parsed = read_state_overrides_tx(tx)?;
        let effective_sessions =
            build_effective_sessions_for_tx(&snapshot.sessions, &parsed.overrides);
        let Some(root_id) = resolve_root_session_id(&effective_sessions, sid) else {
            return Ok(Err(MetadataError::NotFound {
                code: "session_not_found",
                message: format!("Session '{sid}' not found"),
            }));
        };

        if let Some(ref gid) = clean_gid {
            let effective_groups = effective_groups_in_tx(snapshot, &parsed.overrides);
            let Some(grp) = effective_groups.get(gid) else {
                return Ok(Err(MetadataError::NotFound {
                    code: "group_not_found",
                    message: format!("Group '{gid}' not found"),
                }));
            };
            let Some(proj) = snapshot
                .projects
                .iter()
                .find(|p| p.id.trim() == grp.project_id.trim())
            else {
                return Ok(Err(MetadataError::NotFound {
                    code: "project_not_found",
                    message: format!("Project '{}' not found", grp.project_id),
                }));
            };
            let Some(root_sess) = effective_sessions.iter().find(|s| s.id == root_id) else {
                return Ok(Err(MetadataError::NotFound {
                    code: "session_not_found",
                    message: format!("Session '{root_id}' not found"),
                }));
            };
            if !session_belongs_to_project(root_sess, proj) {
                return Ok(Err(MetadataError::InvalidInput {
                    code: "session_project_mismatch",
                    message: format!(
                        "Session '{root_id}' does not belong to project '{}'",
                        grp.project_id
                    ),
                }));
            }
        }

        let payload = to_json_string(
            &SessionGroupAssignRecord {
                group_id: clean_gid,
            },
            BUCKET_SESSION_GROUP,
        )?;
        tx.set_kv(BUCKET_SESSION_GROUP, &root_id, &payload)?;
        if sid != root_id {
            tx.delete_kv(BUCKET_SESSION_GROUP, sid)?;
        }

        Ok(Ok(root_id))
    })?
}

/// Attaches `child_id` under `parent_id` (enforcing the 1-level invariant and clearing any
/// `groupId` on `child_id`), or detaches to an independent root when `parent_id` is `None`/blank.
pub fn set_session_parent(
    store: &SettingsStore,
    snapshot: &WorkspaceSnapshot,
    child_id: &str,
    parent_id: Option<&str>,
    now_ms: i64,
) -> Result<(), MetadataError> {
    let _ = now_ms;
    let cid = child_id.trim();
    if cid.contains('\0') {
        return Err(MetadataError::InvalidInput {
            code: "invalid_session_id",
            message: "Session ID cannot contain NUL bytes".to_string(),
        });
    }
    if cid.is_empty() {
        return Err(MetadataError::NotFound {
            code: "session_not_found",
            message: "Session not found".to_string(),
        });
    }
    if parent_id.is_some_and(|raw| raw.contains('\0')) {
        return Err(MetadataError::InvalidInput {
            code: "invalid_session_parent",
            message: "Parent session ID cannot contain NUL bytes".to_string(),
        });
    }
    let clean_pid = parent_id.map(str::trim).filter(|s| !s.is_empty());

    store.with_transaction(|tx| {
        let parsed = read_state_overrides_tx(tx)?;
        let effective_sessions =
            build_effective_sessions_for_tx(&snapshot.sessions, &parsed.overrides);
        if !effective_sessions.iter().any(|s| s.id == cid) {
            return Ok(Err(MetadataError::NotFound {
                code: "session_not_found",
                message: format!("Session '{cid}' not found"),
            }));
        }

        let Some(pid) = clean_pid else {
            let clear_parent_payload = to_json_string(
                &SessionParentRecord {
                    parent_session_id: None,
                },
                BUCKET_SESSION_PARENT,
            )?;
            tx.set_kv(BUCKET_SESSION_PARENT, cid, &clear_parent_payload)?;
            return Ok(Ok(()));
        };

        if cid == pid {
            return Ok(Err(MetadataError::InvalidInput {
                code: "invalid_session_parent",
                message: "A session cannot be its own parent".to_string(),
            }));
        }

        let Some(parent_sess) = effective_sessions.iter().find(|s| s.id == pid) else {
            return Ok(Err(MetadataError::NotFound {
                code: "session_not_found",
                message: format!("Parent session '{pid}' not found"),
            }));
        };

        if !parent_sess.parent_session_id.trim().is_empty() {
            return Ok(Err(MetadataError::InvalidInput {
                code: "invalid_session_parent",
                message: "Cannot nest more than 1 level under a child session".to_string(),
            }));
        }
        if effective_sessions
            .iter()
            .any(|s| s.id != cid && s.parent_session_id.trim() == cid)
        {
            return Ok(Err(MetadataError::InvalidInput {
                code: "invalid_session_parent",
                message: "A session that already has sub-conversations cannot become a child"
                    .to_string(),
            }));
        }

        let parent_payload = to_json_string(
            &SessionParentRecord {
                parent_session_id: Some(pid.to_string()),
            },
            BUCKET_SESSION_PARENT,
        )?;
        let clear_group_payload = to_json_string(
            &SessionGroupAssignRecord { group_id: None },
            BUCKET_SESSION_GROUP,
        )?;
        tx.set_kv(BUCKET_SESSION_PARENT, cid, &parent_payload)?;
        tx.set_kv(BUCKET_SESSION_GROUP, cid, &clear_group_payload)?;

        Ok(Ok(()))
    })?
}

/// Persists `session_parent/{child_id}` and clears `session_group/{child_id}` in `state.db`
/// for a brand-new session whose parent was already validated before ACP dispatch.
pub fn link_new_session_parent_raw(
    store: &SettingsStore,
    child_id: &str,
    parent_id: &str,
    now_ms: i64,
) -> Result<(), CoreError> {
    let _ = now_ms;
    let cid = child_id.trim();
    let pid = parent_id.trim();
    if cid.is_empty() || pid.is_empty() || cid == pid {
        return Err(CoreError::Parse(
            "invalid child_id or parent_id for new session link".to_string(),
        ));
    }

    let parent_payload = to_json_string(
        &SessionParentRecord {
            parent_session_id: Some(pid.to_string()),
        },
        BUCKET_SESSION_PARENT,
    )?;
    let clear_group_payload = to_json_string(
        &SessionGroupAssignRecord { group_id: None },
        BUCKET_SESSION_GROUP,
    )?;
    store.with_transaction(|tx| {
        tx.set_kv(BUCKET_SESSION_PARENT, cid, &parent_payload)?;
        tx.set_kv(BUCKET_SESSION_GROUP, cid, &clear_group_payload)?;
        Ok(())
    })
}

/// Persists `session_group/{session_id}` in `state.db` for a brand-new root session whose
/// group and project membership were already validated before ACP dispatch.
pub fn link_new_session_group_raw(
    store: &SettingsStore,
    session_id: &str,
    group_id: &str,
    now_ms: i64,
) -> Result<(), CoreError> {
    let _ = now_ms;
    let sid = session_id.trim();
    let gid = group_id.trim();
    if sid.is_empty() || gid.is_empty() {
        return Err(CoreError::Parse(
            "invalid session_id or group_id for new session link".to_string(),
        ));
    }

    let payload = to_json_string(
        &SessionGroupAssignRecord {
            group_id: Some(gid.to_string()),
        },
        BUCKET_SESSION_GROUP,
    )?;
    store.set_kv(BUCKET_SESSION_GROUP, sid, &payload)
}

/// Atomically normalizes and writes `session_branch/{new_session_id}`,
/// `session_parent/{new_session_id}`, and `session_group/{new_session_id} = null` into `state.db`.
pub fn save_session_branch_and_parent(
    store: &SettingsStore,
    new_session_id: &str,
    parent_session_id: &str,
    origin: SessionBranchOrigin,
    snapshot_messages: &[ChatMessage],
    now_ms: i64,
) -> Result<(), CoreError> {
    let new_sid = new_session_id.trim();
    let parent_sid = parent_session_id.trim();
    if new_sid.is_empty() || parent_sid.is_empty() || new_sid == parent_sid {
        return Err(CoreError::Parse(
            "invalid new_session_id or parent_session_id for branch persistence".to_string(),
        ));
    }

    let normalized_msgs = normalize_branch_snapshot(new_sid, snapshot_messages);
    let mut norm_origin = origin;
    norm_origin.source_session_id = norm_origin.source_session_id.trim().to_string();
    norm_origin.source_session_title = norm_origin.source_session_title.trim().to_string();
    norm_origin.snapshot_count = normalized_msgs.len();
    if norm_origin.created_at_ms <= 0 {
        norm_origin.created_at_ms = now_ms.max(1);
    }

    let branch_payload = to_json_string(
        &SessionBranchFullRecord {
            origin: Some(norm_origin),
            snapshot_messages: normalized_msgs,
        },
        BUCKET_SESSION_BRANCH,
    )?;
    let parent_payload = to_json_string(
        &SessionParentRecord {
            parent_session_id: Some(parent_sid.to_string()),
        },
        BUCKET_SESSION_PARENT,
    )?;
    let clear_group_payload = to_json_string(
        &SessionGroupAssignRecord { group_id: None },
        BUCKET_SESSION_GROUP,
    )?;

    store.with_transaction(|tx| {
        tx.set_kv(BUCKET_SESSION_BRANCH, new_sid, &branch_payload)?;
        tx.set_kv(BUCKET_SESSION_PARENT, new_sid, &parent_payload)?;
        tx.set_kv(BUCKET_SESSION_GROUP, new_sid, &clear_group_payload)?;
        Ok(())
    })
}

/// Lazily reads and sorts `snapshotMessages` from `state.db`'s `session_branch` bucket for
/// `session_id`, returning `Ok(None)` when no valid record is stored in `state.db`.
pub fn load_state_branch_snapshots(
    store: &SettingsStore,
    session_id: &str,
) -> Result<Option<Vec<ChatMessage>>, CoreError> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return Ok(None);
    }
    let Some(raw) = store.get_kv(BUCKET_SESSION_BRANCH, sid)? else {
        return Ok(None);
    };
    let Ok(mut branch) = serde_json::from_str::<SessionBranchFullRecord>(&raw) else {
        return Ok(None);
    };

    for msg in &mut branch.snapshot_messages {
        msg.is_branch_context = true;
    }
    branch.snapshot_messages.sort_by(|a, b| {
        a.step_index
            .cmp(&b.step_index)
            .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(Some(branch.snapshot_messages))
}

/// Persists git worktree metadata for an isolated regular session in `state.db`.
pub fn set_session_worktree(
    store: &SettingsStore,
    session_id: &str,
    info: &SessionWorktreeInfo,
) -> Result<(), MetadataError> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return Err(MetadataError::InvalidInput {
            code: "invalid_session_id",
            message: "session id must not be empty".to_string(),
        });
    }
    let payload = serde_json::to_string(info).map_err(|err| {
        MetadataError::Core(CoreError::Parse(format!(
            "serialize session worktree metadata: {err}"
        )))
    })?;
    store
        .set_kv(BUCKET_SESSION_WORKTREE, sid, &payload)
        .map_err(MetadataError::Core)
}

/// Reads stored git worktree metadata for `session_id` from `state.db`, if any.
pub fn get_session_worktree(
    store: &SettingsStore,
    session_id: &str,
) -> Result<Option<SessionWorktreeInfo>, MetadataError> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return Ok(None);
    }
    let Some(raw) = store
        .get_kv(BUCKET_SESSION_WORKTREE, sid)
        .map_err(MetadataError::Core)?
    else {
        return Ok(None);
    };
    let parsed = serde_json::from_str::<SessionWorktreeInfo>(&raw).ok();
    Ok(parsed)
}

/// Removes stored git worktree metadata for `session_id` from `state.db`.
pub fn clear_session_worktree(
    store: &SettingsStore,
    session_id: &str,
) -> Result<(), MetadataError> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return Ok(());
    }
    store
        .delete_kv(BUCKET_SESSION_WORKTREE, sid)
        .map_err(MetadataError::Core)
}

pub(crate) fn merge_effective_groups(
    mut hub_groups: HashMap<String, SessionGroup>,
    overrides: &StateOverrides,
    projects: &[Project],
) -> Vec<SessionGroup> {
    for (id, grp) in &overrides.groups {
        hub_groups.insert(id.clone(), grp.clone());
    }
    for deleted_id in &overrides.deleted_groups {
        hub_groups.remove(deleted_id);
    }

    let (project_ids, managed_by_name_key) = build_project_lookup_maps(projects);
    let mut groups: Vec<SessionGroup> = hub_groups
        .into_values()
        .filter_map(|mut grp| {
            grp.id = grp.id.trim().to_string();
            grp.name = grp.name.trim().to_string();
            grp.project_id =
                remap_inferred_project_id(&grp.project_id, &project_ids, &managed_by_name_key);
            if grp.id.is_empty()
                || grp.name.is_empty()
                || !project_ids.contains(grp.project_id.trim())
            {
                return None;
            }
            Some(grp)
        })
        .collect();

    groups.sort_by(|a, b| {
        a.project_id
            .cmp(&b.project_id)
            .then_with(|| compare_name_then_id(&a.name, &a.id, &b.name, &b.id))
    });
    groups
}

fn build_project_lookup_maps(projects: &[Project]) -> (HashSet<&str>, HashMap<String, &str>) {
    let mut project_ids = HashSet::with_capacity(projects.len());
    let mut managed_by_name_key: HashMap<String, &str> = HashMap::new();

    for proj in projects {
        let pid = proj.id.trim();
        if pid.is_empty() {
            continue;
        }
        project_ids.insert(pid);
        if !pid.starts_with("inferred:") && proj.source.trim() != "inferred" {
            let name_key = proj.name.trim().to_lowercase();
            if !name_key.is_empty() {
                managed_by_name_key.entry(name_key).or_insert(pid);
            }
        }
    }

    (project_ids, managed_by_name_key)
}

fn remap_inferred_project_id(
    raw_project_id: &str,
    project_ids: &HashSet<&str>,
    managed_by_name_key: &HashMap<String, &str>,
) -> String {
    let pid = raw_project_id.trim();
    if !project_ids.contains(pid)
        && let Some(raw_key) = pid.strip_prefix("inferred:")
    {
        let name_key = raw_key.trim().to_lowercase();
        if let Some(&managed_id) = managed_by_name_key.get(&name_key) {
            return managed_id.to_string();
        }
    }
    pid.to_string()
}

fn effective_groups_in_tx(
    snapshot: &WorkspaceSnapshot,
    overrides: &StateOverrides,
) -> HashMap<String, SessionGroup> {
    let (project_ids, managed_by_name_key) = build_project_lookup_maps(&snapshot.projects);
    let mut effective: HashMap<String, SessionGroup> = snapshot
        .groups
        .iter()
        .map(|g| (g.id.clone(), g.clone()))
        .collect();

    for (id, grp) in &overrides.groups {
        let mut adjusted = grp.clone();
        adjusted.project_id =
            remap_inferred_project_id(&adjusted.project_id, &project_ids, &managed_by_name_key);
        if project_ids.contains(adjusted.project_id.trim()) {
            effective.insert(id.clone(), adjusted);
        }
    }
    for deleted_id in &overrides.deleted_groups {
        effective.remove(deleted_id);
    }
    effective
}

fn build_effective_sessions_for_tx(
    snapshot_sessions: &[Session],
    overrides: &StateOverrides,
) -> Vec<Session> {
    let mut sessions: Vec<Session> = snapshot_sessions
        .iter()
        .filter(|sess| !is_deleted_in_state_overrides(overrides, &sess.id))
        .cloned()
        .collect();

    for sess in &mut sessions {
        if let Some(proj_override) = overrides.session_projects.get(&sess.id) {
            sess.workspace_path = proj_override.workspace_path.clone();
            sess.project_name = proj_override.project_name.clone();
            sess.group_id.clear();
        }
        if let Some(wt) = overrides.session_worktrees.get(&sess.id) {
            if !overrides.session_projects.contains_key(&sess.id) && !wt.repo_root.trim().is_empty()
            {
                sess.project_name = workspace_basename(&wt.repo_root);
            }
            sess.worktree = Some(wt.clone());
        }
        if let Some(group_override) = overrides.session_groups.get(&sess.id) {
            match group_override {
                Some(gid) => sess.group_id = gid.trim().to_string(),
                None => sess.group_id.clear(),
            }
        }
        if let Some(parent_override) = overrides.session_parents.get(&sess.id) {
            match parent_override {
                Some(pid) => sess.parent_session_id = pid.trim().to_string(),
                None => sess.parent_session_id.clear(),
            }
        }
    }

    normalize_parent_links(&mut sessions);
    sessions
}

fn normalize_parent_links(sessions: &mut [Session]) {
    let valid_ids: HashSet<String> = sessions
        .iter()
        .filter_map(|sess| {
            let id = sess.id.trim();
            (!id.is_empty()).then(|| id.to_string())
        })
        .collect();

    let raw_parents: HashMap<String, String> = sessions
        .iter()
        .filter_map(|sess| {
            let id = sess.id.trim();
            let pid = sess.parent_session_id.trim();
            if id.is_empty() || pid.is_empty() || pid == id || !valid_ids.contains(pid) {
                None
            } else {
                Some((id.to_string(), pid.to_string()))
            }
        })
        .collect();

    for sess in sessions.iter_mut() {
        let sid = sess.id.trim();
        if sid.is_empty() {
            sess.parent_session_id.clear();
            continue;
        }
        let mut visited: HashSet<&str> = HashSet::new();
        visited.insert(sid);
        let mut cur = sid;
        let mut hit_cycle = false;
        while let Some(next_parent) = raw_parents.get(cur) {
            if !visited.insert(next_parent.as_str()) {
                hit_cycle = true;
                break;
            }
            cur = next_parent.as_str();
        }

        if hit_cycle || cur == sid {
            sess.parent_session_id.clear();
        } else {
            sess.parent_session_id = cur.to_string();
        }
    }
}

fn resolve_group_member_roots(
    sessions: &[Session],
    proj: &Project,
    session_ids: &[String],
) -> Result<(Vec<String>, Vec<String>), MetadataError> {
    let by_id: HashMap<&str, &Session> = sessions
        .iter()
        .filter_map(|sess| {
            let id = sess.id.trim();
            (!id.is_empty()).then_some((id, sess))
        })
        .collect();

    let mut seen_roots = HashSet::with_capacity(session_ids.len());
    let mut resolved_roots = Vec::with_capacity(session_ids.len());
    let mut seen_stale_children = HashSet::new();
    let mut stale_child_keys = Vec::new();

    for raw_sid in session_ids {
        let sid = raw_sid.trim();
        if sid.is_empty() {
            continue;
        }
        let Some(root_id) = resolve_root_session_id(sessions, sid) else {
            return Err(MetadataError::NotFound {
                code: "session_not_found",
                message: format!("Session '{sid}' not found"),
            });
        };
        let Some(root_sess) = by_id.get(root_id.as_str()) else {
            return Err(MetadataError::NotFound {
                code: "session_not_found",
                message: format!("Session '{root_id}' not found"),
            });
        };
        if !session_belongs_to_project(root_sess, proj) {
            return Err(MetadataError::InvalidInput {
                code: "session_project_mismatch",
                message: format!(
                    "Session '{root_id}' does not belong to project '{}'",
                    proj.id
                ),
            });
        }
        if sid != root_id && seen_stale_children.insert(sid.to_string()) {
            stale_child_keys.push(sid.to_string());
        }
        if seen_roots.insert(root_id.clone()) {
            resolved_roots.push(root_id);
        }
    }

    Ok((resolved_roots, stale_child_keys))
}

fn collect_group_member_ids_in_tx(
    snapshot_sessions: &[Session],
    overrides: &StateOverrides,
    group_id: &str,
) -> BTreeSet<String> {
    let mut members = BTreeSet::new();
    for sess in snapshot_sessions {
        if overrides.deleted_sessions.contains(&sess.id) {
            continue;
        }
        let effective_gid = match overrides.session_groups.get(&sess.id) {
            Some(Some(gid)) => Some(gid.trim()),
            Some(None) => None,
            None => {
                let g = sess.group_id.trim();
                (!g.is_empty()).then_some(g)
            }
        };
        if effective_gid == Some(group_id) {
            members.insert(sess.id.clone());
        }
    }
    for (sid, group_opt) in &overrides.session_groups {
        if overrides.deleted_sessions.contains(sid) {
            continue;
        }
        if group_opt.as_deref().map(str::trim) == Some(group_id) {
            members.insert(sid.clone());
        }
    }
    members
}

pub(crate) fn merge_effective_labels_map(
    mut hub_labels: HashMap<String, SessionLabel>,
    overrides: &StateOverrides,
) -> HashMap<String, SessionLabel> {
    for (id, lbl) in &overrides.labels {
        hub_labels.insert(id.clone(), lbl.clone());
    }
    for deleted_id in &overrides.deleted_labels {
        hub_labels.remove(deleted_id);
    }
    hub_labels
}

pub(crate) fn merge_effective_labels(
    hub_labels: HashMap<String, SessionLabel>,
    overrides: &StateOverrides,
) -> Vec<SessionLabel> {
    let mut labels: Vec<SessionLabel> = merge_effective_labels_map(hub_labels, overrides)
        .into_values()
        .collect();
    labels.sort_by(|a, b| compare_name_then_id(&a.name, &a.id, &b.name, &b.id));
    labels
}

pub(crate) fn resolve_base_title_or_fallback(base_title: &str, session_id: &str) -> String {
    let trimmed = base_title.trim();
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else {
        let short_id: String = session_id.chars().take(8).collect();
        format!("Session #{short_id}")
    }
}

fn load_effective_labels_tx(
    tx: &SettingsTx<'_>,
    paths: &WorkspacePaths,
) -> Result<(ParsedStateOverrides, HashMap<String, SessionLabel>), CoreError> {
    let hub_data = read_hub_data(&paths.hub_db)?;
    let parsed = read_state_overrides_tx(tx)?;
    let effective = merge_effective_labels_map(hub_data.labels, &parsed.overrides);
    Ok((parsed, effective))
}

pub(crate) fn read_state_overrides_tx(
    tx: &SettingsTx<'_>,
) -> Result<ParsedStateOverrides, CoreError> {
    let mut overrides = StateOverrides::default();
    let mut label_created_at = HashMap::new();
    let mut group_created_at = HashMap::new();
    let mut warnings = Vec::new();

    read_projects_bucket(tx, &mut overrides.projects, &mut warnings)?;
    read_deleted_tombstone_bucket(
        tx,
        BUCKET_DELETED_PROJECT,
        &mut overrides.deleted_projects,
        &mut warnings,
    )?;
    read_hidden_projects_bucket(tx, &mut overrides.hidden_project_overrides, &mut warnings)?;
    read_label_defs_bucket(
        tx,
        &mut overrides.labels,
        &mut label_created_at,
        &mut warnings,
    )?;
    read_deleted_tombstone_bucket(
        tx,
        BUCKET_DELETED_LABEL,
        &mut overrides.deleted_labels,
        &mut warnings,
    )?;
    read_group_defs_bucket(
        tx,
        &mut overrides.groups,
        &mut group_created_at,
        &mut warnings,
    )?;
    read_deleted_tombstone_bucket(
        tx,
        BUCKET_DELETED_GROUP,
        &mut overrides.deleted_groups,
        &mut warnings,
    )?;
    read_session_titles_bucket(tx, &mut overrides.session_titles, &mut warnings)?;
    read_session_pins_bucket(tx, &mut overrides.session_pins, &mut warnings)?;
    read_session_completed_at_bucket(tx, &mut overrides.session_completed_at, &mut warnings)?;
    read_session_lifecycles_bucket(tx, &mut overrides.session_lifecycles, &mut warnings)?;
    read_session_labels_bucket(tx, &mut overrides.session_labels, &mut warnings)?;
    read_session_projects_bucket(tx, &mut overrides.session_projects, &mut warnings)?;
    read_session_groups_bucket(tx, &mut overrides.session_groups, &mut warnings)?;
    read_session_parents_bucket(tx, &mut overrides.session_parents, &mut warnings)?;
    read_session_branch_origins_bucket(tx, &mut overrides.session_branch_origins, &mut warnings)?;
    read_session_worktrees_bucket(tx, &mut overrides.session_worktrees, &mut warnings)?;
    read_deleted_tombstone_bucket(
        tx,
        BUCKET_DELETED_SESSION,
        &mut overrides.deleted_sessions,
        &mut warnings,
    )?;

    Ok(ParsedStateOverrides {
        overrides,
        label_created_at,
        group_created_at,
        warnings,
    })
}

fn read_projects_bucket(
    tx: &SettingsTx<'_>,
    projects: &mut HashMap<String, Project>,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    for (raw_id, payload) in tx.list_bucket(BUCKET_PROJECT)? {
        let Some(mut proj) =
            parse_state_row::<Project>(warnings, BUCKET_PROJECT, &raw_id, &payload)
        else {
            continue;
        };
        let pid = {
            let trimmed = proj.id.trim();
            if trimmed.is_empty() {
                raw_id.trim().to_string()
            } else {
                trimmed.to_string()
            }
        };
        if pid.is_empty() {
            continue;
        }
        proj.id = pid.clone();
        proj.path = clean_unix_path(proj.path.trim());
        proj.name = proj.name.trim().to_string();
        if proj.name.is_empty() && !proj.path.is_empty() {
            proj.name = path_basename(&proj.path);
        }
        proj.node_id = proj.node_id.trim().to_string();
        proj.source = proj.source.trim().to_string();
        proj.git_account_id = proj.git_account_id.trim().to_string();
        proj.remote_full_name = proj.remote_full_name.trim().to_string();
        projects.insert(pid, proj);
    }
    Ok(())
}

fn read_hidden_projects_bucket(
    tx: &SettingsTx<'_>,
    overrides: &mut HashMap<String, bool>,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    for (raw_id, payload) in tx.list_bucket(BUCKET_HIDDEN_PROJECT)? {
        let key = raw_id.trim().to_lowercase();
        if key.is_empty() {
            continue;
        }
        let trimmed = payload.trim();
        if let Ok(flag) = serde_json::from_str::<bool>(trimmed) {
            overrides.insert(key, flag);
            continue;
        }
        if let Some(rec) = parse_state_row::<HiddenProjectRecord>(
            warnings,
            BUCKET_HIDDEN_PROJECT,
            &raw_id,
            trimmed,
        ) {
            overrides.insert(key, rec.hidden);
        }
    }
    Ok(())
}

fn read_label_defs_bucket(
    tx: &SettingsTx<'_>,
    labels: &mut HashMap<String, SessionLabel>,
    label_created_at: &mut HashMap<String, i64>,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    for (raw_id, payload) in tx.list_bucket(BUCKET_SESSION_LABEL_DEF)? {
        let Some(rec) = parse_state_row::<SessionLabelDefRecord>(
            warnings,
            BUCKET_SESSION_LABEL_DEF,
            &raw_id,
            &payload,
        ) else {
            continue;
        };
        let lid = rec.id.trim().to_string();
        let name = rec.name.trim().to_string();
        let color = rec.color.trim().to_ascii_lowercase();
        if lid.is_empty() || name.is_empty() || color.is_empty() {
            warnings.push(format!(
                "incomplete label definition in state.db bucket '{BUCKET_SESSION_LABEL_DEF}' id '{raw_id}'"
            ));
            continue;
        }
        if rec.created_at > 0 {
            label_created_at.insert(lid.clone(), rec.created_at);
        }
        labels.insert(
            lid.clone(),
            SessionLabel {
                id: lid,
                name,
                color,
            },
        );
    }
    Ok(())
}

fn read_deleted_tombstone_bucket(
    tx: &SettingsTx<'_>,
    bucket: &str,
    target: &mut HashSet<String>,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    for (raw_id, payload) in tx.list_bucket(bucket)? {
        let trimmed_id = raw_id.trim();
        if trimmed_id.is_empty()
            || parse_state_row::<serde_json::Value>(warnings, bucket, &raw_id, &payload).is_none()
        {
            continue;
        }
        target.insert(trimmed_id.to_string());
    }
    Ok(())
}

fn read_session_titles_bucket(
    tx: &SettingsTx<'_>,
    target: &mut HashMap<String, TitleOverride>,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    for (raw_id, payload) in tx.list_bucket(BUCKET_SESSION_TITLE)? {
        let trimmed_id = raw_id.trim();
        if trimmed_id.is_empty() {
            continue;
        }
        let Some(rec) = parse_state_row::<SessionTitleReadRecord>(
            warnings,
            BUCKET_SESSION_TITLE,
            &raw_id,
            &payload,
        ) else {
            continue;
        };
        if rec.cleared == Some(true) {
            target.insert(trimmed_id.to_string(), TitleOverride::Cleared);
        } else if let Some(title) = rec.title {
            let trimmed_title = title.trim();
            let val = if trimmed_title.is_empty() {
                TitleOverride::Cleared
            } else {
                TitleOverride::Set(trimmed_title.to_string())
            };
            target.insert(trimmed_id.to_string(), val);
        } else {
            warnings.push(format!(
                "invalid payload shape in state.db bucket '{BUCKET_SESSION_TITLE}' id '{raw_id}'"
            ));
        }
    }
    Ok(())
}

fn read_session_pins_bucket(
    tx: &SettingsTx<'_>,
    target: &mut HashMap<String, Option<i64>>,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    for (raw_id, payload) in tx.list_bucket(BUCKET_SESSION_PIN)? {
        let trimmed_id = raw_id.trim();
        if trimmed_id.is_empty() {
            continue;
        }
        let Some(rec) =
            parse_state_row::<SessionPinRecord>(warnings, BUCKET_SESSION_PIN, &raw_id, &payload)
        else {
            continue;
        };
        target.insert(trimmed_id.to_string(), rec.pinned_at.filter(|&ms| ms > 0));
    }
    Ok(())
}

fn read_session_completed_at_bucket(
    tx: &SettingsTx<'_>,
    target: &mut HashMap<String, SessionCompletedAtOverride>,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    for (raw_id, payload) in tx.list_bucket(BUCKET_SESSION_COMPLETED_AT)? {
        let trimmed_id = raw_id.trim();
        if trimmed_id.is_empty() {
            continue;
        }
        let Some(rec) = parse_state_row::<SessionCompletedAtRecord>(
            warnings,
            BUCKET_SESSION_COMPLETED_AT,
            &raw_id,
            &payload,
        ) else {
            continue;
        };
        let completed_at_ms = rec.completed_at.filter(|&ms| ms > 0);
        let updated_at_ms = rec.updated_at.max(completed_at_ms.unwrap_or(0)).max(0);
        target.insert(
            trimmed_id.to_string(),
            SessionCompletedAtOverride {
                completed_at_ms,
                updated_at_ms,
            },
        );
    }
    Ok(())
}

fn read_session_lifecycles_bucket(
    tx: &SettingsTx<'_>,
    target: &mut HashMap<String, Option<SessionLifecycleState>>,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    for (raw_id, payload) in tx.list_bucket(BUCKET_SESSION_LIFECYCLE)? {
        let trimmed_id = raw_id.trim();
        if trimmed_id.is_empty() {
            continue;
        }
        let Some(rec) = parse_state_row::<SessionLifecycleReadRecord>(
            warnings,
            BUCKET_SESSION_LIFECYCLE,
            &raw_id,
            &payload,
        ) else {
            continue;
        };
        match rec.state {
            None => {
                target.insert(trimmed_id.to_string(), None);
            }
            Some(raw_state) => {
                let parsed = match raw_state.trim().to_ascii_lowercase().as_str() {
                    "active" => Some(SessionLifecycleState::Active),
                    "on_hold" => Some(SessionLifecycleState::OnHold),
                    "complete" => Some(SessionLifecycleState::Complete),
                    "dropped" => Some(SessionLifecycleState::Dropped),
                    _ => None,
                };
                if let Some(state) = parsed {
                    target.insert(trimmed_id.to_string(), Some(state));
                } else {
                    warnings.push(format!(
                        "unknown lifecycle state '{raw_state}' in state.db bucket '{BUCKET_SESSION_LIFECYCLE}' id '{raw_id}'"
                    ));
                }
            }
        }
    }
    Ok(())
}

fn read_session_labels_bucket(
    tx: &SettingsTx<'_>,
    target: &mut HashMap<String, Vec<String>>,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    for (raw_id, payload) in tx.list_bucket(BUCKET_SESSION_LABELS)? {
        let trimmed_id = raw_id.trim();
        if trimmed_id.is_empty() {
            continue;
        }
        let Some(rec) = parse_state_row::<SessionLabelsRecord>(
            warnings,
            BUCKET_SESSION_LABELS,
            &raw_id,
            &payload,
        ) else {
            continue;
        };
        let deduped = dedupe_trimmed_non_empty(&rec.label_ids);
        target.insert(trimmed_id.to_string(), deduped);
    }
    Ok(())
}

fn read_session_projects_bucket(
    tx: &SettingsTx<'_>,
    target: &mut HashMap<String, SessionProjectOverride>,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    for (raw_id, payload) in tx.list_bucket(BUCKET_SESSION_PROJECT)? {
        let trimmed_id = raw_id.trim();
        if trimmed_id.is_empty() {
            continue;
        }
        let Some(rec) = parse_state_row::<SessionProjectRecord>(
            warnings,
            BUCKET_SESSION_PROJECT,
            &raw_id,
            &payload,
        ) else {
            continue;
        };
        let ws_raw = rec.workspace_path.trim();
        if ws_raw.is_empty() {
            warnings.push(format!(
                "empty workspacePath in state.db bucket '{BUCKET_SESSION_PROJECT}' id '{raw_id}'"
            ));
            continue;
        }
        let workspace_path = clean_unix_path(ws_raw);
        let pn_trimmed = rec.project_name.trim();
        let project_name = if pn_trimmed.is_empty() {
            path_basename(&workspace_path)
        } else {
            pn_trimmed.to_string()
        };
        target.insert(
            trimmed_id.to_string(),
            SessionProjectOverride {
                workspace_path,
                project_name,
            },
        );
    }
    Ok(())
}

fn read_group_defs_bucket(
    tx: &SettingsTx<'_>,
    groups: &mut HashMap<String, SessionGroup>,
    group_created_at: &mut HashMap<String, i64>,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    for (raw_id, payload) in tx.list_bucket(BUCKET_SESSION_GROUP_DEF)? {
        let Some(rec) = parse_state_row::<SessionGroupDefRecord>(
            warnings,
            BUCKET_SESSION_GROUP_DEF,
            &raw_id,
            &payload,
        ) else {
            continue;
        };
        let gid = rec.id.trim().to_string();
        let project_id = rec.project_id.trim().to_string();
        let name = rec.name.trim().to_string();
        if gid.is_empty() || project_id.is_empty() || name.is_empty() {
            warnings.push(format!(
                "incomplete group definition in state.db bucket '{BUCKET_SESSION_GROUP_DEF}' id '{raw_id}'"
            ));
            continue;
        }
        if rec.created_at > 0 {
            group_created_at.insert(gid.clone(), rec.created_at);
        }
        groups.insert(
            gid.clone(),
            SessionGroup {
                id: gid,
                project_id,
                name,
            },
        );
    }
    Ok(())
}

fn read_session_groups_bucket(
    tx: &SettingsTx<'_>,
    target: &mut HashMap<String, Option<String>>,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    for (raw_id, payload) in tx.list_bucket(BUCKET_SESSION_GROUP)? {
        let trimmed_id = raw_id.trim();
        if trimmed_id.is_empty() {
            continue;
        }
        let Some(rec) = parse_state_row::<SessionGroupAssignRecord>(
            warnings,
            BUCKET_SESSION_GROUP,
            &raw_id,
            &payload,
        ) else {
            continue;
        };
        let normalized = rec
            .group_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        target.insert(trimmed_id.to_string(), normalized);
    }
    Ok(())
}

fn read_session_parents_bucket(
    tx: &SettingsTx<'_>,
    target: &mut HashMap<String, Option<String>>,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    for (raw_id, payload) in tx.list_bucket(BUCKET_SESSION_PARENT)? {
        let trimmed_id = raw_id.trim();
        if trimmed_id.is_empty() {
            continue;
        }
        let Some(rec) = parse_state_row::<SessionParentRecord>(
            warnings,
            BUCKET_SESSION_PARENT,
            &raw_id,
            &payload,
        ) else {
            continue;
        };
        let normalized = rec
            .parent_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != trimmed_id)
            .map(str::to_string);
        target.insert(trimmed_id.to_string(), normalized);
    }
    Ok(())
}

fn read_session_branch_origins_bucket(
    tx: &SettingsTx<'_>,
    target: &mut HashMap<String, SessionBranchOrigin>,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    for (raw_id, payload) in tx.list_bucket(BUCKET_SESSION_BRANCH)? {
        let trimmed_id = raw_id.trim();
        if trimmed_id.is_empty() {
            continue;
        }
        let Some(rec) = parse_state_row::<SessionBranchOriginOnlyRecord>(
            warnings,
            BUCKET_SESSION_BRANCH,
            &raw_id,
            &payload,
        ) else {
            continue;
        };
        let Some(mut origin) = rec.origin else {
            continue;
        };
        origin.source_session_id = origin.source_session_id.trim().to_string();
        origin.source_session_title = origin.source_session_title.trim().to_string();
        if origin.source_session_id.is_empty() {
            continue;
        }
        target.insert(trimmed_id.to_string(), origin);
    }
    Ok(())
}

fn read_session_worktrees_bucket(
    tx: &SettingsTx<'_>,
    target: &mut HashMap<String, SessionWorktreeInfo>,
    warnings: &mut Vec<String>,
) -> Result<(), CoreError> {
    for (raw_id, payload) in tx.list_bucket(BUCKET_SESSION_WORKTREE)? {
        let trimmed_id = raw_id.trim();
        if trimmed_id.is_empty() {
            continue;
        }
        let Some(mut wt) = parse_state_row::<SessionWorktreeInfo>(
            warnings,
            BUCKET_SESSION_WORKTREE,
            &raw_id,
            &payload,
        ) else {
            continue;
        };
        wt.repo_root = wt.repo_root.trim().to_string();
        wt.worktree_path = wt.worktree_path.trim().to_string();
        wt.worktree_branch = wt.worktree_branch.trim().to_string();
        wt.base_branch = wt.base_branch.trim().to_string();
        if wt.worktree_path.is_empty() || wt.worktree_branch.is_empty() {
            continue;
        }
        target.insert(trimmed_id.to_string(), wt);
    }
    Ok(())
}

fn parse_state_row<T: DeserializeOwned>(
    warnings: &mut Vec<String>,
    bucket: &str,
    id: &str,
    payload: &str,
) -> Option<T> {
    match serde_json::from_str::<T>(payload) {
        Ok(val) => Some(val),
        Err(err) => {
            warnings.push(format!(
                "corrupt JSON in state.db bucket '{bucket}' id '{id}': {err}"
            ));
            None
        }
    }
}

fn filter_and_dedupe_session_labels(
    label_ids: &mut Vec<String>,
    valid_label_ids: &HashSet<String>,
) {
    let mut seen = HashSet::with_capacity(label_ids.len());
    let mut filtered = Vec::with_capacity(label_ids.len());
    for raw_id in label_ids.iter() {
        let trimmed = raw_id.trim();
        if !trimmed.is_empty()
            && valid_label_ids.contains(trimmed)
            && seen.insert(trimmed.to_string())
        {
            filtered.push(trimmed.to_string());
        }
    }
    *label_ids = filtered;
}

fn validate_session_id(raw: &str) -> Result<&str, MetadataError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(MetadataError::InvalidInput {
            code: "invalid_session_id",
            message: "Session ID cannot be empty".to_string(),
        });
    }
    Ok(trimmed)
}

fn validate_label_name(raw: &str) -> Result<String, MetadataError> {
    if raw.contains('\0') {
        return Err(MetadataError::InvalidInput {
            code: "invalid_label",
            message: "Label name cannot contain NUL bytes".to_string(),
        });
    }
    let trimmed = raw.trim();
    let count = trimmed.chars().count();
    if count == 0 || count > MAX_LABEL_NAME_CHARS {
        return Err(MetadataError::InvalidInput {
            code: "invalid_label",
            message: format!("Label name must be 1..={MAX_LABEL_NAME_CHARS} characters"),
        });
    }
    Ok(trimmed.to_string())
}

fn validate_label_color(raw: &str) -> Result<String, MetadataError> {
    let clean = raw.trim().to_ascii_lowercase();
    if VALID_LABEL_COLORS.contains(&clean.as_str()) {
        Ok(clean)
    } else {
        Err(MetadataError::InvalidInput {
            code: "invalid_label",
            message: format!("Unsupported label color '{raw}'"),
        })
    }
}

fn has_label_name_conflict(
    effective: &HashMap<String, SessionLabel>,
    candidate_name: &str,
    ignore_id: Option<&str>,
) -> bool {
    let needle = candidate_name.to_lowercase();
    effective
        .iter()
        .any(|(id, lbl)| ignore_id != Some(id.as_str()) && lbl.name.trim().to_lowercase() == needle)
}

fn pick_least_used_color(effective: &HashMap<String, SessionLabel>) -> String {
    let mut counts = [0_usize; VALID_LABEL_COLORS.len()];
    for lbl in effective.values() {
        let color = lbl.color.trim().to_ascii_lowercase();
        if let Some(pos) = VALID_LABEL_COLORS.iter().position(|&c| c == color) {
            counts[pos] = counts[pos].saturating_add(1);
        }
    }

    let mut best_idx = 0_usize;
    let mut best_count = counts[0];
    for (idx, &count) in counts.iter().enumerate().skip(1) {
        if count < best_count {
            best_idx = idx;
            best_count = count;
        }
    }
    VALID_LABEL_COLORS[best_idx].to_string()
}

fn collect_occupied_label_ids(
    effective: &HashMap<String, SessionLabel>,
    overrides: &StateOverrides,
) -> HashSet<String> {
    let mut occupied: HashSet<String> = effective.keys().cloned().collect();
    occupied.extend(overrides.labels.keys().cloned());
    occupied.extend(overrides.deleted_labels.iter().cloned());
    occupied
}

fn validate_group_name(raw: &str) -> Result<String, MetadataError> {
    if raw.contains('\0') {
        return Err(MetadataError::InvalidInput {
            code: "invalid_group",
            message: "Group name cannot contain NUL bytes".to_string(),
        });
    }
    let trimmed = raw.trim();
    let count = trimmed.chars().count();
    if count == 0 || count > MAX_GROUP_NAME_CHARS {
        return Err(MetadataError::InvalidInput {
            code: "invalid_group",
            message: format!("Group name must be 1..={MAX_GROUP_NAME_CHARS} characters"),
        });
    }
    Ok(trimmed.to_string())
}

fn has_group_name_conflict(
    effective: &HashMap<String, SessionGroup>,
    project_id: &str,
    candidate_name: &str,
    ignore_id: Option<&str>,
) -> bool {
    let needle = candidate_name.to_lowercase();
    effective.iter().any(|(id, grp)| {
        ignore_id != Some(id.as_str())
            && grp.project_id.trim() == project_id.trim()
            && grp.name.trim().to_lowercase() == needle
    })
}

fn effective_session_project_name(sess: &Session) -> String {
    let pn = sess.project_name.trim();
    if !pn.is_empty() {
        pn.to_string()
    } else {
        workspace_basename(effective_session_project_path(sess))
    }
}

fn is_usable_workspace_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let clean = clean_unix_path(trimmed);
    if clean.is_empty() || clean == "." || clean == "/" || clean == "~" {
        return false;
    }
    clean.starts_with('/')
        || clean.starts_with("~/")
        || clean.as_bytes().get(1).is_some_and(|&b| b == b':')
}

fn next_group_id(occupied: &HashSet<String>) -> String {
    next_prefixed_id("grp_", &GROUP_ID_SEQ, occupied)
}

fn next_label_id(occupied: &HashSet<String>) -> String {
    next_prefixed_id("lbl_", &LABEL_ID_SEQ, occupied)
}

fn next_prefixed_id(prefix: &str, seq_counter: &AtomicU64, occupied: &HashSet<String>) -> String {
    for _ in 0..64 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let pid = u64::from(std::process::id());
        let seq = seq_counter.fetch_add(1, Ordering::Relaxed);
        let seed = nanos ^ pid.rotate_left(21) ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let hex48 = splitmix64(seed) & 0x0000_FFFF_FFFF_FFFF;
        let candidate = format!("{prefix}{hex48:012x}");
        if !occupied.contains(&candidate) {
            return candidate;
        }
    }

    let seq = seq_counter.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}{:012x}", splitmix64(seq) & 0x0000_FFFF_FFFF_FFFF)
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn resolve_target_project<'a>(
    projects: &'a [Project],
    project_id: Option<&str>,
    workspace_path: Option<&str>,
) -> Option<&'a Project> {
    if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) {
        return projects.iter().find(|proj| proj.id.trim() == pid);
    }

    let raw_ws = workspace_path.map(str::trim).filter(|s| !s.is_empty())?;
    if raw_ws.contains('\0') {
        return None;
    }
    let target_norm = normalize_project_path(raw_ws);
    if target_norm.is_empty() {
        return None;
    }

    projects.iter().find(|proj| {
        let p_norm = normalize_project_path(&proj.path);
        !p_norm.is_empty() && p_norm == target_norm
    })
}

pub(crate) fn normalize_project_path(raw: &str) -> String {
    let cleaned = clean_unix_path(raw);
    if cleaned.is_empty() {
        return String::new();
    }
    if cleaned == "/" {
        return "/".to_string();
    }
    cleaned.trim_end_matches('/').to_lowercase()
}

pub(crate) fn to_json_string<T: Serialize>(value: &T, bucket: &str) -> Result<String, CoreError> {
    serde_json::to_string(value)
        .map_err(|err| CoreError::Parse(format!("failed to serialize {bucket} payload: {err}")))
}

#[derive(Serialize)]
struct SessionTitleSetRecord<'a> {
    title: &'a str,
}

#[derive(Serialize)]
struct SessionTitleClearedRecord {
    cleared: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionTitleReadRecord {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    cleared: Option<bool>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionPinRecord {
    pinned_at: Option<i64>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionCompletedAtRecord {
    completed_at: Option<i64>,
    #[serde(default)]
    updated_at: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionLifecycleWriteRecord {
    state: Option<SessionLifecycleState>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionLifecycleReadRecord {
    state: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionLabelDefRecord {
    id: String,
    name: String,
    color: String,
    #[serde(default)]
    created_at: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionLabelsRecord {
    label_ids: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionProjectRecord {
    workspace_path: String,
    #[serde(default)]
    project_name: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HiddenProjectRecord {
    pub(crate) hidden: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DeletedAtRecord {
    pub(crate) deleted_at: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionGroupDefRecord {
    id: String,
    project_id: String,
    name: String,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    updated_at: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionGroupAssignRecord {
    pub(crate) group_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionParentRecord {
    parent_session_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionBranchOriginOnlyRecord {
    #[serde(default)]
    origin: Option<SessionBranchOrigin>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionBranchFullRecord {
    #[serde(default)]
    origin: Option<SessionBranchOrigin>,
    #[serde(default)]
    snapshot_messages: Vec<ChatMessage>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::SessionLifecycleState;
    use crate::settings_store::SettingsStore;
    use crate::workspace::{WorkspacePaths, load_workspace_snapshot_with_store};
    use rusqlite::Connection;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempEnv {
        home: PathBuf,
    }

    impl TempEnv {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-metadata-{}-{}-{}",
                std::process::id(),
                seq,
                label
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self { home: dir }
        }

        fn paths(&self) -> WorkspacePaths {
            WorkspacePaths::from_home(&self.home)
        }

        fn open_store(&self) -> SettingsStore {
            SettingsStore::open(self.home.join(".agent-desk").join("state.db")).unwrap()
        }

        fn create_dir(&self, rel: &str) -> PathBuf {
            let p = self.home.join(rel);
            std::fs::create_dir_all(&p).unwrap();
            p
        }
    }

    impl Drop for TempEnv {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    fn create_hub_db(path: &Path) -> Connection {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE kv_records (
                bucket TEXT NOT NULL,
                id TEXT NOT NULL,
                payload TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (bucket, id)
            );",
        )
        .unwrap();
        conn
    }

    fn insert_kv(conn: &Connection, bucket: &str, id: &str, payload: &str) {
        conn.execute(
            "INSERT INTO kv_records (bucket, id, payload, updated_at) VALUES (?1, ?2, ?3, '2026-12-09T11:30:00Z')",
            (bucket, id, payload),
        )
        .unwrap();
    }

    fn create_summaries_db(path: &Path) -> Connection {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT,
                workspace_uris TEXT,
                status TEXT,
                project_id TEXT,
                parent_conversation_id TEXT,
                nesting_depth INTEGER,
                not_fully_idle INTEGER,
                killed INTEGER,
                last_modified_time
            );",
        )
        .unwrap();
        conn
    }

    #[test]
    fn ensure_default_labels_seeded_inserts_four_defaults_once_and_skips_when_hub_has_labels() {
        // Case 1: Empty workspace seeds 4 default labels and marks setting/labels_seeded = "true".
        let env = TempEnv::new("seed-empty");
        let paths = env.paths();
        let store = env.open_store();

        assert!(ensure_default_labels_seeded(&store, &paths, 1_796_816_000_000).unwrap());
        assert_eq!(
            store.get_kv("setting", "labels_seeded").unwrap().as_deref(),
            Some("true")
        );

        let labels = list_effective_labels(&store, &paths).unwrap();
        let pairs: Vec<(&str, &str)> = labels
            .iter()
            .map(|l| (l.name.as_str(), l.color.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("Bug", "red"),
                ("Feature", "green"),
                ("Research", "purple"),
                ("Work", "blue"),
            ]
        );
        for lbl in &labels {
            assert!(lbl.id.starts_with("lbl_"));
            assert_eq!(lbl.id.len(), 16);
        }

        // Second call is a no-op, even if all seeded labels are later deleted.
        assert!(!ensure_default_labels_seeded(&store, &paths, 1_796_816_001_000).unwrap());
        for lbl in &labels {
            delete_label(&store, &paths, &lbl.id, 1_796_816_002_000).unwrap();
        }
        assert!(list_effective_labels(&store, &paths).unwrap().is_empty());
        assert!(!ensure_default_labels_seeded(&store, &paths, 1_796_816_003_000).unwrap());
        assert!(list_effective_labels(&store, &paths).unwrap().is_empty());

        // Case 2: hub.db already has labels -> skips seeding defaults but records labels_seeded = "true".
        let hub_env = TempEnv::new("seed-with-hub");
        let hub_paths = hub_env.paths();
        let hub_store = hub_env.open_store();
        {
            let conn = create_hub_db(&hub_paths.hub_db);
            insert_kv(
                &conn,
                "session_label_def",
                "lbl_hub_existing",
                r#"{"id":"lbl_hub_existing","name":"Ops","color":"amber"}"#,
            );
        }

        assert!(!ensure_default_labels_seeded(&hub_store, &hub_paths, 1_796_816_000_000).unwrap());
        assert_eq!(
            hub_store
                .get_kv("setting", "labels_seeded")
                .unwrap()
                .as_deref(),
            Some("true")
        );
        let hub_labels = list_effective_labels(&hub_store, &hub_paths).unwrap();
        assert_eq!(hub_labels.len(), 1);
        assert_eq!(hub_labels[0].id, "lbl_hub_existing");
        assert_eq!(hub_labels[0].name, "Ops");
    }

    #[test]
    fn label_crud_validates_duplicates_auto_picks_least_used_color_and_cascades_delete() {
        let env = TempEnv::new("label-crud");
        let paths = env.paths();
        let store = env.open_store();

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "session_label_def",
                "lbl_hub_1",
                r#"{"id":"lbl_hub_1","name":"Backend","color":"blue"}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-hub",
                r#"{"id":"s-hub","agentType":"opencode","workspacePath":"/ws/app","projectName":"app","title":"Hub Sess","updatedAt":1796815800}"#,
            );
            insert_kv(
                &conn,
                "session_labels",
                "s-hub",
                r#"{"labelIds":["lbl_hub_1"]}"#,
            );
        }

        // Validation errors: blank, >32 chars, NUL byte, invalid color.
        assert_eq!(
            create_label(&store, &paths, "   ", None, 1000)
                .unwrap_err()
                .code(),
            Some("invalid_label")
        );
        let too_long = "ă".repeat(MAX_LABEL_NAME_CHARS + 1);
        assert_eq!(
            create_label(&store, &paths, &too_long, Some("blue"), 1000)
                .unwrap_err()
                .code(),
            Some("invalid_label")
        );
        assert_eq!(
            create_label(&store, &paths, "Bad\0Name", Some("blue"), 1000)
                .unwrap_err()
                .code(),
            Some("invalid_label")
        );
        assert_eq!(
            create_label(&store, &paths, "Valid", Some("neon"), 1000)
                .unwrap_err()
                .code(),
            Some("invalid_label")
        );

        // Exactly 32 Unicode chars is accepted and auto-picks least-used color ("red", since "blue" is used by hub).
        let exact_32 = "ă".repeat(MAX_LABEL_NAME_CHARS);
        let created_32 = create_label(&store, &paths, &exact_32, None, 1000).unwrap();
        assert!(created_32.id.starts_with("lbl_"));
        assert_eq!(created_32.id.len(), 16);
        assert!(
            created_32.id[4..]
                .chars()
                .all(|c| matches!(c, '0'..='9' | 'a'..='f'))
        );
        assert_eq!(created_32.color, "red");

        // Next auto-picked color is "purple" (array order in VALID_LABEL_COLORS).
        let created_purple =
            create_label(&store, &paths, "  Frontend  ", Some("  "), 1001).unwrap();
        assert_eq!(created_purple.name, "Frontend");
        assert_eq!(created_purple.color, "purple");

        // Case-insensitive duplicate detection across both hub.db and state.db.
        assert_eq!(
            create_label(&store, &paths, "  backend ", Some("teal"), 1002)
                .unwrap_err()
                .code(),
            Some("duplicate_label")
        );
        assert_eq!(
            create_label(&store, &paths, "FRONTEND", Some("teal"), 1002)
                .unwrap_err()
                .code(),
            Some("duplicate_label")
        );

        // Update hub.db label in state.db; self-name case change allowed, colliding with another fails.
        let updated_hub =
            update_label(&store, &paths, "lbl_hub_1", "API Core", "teal", 1003).unwrap();
        assert_eq!(updated_hub.id, "lbl_hub_1");
        assert_eq!(updated_hub.name, "API Core");
        assert_eq!(updated_hub.color, "teal");
        assert_eq!(
            update_label(&store, &paths, "lbl_hub_1", "api core", "green", 1004)
                .unwrap()
                .name,
            "api core"
        );
        assert_eq!(
            update_label(&store, &paths, "lbl_hub_1", "frontend", "green", 1005)
                .unwrap_err()
                .code(),
            Some("duplicate_label")
        );
        assert_eq!(
            update_label(&store, &paths, "lbl_missing", "Nope", "blue", 1005)
                .unwrap_err()
                .code(),
            Some("label_not_found")
        );

        // Assign labels to two sessions in state.db, then delete both a state.db label and a hub.db label.
        set_session_labels(
            &store,
            &paths,
            "s-hub",
            &[created_purple.id.clone(), "lbl_hub_1".to_string()],
        )
        .unwrap();
        set_session_labels(
            &store,
            &paths,
            "s-only-one",
            std::slice::from_ref(&created_purple.id),
        )
        .unwrap();

        // Delete state.db label -> removed from session_labels (leaving [] on s-only-one) + tombstone saved.
        delete_label(&store, &paths, &created_purple.id, 1006).unwrap();
        assert!(
            store
                .get_kv("deleted_label", &created_purple.id)
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .get_kv("session_label_def", &created_purple.id)
                .unwrap()
                .is_none()
        );
        let s_only_one_raw = store
            .get_kv("session_labels", "s-only-one")
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&s_only_one_raw).unwrap(),
            serde_json::json!({ "labelIds": [] })
        );

        // Delete hub.db label -> tombstoned in deleted_label, removed from state.db session_labels & snapshot.
        delete_label(&store, &paths, "lbl_hub_1", 1007).unwrap();
        assert!(
            store
                .get_kv("deleted_label", "lbl_hub_1")
                .unwrap()
                .is_some()
        );
        assert_eq!(
            delete_label(&store, &paths, "lbl_hub_1", 1008)
                .unwrap_err()
                .code(),
            Some("label_not_found")
        );

        let snap =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        let effective_ids: Vec<&str> = snap.labels.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(effective_ids, vec![created_32.id.as_str()]);
        let s_hub = snap.sessions.iter().find(|s| s.id == "s-hub").unwrap();
        assert!(s_hub.label_ids.is_empty());
    }

    #[test]
    fn session_metadata_tombstones_override_hub_db_without_modifying_hub() {
        let env = TempEnv::new("session-tombstones");
        let paths = env.paths();
        let store = env.open_store();

        {
            let conn = create_hub_db(&paths.hub_db);
            for i in 1..=11 {
                insert_kv(
                    &conn,
                    "session_label_def",
                    &format!("lbl_{i}"),
                    &format!(r#"{{"id":"lbl_{i}","name":"Label {i}","color":"blue"}}"#),
                );
            }
            insert_kv(
                &conn,
                "session",
                "s-agy",
                r#"{"id":"s-agy","agentType":"antigravity","workspacePath":"/ws/app","projectName":"app","title":"Stale Hub","updatedAt":1796815000}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-blank-123456",
                r#"{"id":"s-blank-123456","agentType":"opencode","workspacePath":"/ws/app","projectName":"app","title":"","updatedAt":1796815800}"#,
            );
            insert_kv(
                &conn,
                "session_title",
                "s-agy",
                r#"{"title":"Hub Override Title"}"#,
            );
            insert_kv(
                &conn,
                "session_title",
                "s-blank-123456",
                r#"{"title":"Hub Blank Override"}"#,
            );
            insert_kv(&conn, "session_pin", "s-agy", r#"{"pinnedAt":1796815100}"#);
            insert_kv(
                &conn,
                "session_lifecycle",
                "s-agy",
                r#"{"state":"on_hold"}"#,
            );
            insert_kv(
                &conn,
                "session_labels",
                "s-agy",
                r#"{"labelIds":["lbl_1","lbl_2"]}"#,
            );
        }
        {
            let conn = create_summaries_db(&paths.antigravity_summaries_db);
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, 'p1', '', 0, 0, 0, ?5)",
                (
                    "s-agy",
                    "Original Summary Title",
                    r#"["file:///ws/app"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    1_796_815_900_000_i64,
                ),
            )
            .unwrap();
        }

        let hub_bytes_before = std::fs::read(&paths.hub_db).unwrap();
        let hub_mtime_before = std::fs::metadata(&paths.hub_db)
            .unwrap()
            .modified()
            .unwrap();

        // Blank session_id must be rejected across every session metadata API.
        assert_eq!(
            set_session_title(&store, "   ", "Hello")
                .unwrap_err()
                .code(),
            Some("invalid_session_id")
        );
        assert_eq!(
            set_session_pin(&store, "", true, None, 1000)
                .unwrap_err()
                .code(),
            Some("invalid_session_id")
        );
        assert_eq!(
            set_session_lifecycle(&store, "\t", "complete")
                .unwrap_err()
                .code(),
            Some("invalid_session_id")
        );
        assert_eq!(
            set_session_labels(&store, &paths, " ", &[])
                .unwrap_err()
                .code(),
            Some("invalid_session_id")
        );

        // Title validation + override + clear tombstone restoring original summary / Session #<short8>.
        let long_title = "a".repeat(MAX_SESSION_TITLE_CHARS + 1);
        assert!(set_session_title(&store, "s-agy", &long_title).is_err());
        assert!(set_session_title(&store, "s-agy", "bad\0title").is_err());

        let exact_200 = "ệ".repeat(MAX_SESSION_TITLE_CHARS);
        set_session_title(&store, "s-agy", &format!("  {exact_200}  ")).unwrap();
        let snap1 =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        assert_eq!(
            snap1
                .sessions
                .iter()
                .find(|s| s.id == "s-agy")
                .unwrap()
                .title,
            exact_200
        );

        set_session_title(&store, "s-agy", "   ").unwrap();
        set_session_title(&store, "s-blank-123456", "").unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &store.get_kv("session_title", "s-agy").unwrap().unwrap()
            )
            .unwrap(),
            serde_json::json!({ "cleared": true })
        );

        // Pin idempotency + unpin tombstone overriding hub.db.
        assert_eq!(
            set_session_pin(&store, "s-agy", true, Some(1_796_815_100_000), 2_000_000).unwrap(),
            Some(1_796_815_100_000)
        );
        assert_eq!(
            set_session_pin(&store, "s-agy", false, Some(1_796_815_100_000), 2_000_000).unwrap(),
            None
        );
        assert_eq!(
            set_session_pin(&store, "s-blank-123456", true, None, 1_796_816_111_000).unwrap(),
            Some(1_796_816_111_000)
        );

        // Lifecycle reset "" overrides hub.db OnHold back to None; invalid strings rejected.
        assert_eq!(
            set_session_lifecycle(&store, "s-agy", "unknown_state")
                .unwrap_err()
                .code(),
            Some("invalid_lifecycle")
        );
        assert_eq!(set_session_lifecycle(&store, "s-agy", "").unwrap(), None);
        assert_eq!(
            set_session_lifecycle(&store, "s-blank-123456", "complete").unwrap(),
            Some(SessionLifecycleState::Complete)
        );

        // Labels: dedupe, max 10, unknown ID error, and [] masking hub.db labels.
        let eleven: Vec<String> = (1..=11).map(|i| format!("lbl_{i}")).collect();
        assert_eq!(
            set_session_labels(&store, &paths, "s-agy", &eleven)
                .unwrap_err()
                .code(),
            Some("too_many_labels")
        );
        assert_eq!(
            set_session_labels(&store, &paths, "s-agy", &["lbl_unknown".to_string()])
                .unwrap_err()
                .code(),
            Some("unknown_label")
        );
        let deduped = set_session_labels(
            &store,
            &paths,
            "s-blank-123456",
            &[
                " lbl_3 ".to_string(),
                "lbl_1".to_string(),
                "lbl_3".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(deduped, vec!["lbl_3", "lbl_1"]);
        assert_eq!(
            set_session_labels(&store, &paths, "s-agy", &[]).unwrap(),
            Vec::<String>::new()
        );

        let snap2 =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        let s_agy = snap2.sessions.iter().find(|s| s.id == "s-agy").unwrap();
        assert_eq!(s_agy.title, "Original Summary Title");
        assert_eq!(s_agy.pinned_at_ms, None);
        assert_eq!(s_agy.lifecycle_state, None);
        assert!(s_agy.label_ids.is_empty());

        let s_blank = snap2
            .sessions
            .iter()
            .find(|s| s.id == "s-blank-123456")
            .unwrap();
        assert_eq!(s_blank.title, "Session #s-blank-");
        assert_eq!(s_blank.pinned_at_ms, Some(1_796_816_111_000));
        assert_eq!(
            s_blank.lifecycle_state,
            Some(SessionLifecycleState::Complete)
        );
        assert_eq!(s_blank.label_ids, vec!["lbl_3", "lbl_1"]);

        // hub.db remained completely untouched on disk.
        assert_eq!(std::fs::read(&paths.hub_db).unwrap(), hub_bytes_before);
        assert_eq!(
            std::fs::metadata(&paths.hub_db)
                .unwrap()
                .modified()
                .unwrap(),
            hub_mtime_before
        );
    }

    #[test]
    fn set_session_project_and_delete_enforce_guards_and_tombstones() {
        let env = TempEnv::new("project-and-delete");
        let paths = env.paths();
        let store = env.open_store();

        let dir_old = env.create_dir("repos/old-proj");
        let dir_new = env.create_dir("repos/New-Proj");
        let missing_dir = env.home.join("repos/does-not-exist");

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "project",
                "p-old",
                &format!(
                    r#"{{"id":"p-old","name":"OldProj","path":"{}","nodeId":"n1","source":"local"}}"#,
                    dir_old.display()
                ),
            );
            insert_kv(
                &conn,
                "project",
                "p-new",
                &format!(
                    r#"{{"id":"p-new","name":"NewProj","path":"{}","nodeId":"n1","source":"local"}}"#,
                    dir_new.display()
                ),
            );
            insert_kv(
                &conn,
                "project",
                "p-missing",
                &format!(
                    r#"{{"id":"p-missing","name":"MissingProj","path":"{}","nodeId":"n1","source":"local"}}"#,
                    missing_dir.display()
                ),
            );
            insert_kv(
                &conn,
                "session_group_def",
                "grp-1",
                r#"{"id":"grp-1","projectId":"p-old","name":"Sprint"}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-parent",
                &format!(
                    r#"{{"id":"s-parent","agentType":"opencode","workspacePath":"{}","projectName":"OldProj","title":"Parent","updatedAt":1796815800}}"#,
                    dir_old.display()
                ),
            );
            insert_kv(&conn, "session_group", "s-parent", r#"{"groupId":"grp-1"}"#);
            insert_kv(
                &conn,
                "session",
                "s-child",
                &format!(
                    r#"{{"id":"s-child","agentType":"opencode","workspacePath":"{}","projectName":"OldProj","title":"Child","updatedAt":1796815700}}"#,
                    dir_old.display()
                ),
            );
            insert_kv(
                &conn,
                "session_parent",
                "s-child",
                r#"{"parentSessionId":"s-parent"}"#,
            );
        }

        let snap =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        assert_eq!(
            snap.sessions
                .iter()
                .find(|s| s.id == "s-parent")
                .unwrap()
                .group_id,
            "grp-1"
        );

        // Guards on set_session_project.
        assert_eq!(
            set_session_project(&store, &snap, " ", Some("p-new"), None, false, false)
                .unwrap_err()
                .code(),
            Some("invalid_session_id")
        );
        assert_eq!(
            set_session_project(&store, &snap, "s-parent", Some("p-new"), None, true, false)
                .unwrap_err()
                .code(),
            Some("session_active")
        );
        assert_eq!(
            set_session_project(&store, &snap, "s-parent", Some("p-new"), None, false, true)
                .unwrap_err()
                .code(),
            Some("session_has_queue")
        );
        assert_eq!(
            set_session_project(
                &store,
                &snap,
                "s-parent",
                Some("p-missing"),
                None,
                false,
                false
            )
            .unwrap_err()
            .code(),
            Some("invalid_project")
        );
        assert_eq!(
            set_session_project(
                &store,
                &snap,
                "s-parent",
                None,
                Some("/not/in/snapshot"),
                false,
                false
            )
            .unwrap_err()
            .code(),
            Some("invalid_project")
        );

        // Match workspace_path case-insensitively with trailing slash, then merge clears group_id.
        let lower_with_slash = format!("{}/", dir_new.display().to_string().to_lowercase());
        let moved = set_session_project(
            &store,
            &snap,
            "s-parent",
            None,
            Some(&lower_with_slash),
            false,
            false,
        )
        .unwrap();
        assert_eq!(moved.workspace_path, dir_new.display().to_string());
        assert_eq!(moved.project_name, "NewProj");

        let snap_moved =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        let moved_parent = snap_moved
            .sessions
            .iter()
            .find(|s| s.id == "s-parent")
            .unwrap();
        assert_eq!(moved_parent.workspace_path, dir_new.display().to_string());
        assert_eq!(moved_parent.project_name, "NewProj");
        assert!(moved_parent.group_id.is_empty());

        // Populate all 5 session override buckets for s-parent, verify delete_session guards and atomic cleanup.
        let lbl = create_label(&store, &paths, "Cleanup", Some("blue"), 1000).unwrap();
        set_session_title(&store, "s-parent", "Temp Title").unwrap();
        set_session_pin(&store, "s-parent", true, None, 1000).unwrap();
        set_session_lifecycle(&store, "s-parent", "on_hold").unwrap();
        set_session_labels(&store, &paths, "s-parent", &[lbl.id]).unwrap();

        assert_eq!(
            delete_session(&store, " ", false, 2000).unwrap_err().code(),
            Some("invalid_session_id")
        );
        assert_eq!(
            delete_session(&store, "s-parent", true, 2000)
                .unwrap_err()
                .code(),
            Some("session_active")
        );

        delete_session(&store, "s-parent", false, 2_000_000).unwrap();
        for bucket in [
            "session_title",
            "session_pin",
            "session_lifecycle",
            "session_labels",
            "session_project",
        ] {
            assert_eq!(
                store.get_kv(bucket, "s-parent").unwrap(),
                None,
                "bucket {bucket} must be cleared on delete_session"
            );
        }
        assert!(
            store
                .get_kv("deleted_session", "s-parent")
                .unwrap()
                .is_some()
        );

        let snap_after_del =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        assert!(snap_after_del.sessions.iter().all(|s| s.id != "s-parent"));
        let child = snap_after_del
            .sessions
            .iter()
            .find(|s| s.id == "s-child")
            .unwrap();
        assert!(child.parent_session_id.is_empty());

        // Matching by project_id works on set_session_project too.
        let moved_child = set_session_project(
            &store,
            &snap_after_del,
            "s-child",
            Some("p-new"),
            None,
            false,
            false,
        )
        .unwrap();
        assert_eq!(moved_child.workspace_path, dir_new.display().to_string());
        assert_eq!(moved_child.project_name, "NewProj");
    }

    #[test]
    fn apply_state_overrides_to_session_and_raw_hub_base_title_work_directly() {
        let env = TempEnv::new("direct-overlay");
        let paths = env.paths();
        let store = env.open_store();

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "session",
                "s-raw",
                r#"{"id":"s-raw","agentType":"opencode","workspacePath":"/ws/old","projectName":"Old","title":"Raw Hub Session Title","updatedAt":1796815800}"#,
            );
            insert_kv(
                &conn,
                "session_title",
                "s-raw",
                r#"{"title":"Hub Renamed Title"}"#,
            );
        }

        // Clearing title on a non-Antigravity hub session restores raw hub session title, not hub session_title override.
        set_session_title(&store, "s-raw", "").unwrap();
        let snap =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        assert_eq!(
            snap.sessions
                .iter()
                .find(|s| s.id == "s-raw")
                .unwrap()
                .title,
            "Raw Hub Session Title"
        );

        // Direct synthetic session overlay application & deletion helper check.
        let mut overrides = StateOverrides::default();
        overrides.deleted_sessions.insert("s-deleted".to_string());
        overrides
            .session_titles
            .insert("s-synth".to_string(), TitleOverride::Cleared);
        overrides
            .session_pins
            .insert("s-synth".to_string(), Some(999_000));
        overrides
            .session_lifecycles
            .insert("s-synth".to_string(), None);
        overrides.session_labels.insert(
            "s-synth".to_string(),
            vec![
                "lbl_valid".to_string(),
                "lbl_gone".to_string(),
                "lbl_valid".to_string(),
            ],
        );
        overrides.session_projects.insert(
            "s-synth".to_string(),
            SessionProjectOverride {
                workspace_path: "/ws/moved".to_string(),
                project_name: "Moved".to_string(),
            },
        );

        assert!(is_deleted_in_state_overrides(&overrides, " s-deleted "));
        assert!(!is_deleted_in_state_overrides(&overrides, "s-synth"));
        assert!(!is_deleted_in_state_overrides(&overrides, "   "));

        let mut synth = Session {
            id: "s-synth".to_string(),
            title: "Temporary".to_string(),
            group_id: "grp-stale".to_string(),
            lifecycle_state: Some(SessionLifecycleState::OnHold),
            parent_session_id: "s-deleted".to_string(),
            ..Session::default()
        };
        let valid_labels: HashSet<String> = ["lbl_valid".to_string()].into_iter().collect();
        apply_state_overrides_to_session(&mut synth, "Base Synthetic", &overrides, &valid_labels);

        assert_eq!(synth.title, "Base Synthetic");
        assert_eq!(synth.pinned_at_ms, Some(999_000));
        assert_eq!(synth.lifecycle_state, None);
        assert_eq!(synth.workspace_path, "/ws/moved");
        assert_eq!(synth.project_name, "Moved");
        assert!(synth.group_id.is_empty());
        assert_eq!(synth.label_ids, vec!["lbl_valid"]);
        assert!(synth.parent_session_id.is_empty());
    }

    #[test]
    fn set_session_pin_clamps_non_positive_timestamp_to_one() {
        let env = TempEnv::new("pin-clamp");
        let store = env.open_store();

        assert_eq!(
            set_session_pin(&store, "s-zero", true, None, 0).unwrap(),
            Some(1)
        );
        assert_eq!(
            set_session_pin(&store, "s-neg", true, None, -500).unwrap(),
            Some(1)
        );
        let (overrides, warnings) = read_state_overrides(&store).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(overrides.session_pins.get("s-zero"), Some(&Some(1)));
        assert_eq!(overrides.session_pins.get("s-neg"), Some(&Some(1)));
    }

    #[test]
    fn set_session_completed_at_persists_clears_respects_newer_hub_and_cleans_up_on_delete() {
        let env = TempEnv::new("session-completed-at");
        let store = env.open_store();

        assert_eq!(
            set_session_completed_at(&store, "s-1", Some(5_000), 5_000).unwrap(),
            Some(5_000)
        );
        let (overrides, warnings) = read_state_overrides(&store).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(
            overrides.session_completed_at.get("s-1"),
            Some(&SessionCompletedAtOverride {
                completed_at_ms: Some(5_000),
                updated_at_ms: 5_000,
            })
        );

        let valid_labels = HashSet::new();
        let mut stale_running = Session {
            id: "s-1".to_string(),
            status: SessionStatus::Running,
            activity: "Working...".to_string(),
            updated_at_ms: 4_900,
            ..Session::default()
        };
        apply_state_overrides_to_session(&mut stale_running, "Base", &overrides, &valid_labels);
        assert_eq!(stale_running.last_completed_at_ms, Some(5_000));
        assert_eq!(stale_running.status, SessionStatus::Idle);
        assert!(stale_running.activity.is_empty());

        // Newer hub.db completion wins over an older state.db completion.
        let mut newer_hub = Session {
            id: "s-1".to_string(),
            status: SessionStatus::Idle,
            last_completed_at_ms: Some(6_000),
            updated_at_ms: 5_500,
            ..Session::default()
        };
        apply_state_overrides_to_session(&mut newer_hub, "Base", &overrides, &valid_labels);
        assert_eq!(newer_hub.last_completed_at_ms, Some(6_000));

        // Clearing completion removes older hub.db completion but preserves a newer hub.db completion.
        assert_eq!(
            set_session_completed_at(&store, "s-1", None, 5_500).unwrap(),
            None
        );
        let (cleared_overrides, warnings) = read_state_overrides(&store).unwrap();
        assert!(warnings.is_empty());

        let mut older_hub = Session {
            id: "s-1".to_string(),
            status: SessionStatus::Running,
            last_completed_at_ms: Some(5_000),
            updated_at_ms: 5_400,
            ..Session::default()
        };
        apply_state_overrides_to_session(&mut older_hub, "Base", &cleared_overrides, &valid_labels);
        assert_eq!(older_hub.last_completed_at_ms, None);
        assert_eq!(older_hub.status, SessionStatus::Running);

        let mut newer_hub_after_clear = Session {
            id: "s-1".to_string(),
            status: SessionStatus::Idle,
            last_completed_at_ms: Some(6_000),
            updated_at_ms: 5_800,
            ..Session::default()
        };
        apply_state_overrides_to_session(
            &mut newer_hub_after_clear,
            "Base",
            &cleared_overrides,
            &valid_labels,
        );
        assert_eq!(newer_hub_after_clear.last_completed_at_ms, Some(6_000));

        // Deleting the session cleans up its session_completed_at record.
        delete_session(&store, "s-1", false, 7_000).unwrap();
        let (after_delete, _) = read_state_overrides(&store).unwrap();
        assert!(!after_delete.session_completed_at.contains_key("s-1"));
    }

    #[test]
    fn group_crud_validates_bounds_duplicates_project_mismatch_and_shadows_hub_db() {
        let env = TempEnv::new("group-crud");
        let paths = env.paths();
        let store = env.open_store();

        let dir_alpha = env.create_dir("repos/alpha");
        let dir_beta = env.create_dir("repos/beta");
        let dir_inferred = env.create_dir("repos/inferred-proj");

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "project",
                "p-alpha",
                &format!(
                    r#"{{"id":"p-alpha","name":"Alpha","path":"{}","nodeId":"n1","source":"local"}}"#,
                    dir_alpha.display()
                ),
            );
            insert_kv(
                &conn,
                "project",
                "p-beta",
                &format!(
                    r#"{{"id":"p-beta","name":"Beta","path":"{}","nodeId":"n1","source":"local"}}"#,
                    dir_beta.display()
                ),
            );
            insert_kv(
                &conn,
                "session_group_def",
                "grp_hub_1",
                r#"{"id":"grp_hub_1","projectId":"p-alpha","name":"Hub Sprint"}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-alpha-1",
                &format!(
                    r#"{{"id":"s-alpha-1","agentType":"opencode","workspacePath":"{}","projectName":"Alpha","title":"Alpha 1","updatedAt":1796815800}}"#,
                    dir_alpha.display()
                ),
            );
            insert_kv(
                &conn,
                "session",
                "s-alpha-2",
                &format!(
                    r#"{{"id":"s-alpha-2","agentType":"opencode","workspacePath":"{}","projectName":"Alpha","title":"Alpha 2","updatedAt":1796815750}}"#,
                    dir_alpha.display()
                ),
            );
            insert_kv(
                &conn,
                "session",
                "s-alpha-child",
                &format!(
                    r#"{{"id":"s-alpha-child","agentType":"opencode","workspacePath":"{}","projectName":"Alpha","title":"Alpha Child","updatedAt":1796815700}}"#,
                    dir_alpha.display()
                ),
            );
            insert_kv(
                &conn,
                "session_parent",
                "s-alpha-child",
                r#"{"parentSessionId":"s-alpha-1"}"#,
            );
            insert_kv(
                &conn,
                "session_group",
                "s-alpha-1",
                r#"{"groupId":"grp_hub_1"}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-beta-1",
                &format!(
                    r#"{{"id":"s-beta-1","agentType":"opencode","workspacePath":"{}","projectName":"Beta","title":"Beta 1","updatedAt":1796815600}}"#,
                    dir_beta.display()
                ),
            );
            insert_kv(
                &conn,
                "session",
                "s-inferred-1",
                &format!(
                    r#"{{"id":"s-inferred-1","agentType":"opencode","workspacePath":"{}","projectName":"InferredProj","title":"Inferred 1","updatedAt":1796815500}}"#,
                    dir_inferred.display()
                ),
            );
        }

        let hub_bytes_before = std::fs::read(&paths.hub_db).unwrap();
        let hub_mtime_before = std::fs::metadata(&paths.hub_db)
            .unwrap()
            .modified()
            .unwrap();

        let snap =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();

        // Bounds & validation checks.
        assert_eq!(
            create_group(&store, &snap, "p-alpha", "   ", &[], 1000)
                .unwrap_err()
                .code(),
            Some("invalid_group")
        );
        let too_long = "ă".repeat(MAX_GROUP_NAME_CHARS + 1);
        assert_eq!(
            create_group(&store, &snap, "p-alpha", &too_long, &[], 1000)
                .unwrap_err()
                .code(),
            Some("invalid_group")
        );
        assert_eq!(
            create_group(&store, &snap, "p-alpha", "Bad\0Group", &[], 1000)
                .unwrap_err()
                .code(),
            Some("invalid_group")
        );
        assert_eq!(
            create_group(&store, &snap, "p-missing", "Backend", &[], 1000)
                .unwrap_err()
                .code(),
            Some("project_not_found")
        );
        assert_eq!(
            create_group(&store, &snap, "p-alpha", "hub sprint", &[], 1000)
                .unwrap_err()
                .code(),
            Some("duplicate_group")
        );
        assert_eq!(
            create_group(
                &store,
                &snap,
                "p-alpha",
                "Mismatch",
                &["s-beta-1".to_string()],
                1000
            )
            .unwrap_err()
            .code(),
            Some("session_project_mismatch")
        );
        assert_eq!(
            create_group(
                &store,
                &snap,
                "p-alpha",
                "MissingSess",
                &["s-nonexistent".to_string()],
                1000
            )
            .unwrap_err()
            .code(),
            Some("session_not_found")
        );

        // Exactly 48 Unicode chars succeeds; ID format is grp_<12hex>.
        let exact_48 = "ă".repeat(MAX_GROUP_NAME_CHARS);
        let created_alpha = create_group(
            &store,
            &snap,
            "p-alpha",
            &format!("  {exact_48}  "),
            &["s-alpha-child".to_string()],
            1001,
        )
        .unwrap();
        assert!(created_alpha.id.starts_with("grp_"));
        assert_eq!(created_alpha.id.len(), 16);
        assert!(
            created_alpha.id[4..]
                .chars()
                .all(|c| matches!(c, '0'..='9' | 'a'..='f'))
        );
        assert_eq!(created_alpha.name, exact_48);
        assert_eq!(created_alpha.project_id, "p-alpha");

        // Passing child session resolved to root s-alpha-1.
        let snap_after_create =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        assert_eq!(
            snap_after_create
                .sessions
                .iter()
                .find(|s| s.id == "s-alpha-1")
                .unwrap()
                .group_id,
            created_alpha.id
        );
        assert!(
            snap_after_create
                .sessions
                .iter()
                .find(|s| s.id == "s-alpha-child")
                .unwrap()
                .group_id
                .is_empty()
        );

        // Same name allowed in different project & on inferred:* project.
        let created_beta =
            create_group(&store, &snap_after_create, "p-beta", &exact_48, &[], 1002).unwrap();
        assert_eq!(created_beta.project_id, "p-beta");
        let created_inferred = create_group(
            &store,
            &snap_after_create,
            "inferred:inferredproj",
            "Hub Sprint",
            &["s-inferred-1".to_string()],
            1003,
        )
        .unwrap();
        assert_eq!(created_inferred.project_id, "inferred:inferredproj");

        // Duplicate name detected across sequential calls without reloading snapshot.
        assert_eq!(
            create_group(&store, &snap_after_create, "p-beta", &exact_48, &[], 1004)
                .unwrap_err()
                .code(),
            Some("duplicate_group")
        );

        // set_group_sessions replaces members and rejects mismatch; set_session_group resolves child -> root.
        let snap2 =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        assert_eq!(
            set_group_sessions(
                &store,
                &snap2,
                &created_alpha.id,
                &["s-beta-1".to_string()],
                1005
            )
            .unwrap_err()
            .code(),
            Some("session_project_mismatch")
        );
        set_group_sessions(
            &store,
            &snap2,
            &created_alpha.id,
            &["s-alpha-2".to_string()],
            1006,
        )
        .unwrap();
        let snap3 =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        assert!(
            snap3
                .sessions
                .iter()
                .find(|s| s.id == "s-alpha-1")
                .unwrap()
                .group_id
                .is_empty()
        );
        assert_eq!(
            snap3
                .sessions
                .iter()
                .find(|s| s.id == "s-alpha-2")
                .unwrap()
                .group_id,
            created_alpha.id
        );

        let updated_root =
            set_session_group(&store, &snap3, "s-alpha-child", Some("grp_hub_1"), 1007).unwrap();
        assert_eq!(updated_root, "s-alpha-1");
        assert_eq!(
            set_session_group(&store, &snap3, "s-beta-1", Some("grp_hub_1"), 1008)
                .unwrap_err()
                .code(),
            Some("session_project_mismatch")
        );

        // Rename & delete a hub.db group via state.db override/tombstone.
        let snap4 =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        let renamed_hub = rename_group(&store, &snap4, "grp_hub_1", "Hub Renamed", 1009).unwrap();
        assert_eq!(renamed_hub.id, "grp_hub_1");
        assert_eq!(renamed_hub.name, "Hub Renamed");
        assert_eq!(
            rename_group(&store, &snap4, "grp_hub_1", &exact_48, 1010)
                .unwrap_err()
                .code(),
            Some("duplicate_group")
        );

        let snap5 =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        delete_group(&store, &snap5, "grp_hub_1", 1011).unwrap();
        assert_eq!(
            delete_group(&store, &snap5, "grp_hub_1", 1012)
                .unwrap_err()
                .code(),
            Some("group_not_found")
        );
        assert!(
            store
                .get_kv("deleted_group", "grp_hub_1")
                .unwrap()
                .is_some()
        );
        let cleared_payload = store.get_kv("session_group", "s-alpha-1").unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&cleared_payload).unwrap(),
            serde_json::json!({ "groupId": null })
        );

        // set_session_project writes session_group = null tombstone clearing hub.db group.
        set_session_project(
            &store,
            &snap5,
            "s-alpha-2",
            Some("p-beta"),
            None,
            false,
            false,
        )
        .unwrap();
        let moved_group_payload = store.get_kv("session_group", "s-alpha-2").unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&moved_group_payload).unwrap(),
            serde_json::json!({ "groupId": null })
        );

        let snap_final =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        assert!(snap_final.groups.iter().all(|g| g.id != "grp_hub_1"));
        assert!(
            snap_final
                .sessions
                .iter()
                .find(|s| s.id == "s-alpha-1")
                .unwrap()
                .group_id
                .is_empty()
        );
        assert!(
            snap_final
                .sessions
                .iter()
                .find(|s| s.id == "s-alpha-2")
                .unwrap()
                .group_id
                .is_empty()
        );

        // hub.db remained completely untouched on disk.
        assert_eq!(std::fs::read(&paths.hub_db).unwrap(), hub_bytes_before);
        assert_eq!(
            std::fs::metadata(&paths.hub_db)
                .unwrap()
                .modified()
                .unwrap(),
            hub_mtime_before
        );
    }

    #[test]
    fn session_parent_enforces_one_level_invariant_clears_group_and_detaches_on_parent_delete() {
        let env = TempEnv::new("parent-branch");
        let paths = env.paths();
        let store = env.open_store();
        let dir_alpha = env.create_dir("repos/alpha");

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "project",
                "p-alpha",
                &format!(
                    r#"{{"id":"p-alpha","name":"Alpha","path":"{}","nodeId":"n1","source":"local"}}"#,
                    dir_alpha.display()
                ),
            );
            insert_kv(
                &conn,
                "session_group_def",
                "grp_1",
                r#"{"id":"grp_1","projectId":"p-alpha","name":"Core"}"#,
            );
            for (id, title) in [
                ("s-root", "Root"),
                ("s-hub-child", "Hub Child"),
                ("s-free", "Free"),
                ("s-free-2", "Free 2"),
            ] {
                insert_kv(
                    &conn,
                    "session",
                    id,
                    &format!(
                        r#"{{"id":"{id}","agentType":"opencode","workspacePath":"{}","projectName":"Alpha","title":"{title}","updatedAt":1796815800}}"#,
                        dir_alpha.display()
                    ),
                );
            }
            insert_kv(
                &conn,
                "session_parent",
                "s-hub-child",
                r#"{"parentSessionId":"s-root"}"#,
            );
            insert_kv(&conn, "session_group", "s-free", r#"{"groupId":"grp_1"}"#);
        }

        let hub_bytes_before = std::fs::read(&paths.hub_db).unwrap();
        let snap =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();

        // Missing IDs -> session_not_found.
        assert_eq!(
            set_session_parent(&store, &snap, "", Some("s-root"), 1000)
                .unwrap_err()
                .code(),
            Some("session_not_found")
        );
        assert_eq!(
            set_session_parent(&store, &snap, "s-missing", Some("s-root"), 1000)
                .unwrap_err()
                .code(),
            Some("session_not_found")
        );
        assert_eq!(
            set_session_parent(&store, &snap, "s-free", Some("s-missing"), 1000)
                .unwrap_err()
                .code(),
            Some("session_not_found")
        );

        // 1-level invariant rejections -> invalid_session_parent.
        assert_eq!(
            set_session_parent(&store, &snap, "s-free", Some("s-free"), 1000)
                .unwrap_err()
                .code(),
            Some("invalid_session_parent")
        );
        // Target parent is already a child (s-hub-child -> s-root).
        assert_eq!(
            set_session_parent(&store, &snap, "s-free", Some("s-hub-child"), 1000)
                .unwrap_err()
                .code(),
            Some("invalid_session_parent")
        );
        // Child already has children (s-root has s-hub-child).
        assert_eq!(
            set_session_parent(&store, &snap, "s-root", Some("s-free"), 1000)
                .unwrap_err()
                .code(),
            Some("invalid_session_parent")
        );

        // Attach s-free under s-root -> sets session_parent = Some(s-root) and clears session_group = null.
        set_session_parent(&store, &snap, "s-free", Some("s-root"), 1001).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &store.get_kv("session_parent", "s-free").unwrap().unwrap()
            )
            .unwrap(),
            serde_json::json!({ "parentSessionId": "s-root" })
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &store.get_kv("session_group", "s-free").unwrap().unwrap()
            )
            .unwrap(),
            serde_json::json!({ "groupId": null })
        );

        // Sequential attach onto newly attached s-free rejected without reloading snapshot.
        assert_eq!(
            set_session_parent(&store, &snap, "s-free-2", Some("s-free"), 1002)
                .unwrap_err()
                .code(),
            Some("invalid_session_parent")
        );

        // Detach hub.db parent via None / "".
        set_session_parent(&store, &snap, "s-hub-child", Some(""), 1003).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &store
                    .get_kv("session_parent", "s-hub-child")
                    .unwrap()
                    .unwrap()
            )
            .unwrap(),
            serde_json::json!({ "parentSessionId": null })
        );

        let snap_after_parent =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        let s_free = snap_after_parent
            .sessions
            .iter()
            .find(|s| s.id == "s-free")
            .unwrap();
        assert_eq!(s_free.parent_session_id, "s-root");
        assert!(s_free.group_id.is_empty());
        let s_hub_child = snap_after_parent
            .sessions
            .iter()
            .find(|s| s.id == "s-hub-child")
            .unwrap();
        assert!(s_hub_child.parent_session_id.is_empty());

        // Raw link helpers and save_session_branch_and_parent atomic write + lazy load.
        link_new_session_group_raw(&store, "s-new-grp", "grp_1", 1004).unwrap();
        link_new_session_parent_raw(&store, "s-new-sub", "s-root", 1005).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &store.get_kv("session_group", "s-new-sub").unwrap().unwrap()
            )
            .unwrap(),
            serde_json::json!({ "groupId": null })
        );

        let origin = crate::models::SessionBranchOrigin {
            source_session_id: "s-free".to_string(),
            source_session_title: "Free".to_string(),
            source_step_index: 2,
            snapshot_count: 99,
            created_at_ms: 0,
        };
        let raw_msgs = vec![
            crate::models::ChatMessage {
                id: "m1".to_string(),
                session_id: "s-free".to_string(),
                step_index: 1,
                role: "user".to_string(),
                content: "branch q".to_string(),
                ..Default::default()
            },
            crate::models::ChatMessage {
                id: "m2".to_string(),
                session_id: "s-free".to_string(),
                step_index: 2,
                role: "assistant".to_string(),
                content: "branch a".to_string(),
                ..Default::default()
            },
        ];
        save_session_branch_and_parent(
            &store,
            "s-branched",
            "s-root",
            origin,
            &raw_msgs,
            1_796_816_500_000,
        )
        .unwrap();

        let loaded_snaps = load_state_branch_snapshots(&store, "s-branched")
            .unwrap()
            .expect("branch snapshots present");
        assert_eq!(loaded_snaps.len(), 2);
        assert_eq!(loaded_snaps[0].id, "s-branched:branch:0");
        assert_eq!(loaded_snaps[0].step_index, -2);
        assert!(loaded_snaps[0].is_branch_context);
        assert_eq!(loaded_snaps[1].id, "s-branched:branch:1");
        assert_eq!(loaded_snaps[1].step_index, -1);
        assert!(loaded_snaps[1].is_branch_context);

        let (overrides, warnings) = read_state_overrides(&store).unwrap();
        assert!(warnings.is_empty());
        let saved_origin = overrides
            .session_branch_origins
            .get("s-branched")
            .expect("origin loaded");
        assert_eq!(saved_origin.snapshot_count, 2);
        assert_eq!(saved_origin.created_at_ms, 1_796_816_500_000);

        // delete_session removes session_group, session_parent, session_branch; deleting parent detaches child.
        delete_session(&store, "s-branched", false, 1006).unwrap();
        assert_eq!(store.get_kv("session_group", "s-branched").unwrap(), None);
        assert_eq!(store.get_kv("session_parent", "s-branched").unwrap(), None);
        assert_eq!(store.get_kv("session_branch", "s-branched").unwrap(), None);
        assert_eq!(
            load_state_branch_snapshots(&store, "s-branched").unwrap(),
            None
        );

        delete_session(&store, "s-root", false, 1007).unwrap();
        let snap_after_parent_del =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        let detached_free = snap_after_parent_del
            .sessions
            .iter()
            .find(|s| s.id == "s-free")
            .unwrap();
        assert!(detached_free.parent_session_id.is_empty());

        assert_eq!(std::fs::read(&paths.hub_db).unwrap(), hub_bytes_before);
    }

    #[test]
    fn update_group_and_sessions_is_atomic_and_clears_stale_child_keys_cleanly() {
        let env = TempEnv::new("update-group-atomic");
        let paths = env.paths();
        let store = env.open_store();
        let dir_alpha = env.create_dir("repos/alpha");
        let dir_beta = env.create_dir("repos/beta");

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "project",
                "p-alpha",
                &format!(
                    r#"{{"id":"p-alpha","name":"Alpha","path":"{}","nodeId":"n1","source":"local"}}"#,
                    dir_alpha.display()
                ),
            );
            insert_kv(
                &conn,
                "project",
                "p-beta",
                &format!(
                    r#"{{"id":"p-beta","name":"Beta","path":"{}","nodeId":"n1","source":"local"}}"#,
                    dir_beta.display()
                ),
            );
            insert_kv(
                &conn,
                "session_group_def",
                "grp_hub_1",
                r#"{"id":"grp_hub_1","projectId":"p-alpha","name":"Hub Sprint"}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-alpha-1",
                &format!(
                    r#"{{"id":"s-alpha-1","agentType":"opencode","workspacePath":"{}","projectName":"Alpha","title":"Alpha 1","updatedAt":1796815800}}"#,
                    dir_alpha.display()
                ),
            );
            insert_kv(
                &conn,
                "session",
                "s-alpha-2",
                &format!(
                    r#"{{"id":"s-alpha-2","agentType":"opencode","workspacePath":"{}","projectName":"Alpha","title":"Alpha 2","updatedAt":1796815750}}"#,
                    dir_alpha.display()
                ),
            );
            insert_kv(
                &conn,
                "session",
                "s-alpha-child",
                &format!(
                    r#"{{"id":"s-alpha-child","agentType":"opencode","workspacePath":"{}","projectName":"Alpha","title":"Alpha Child","updatedAt":1796815700}}"#,
                    dir_alpha.display()
                ),
            );
            insert_kv(
                &conn,
                "session_parent",
                "s-alpha-child",
                r#"{"parentSessionId":"s-alpha-1"}"#,
            );
            insert_kv(
                &conn,
                "session_group",
                "s-alpha-1",
                r#"{"groupId":"grp_hub_1"}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-beta-1",
                &format!(
                    r#"{{"id":"s-beta-1","agentType":"opencode","workspacePath":"{}","projectName":"Beta","title":"Beta 1","updatedAt":1796815600}}"#,
                    dir_beta.display()
                ),
            );
        }

        let snap =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        let other = create_group(&store, &snap, "p-alpha", "Other Group", &[], 1000).unwrap();
        let snap =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();

        // Member mismatch rolls back rename completely (no state.db group def written).
        assert_eq!(
            update_group_and_sessions(
                &store,
                &snap,
                "grp_hub_1",
                "Renamed Should Rollback",
                &["s-beta-1".to_string()],
                2001,
            )
            .unwrap_err()
            .code(),
            Some("session_project_mismatch")
        );
        assert_eq!(
            store.get_kv("session_group_def", "grp_hub_1").unwrap(),
            None
        );

        // Missing member rolls back rename completely.
        assert_eq!(
            update_group_and_sessions(
                &store,
                &snap,
                "grp_hub_1",
                "Another Rollback",
                &["s-missing".to_string()],
                2002,
            )
            .unwrap_err()
            .code(),
            Some("session_not_found")
        );

        // Duplicate name fails and leaves current members untouched.
        assert_eq!(
            update_group_and_sessions(
                &store,
                &snap,
                "grp_hub_1",
                &other.name.to_lowercase(),
                &["s-alpha-2".to_string()],
                2003,
            )
            .unwrap_err()
            .code(),
            Some("duplicate_group")
        );

        let snap_after_failures =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        assert_eq!(
            snap_after_failures
                .groups
                .iter()
                .find(|g| g.id == "grp_hub_1")
                .unwrap()
                .name,
            "Hub Sprint"
        );
        assert_eq!(
            snap_after_failures
                .sessions
                .iter()
                .find(|s| s.id == "s-alpha-1")
                .unwrap()
                .group_id,
            "grp_hub_1"
        );
        assert!(
            snap_after_failures
                .sessions
                .iter()
                .find(|s| s.id == "s-alpha-2")
                .unwrap()
                .group_id
                .is_empty()
        );

        // Successful atomic update renames group and replaces members in one transaction.
        let updated = update_group_and_sessions(
            &store,
            &snap_after_failures,
            "grp_hub_1",
            "  Sprint Renamed  ",
            &["s-alpha-2".to_string()],
            2004,
        )
        .unwrap();
        assert_eq!(updated.id, "grp_hub_1");
        assert_eq!(updated.name, "Sprint Renamed");

        let snap_after_update =
            load_workspace_snapshot_with_store(&paths, Some(&store), 1_796_816_200_000).unwrap();
        assert_eq!(
            snap_after_update
                .groups
                .iter()
                .find(|g| g.id == "grp_hub_1")
                .unwrap()
                .name,
            "Sprint Renamed"
        );
        assert!(
            snap_after_update
                .sessions
                .iter()
                .find(|s| s.id == "s-alpha-1")
                .unwrap()
                .group_id
                .is_empty()
        );
        assert_eq!(
            snap_after_update
                .sessions
                .iter()
                .find(|s| s.id == "s-alpha-2")
                .unwrap()
                .group_id,
            "grp_hub_1"
        );

        // Stale child key in state.db session_group is deleted cleanly without writing null tombstone.
        store
            .set_kv(
                "session_group",
                "s-alpha-child",
                r#"{"groupId":"grp_hub_1"}"#,
            )
            .unwrap();
        set_group_sessions(
            &store,
            &snap_after_update,
            "grp_hub_1",
            &["s-alpha-child".to_string()],
            2005,
        )
        .unwrap();
        assert_eq!(
            store.get_kv("session_group", "s-alpha-child").unwrap(),
            None
        );
    }

    #[test]
    fn delete_session_removes_bindings_and_session_uploads_only_in_state_db() {
        use crate::attachments::{self, AttachmentStatus, MessageAttachmentBinding};
        use crate::models::PromptAttachment;

        let env = TempEnv::new("delete-session-attachments");
        let paths = env.paths();
        let store = env.open_store();
        let now_ms = 1_800_000_000_000i64;

        // Legacy hub.db attachment + file that must remain untouched.
        {
            let conn = create_hub_db(&paths.hub_db);
            let hub_att_dir = env
                .home
                .join(".agent-manager")
                .join("attachments")
                .join("att-hub");
            std::fs::create_dir_all(&hub_att_dir).unwrap();
            let hub_file = hub_att_dir.join("legacy.png");
            std::fs::write(&hub_file, b"\x89PNG\r\n\x1a\nlegacy").unwrap();
            let payload = format!(
                r#"{{"attachment":{{"id":"att-hub","kind":"upload","name":"legacy.png","mimeType":"image/png","sizeBytes":17,"isImage":true}},"diskPath":{},"status":"bound","sessionId":"s-del","createdAt":"2026-12-01T10:00:00Z"}}"#,
                serde_json::to_string(&hub_file.display().to_string()).unwrap()
            );
            insert_kv(&conn, "attachment", "att-hub", &payload);
            insert_kv(
                &conn,
                "session_msg_attachments",
                "s-del",
                r#"[{"id":"mb-hub","sessionId":"s-del","cleanContent":"hub prompt","attachments":[{"id":"att-hub","kind":"upload","name":"legacy.png","mimeType":"image/png","sizeBytes":17,"isImage":true}]}]"#,
            );
        }
        let hub_db_bytes_before = std::fs::read(&paths.hub_db).unwrap();
        let hub_file = env
            .home
            .join(".agent-manager")
            .join("attachments")
            .join("att-hub")
            .join("legacy.png");

        // Session-bound upload (no workflow run) -> deleted with the session.
        let bound =
            attachments::save_uploaded_attachment(&store, "bound.txt", b"bound", now_ms).unwrap();
        attachments::bind_attachments_to_session(
            &store,
            "s-del",
            std::slice::from_ref(&bound.attachment.id),
        )
        .unwrap();

        // Workflow-run-bound upload for the same session -> preserved for 2E-2.
        let wf = attachments::save_uploaded_attachment(&store, "wf.txt", b"wf", now_ms).unwrap();
        let mut wf_rec = attachments::get_attachment_record(&store, &wf.attachment.id)
            .unwrap()
            .unwrap();
        wf_rec.status = AttachmentStatus::Bound;
        wf_rec.session_id = "s-del".to_string();
        wf_rec.workflow_run_id = "run-1".to_string();
        store
            .set_kv(
                attachments::BUCKET_ATTACHMENT,
                &wf.attachment.id,
                &serde_json::to_string(&wf_rec).unwrap(),
            )
            .unwrap();

        // Another session's draft upload -> preserved.
        let other =
            attachments::save_uploaded_attachment(&store, "other.txt", b"other", now_ms).unwrap();

        // Message attachment binding for s-del in state.db -> deleted.
        attachments::record_message_attachment_binding(
            &store,
            MessageAttachmentBinding {
                id: "mb-1".to_string(),
                session_id: "s-del".to_string(),
                clean_content: "hello".to_string(),
                dispatched_content: String::new(),
                normalized_match_keys: Vec::new(),
                baseline_user_count: 0,
                attachments: vec![PromptAttachment {
                    id: bound.attachment.id.clone(),
                    kind: attachments::ATTACHMENT_KIND_UPLOAD.to_string(),
                    name: "bound.txt".to_string(),
                    mime_type: "text/plain; charset=utf-8".to_string(),
                    size_bytes: 5,
                    is_image: false,
                    ..Default::default()
                }],
                created_at_ms: now_ms,
            },
        )
        .unwrap();

        delete_session(&store, "s-del", false, now_ms).unwrap();

        // state.db: session upload record + binding gone; workflow + other session kept.
        assert!(
            attachments::get_attachment_record(&store, &bound.attachment.id)
                .unwrap()
                .is_none()
        );
        assert!(!store.attachments_dir().join(&bound.attachment.id).exists());
        assert!(
            attachments::get_attachment_record(&store, &wf.attachment.id)
                .unwrap()
                .is_some()
        );
        assert!(store.attachments_dir().join(&wf.attachment.id).exists());
        assert!(
            attachments::get_attachment_record(&store, &other.attachment.id)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            store
                .get_kv(attachments::BUCKET_SESSION_MSG_ATTACHMENTS, "s-del")
                .unwrap(),
            None
        );

        // hub.db and legacy attachments dir are byte-for-byte untouched.
        assert_eq!(std::fs::read(&paths.hub_db).unwrap(), hub_db_bytes_before);
        assert!(hub_file.exists());
        let hub_bindings =
            attachments::load_message_attachment_bindings(Some(&store), &paths.hub_db, "s-del")
                .unwrap();
        assert_eq!(hub_bindings.len(), 1);
        assert_eq!(hub_bindings[0].id, "mb-hub");
    }

    #[test]
    fn session_worktree_roundtrip_and_clear() {
        let env = TempEnv::new("wt-roundtrip");
        let store = env.open_store();
        assert_eq!(get_session_worktree(&store, "s-wt-1").unwrap(), None);

        let info = SessionWorktreeInfo {
            repo_root: "/tmp/repo".into(),
            worktree_path: "/tmp/repo/.worktrees/ad-session-abcd1234".into(),
            worktree_branch: "ad/session-abcd1234".into(),
            base_branch: "main".into(),
        };
        set_session_worktree(&store, "s-wt-1", &info).unwrap();
        assert_eq!(get_session_worktree(&store, "s-wt-1").unwrap(), Some(info));

        clear_session_worktree(&store, "s-wt-1").unwrap();
        assert_eq!(get_session_worktree(&store, "s-wt-1").unwrap(), None);
    }

    #[test]
    fn session_worktree_rejects_empty_session_id() {
        let env = TempEnv::new("wt-empty-id");
        let store = env.open_store();
        let info = SessionWorktreeInfo {
            repo_root: "/tmp/repo".into(),
            worktree_path: "/tmp/repo/.worktrees/ad-session-abcd1234".into(),
            worktree_branch: "ad/session-abcd1234".into(),
            base_branch: "main".into(),
        };
        assert!(matches!(
            set_session_worktree(&store, "   ", &info),
            Err(MetadataError::InvalidInput { .. })
        ));
    }

    #[test]
    fn session_worktree_merged_into_snapshot_session() {
        let env = TempEnv::new("wt-merge");
        let store = env.open_store();
        let info = SessionWorktreeInfo {
            repo_root: "/tmp/repo".into(),
            worktree_path: "/tmp/repo/.worktrees/ad-session-efgh5678".into(),
            worktree_branch: "ad/session-efgh5678".into(),
            base_branch: "main".into(),
        };
        set_session_worktree(&store, "s-wt-merge", &info).unwrap();
        let (overrides, _warnings) = read_state_overrides(&store).unwrap();
        assert_eq!(overrides.session_worktrees.get("s-wt-merge"), Some(&info));
        let mut sess = Session {
            id: "s-wt-merge".into(),
            ..Session::default()
        };
        apply_state_overrides_to_session(&mut sess, "", &overrides, &HashSet::new());
        assert_eq!(sess.worktree, Some(info));
        assert_eq!(sess.project_name, "repo");
    }

    #[test]
    fn session_worktree_belongs_to_project_and_keeps_group_id() {
        let proj = Project {
            id: "p-custom".into(),
            name: "Custom Display Name".into(),
            path: "/tmp/my-repo".into(),
            ..Project::default()
        };
        let group = SessionGroup {
            id: "g-1".into(),
            project_id: "p-custom".into(),
            name: "Feature Group".into(),
        };
        let mut sessions = vec![Session {
            id: "s-wt-grp".into(),
            workspace_path: "/tmp/my-repo/.worktrees/ad-session-abcd1234".into(),
            project_name: "my-repo".into(),
            group_id: "g-1".into(),
            worktree: Some(SessionWorktreeInfo {
                repo_root: "/tmp/my-repo".into(),
                worktree_path: "/tmp/my-repo/.worktrees/ad-session-abcd1234".into(),
                worktree_branch: "ad/session-abcd1234".into(),
                base_branch: "main".into(),
            }),
            ..Session::default()
        }];
        assert!(session_belongs_to_project(&sessions[0], &proj));
        normalize_session_hierarchy_and_groups(&mut sessions, &[group], &[proj]);
        assert_eq!(sessions[0].group_id, "g-1");
    }

    #[test]
    fn session_worktree_respects_session_projects_override() {
        let env = TempEnv::new("wt-proj-override");
        let store = env.open_store();
        let wt_info = SessionWorktreeInfo {
            repo_root: "/tmp/repo-a".into(),
            worktree_path: "/tmp/repo-a/.worktrees/ad-session-12345678".into(),
            worktree_branch: "ad/session-12345678".into(),
            base_branch: "main".into(),
        };
        set_session_worktree(&store, "s-wt-moved", &wt_info).unwrap();
        let mut overrides = read_state_overrides(&store).unwrap().0;
        overrides.session_projects.insert(
            "s-wt-moved".into(),
            SessionProjectOverride {
                workspace_path: "/tmp/repo-b".into(),
                project_name: "RepoB".into(),
            },
        );
        let mut sess = Session {
            id: "s-wt-moved".into(),
            workspace_path: wt_info.worktree_path.clone(),
            ..Session::default()
        };
        apply_state_overrides_to_session(&mut sess, "", &overrides, &HashSet::new());
        assert_eq!(sess.workspace_path, "/tmp/repo-b");
        assert_eq!(sess.project_name, "RepoB");

        let proj_a = Project {
            id: "p-a".into(),
            name: "RepoA".into(),
            path: "/tmp/repo-a".into(),
            ..Project::default()
        };
        let proj_b = Project {
            id: "p-b".into(),
            name: "RepoB".into(),
            path: "/tmp/repo-b".into(),
            ..Project::default()
        };
        assert!(!session_belongs_to_project(&sess, &proj_a));
        assert!(session_belongs_to_project(&sess, &proj_b));
    }

    #[test]
    fn managed_workflow_worktree_without_metadata_groups_under_repo_root() {
        let proj = Project {
            id: "p-main".into(),
            name: "agent-desk-with-rust".into(),
            path: "/Users/dev/agent-desk-with-rust".into(),
            ..Project::default()
        };
        let mut sess = Session {
            id: "s-dag-legacy".into(),
            workspace_path:
                "/Users/dev/agent-desk-with-rust/.worktrees/ad-wfr-1a2b-5-task-ftask-1a2b".into(),
            project_name: "ad-wfr-1a2b-5-task-ftask-1a2b".into(),
            worktree: None,
            ..Session::default()
        };
        assert_eq!(
            effective_session_project_path(&sess),
            "/Users/dev/agent-desk-with-rust"
        );
        assert!(session_belongs_to_project(&sess, &proj));

        let overrides = StateOverrides::default();
        apply_state_overrides_to_session(&mut sess, "", &overrides, &HashSet::new());
        assert_eq!(sess.project_name, "agent-desk-with-rust");
    }

    #[test]
    fn managed_workflow_worktree_respects_explicit_project_override() {
        let mut overrides = StateOverrides::default();
        overrides.session_projects.insert(
            "s-dag-moved".into(),
            SessionProjectOverride {
                workspace_path: "/tmp/other-repo".into(),
                project_name: "other-repo".into(),
            },
        );
        let mut sess = Session {
            id: "s-dag-moved".into(),
            workspace_path:
                "/Users/dev/agent-desk-with-rust/.worktrees/ad-wfr-1a2b-5-task-ftask-1a2b".into(),
            project_name: "ad-wfr-1a2b-5-task-ftask-1a2b".into(),
            ..Session::default()
        };
        apply_state_overrides_to_session(&mut sess, "", &overrides, &HashSet::new());
        assert_eq!(sess.workspace_path, "/tmp/other-repo");
        assert_eq!(sess.project_name, "other-repo");
        assert_eq!(effective_session_project_path(&sess), "/tmp/other-repo");
    }
}
