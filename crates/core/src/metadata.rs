use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub use crate::hub_reader::SessionProjectOverride;
use crate::hub_reader::{clean_unix_path, dedupe_trimmed_non_empty, path_basename, read_hub_data};
use crate::models::{
    CoreError, Project, Session, SessionLabel, SessionLifecycleState, WorkspaceSnapshot,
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

/// Maximum number of labels that may be assigned to a single session.
pub const MAX_LABELS_PER_SESSION: usize = 10;

const SETTING_BUCKET: &str = "setting";
const SETTING_LABELS_SEEDED: &str = "labels_seeded";

const BUCKET_SESSION_TITLE: &str = "session_title";
const BUCKET_SESSION_PIN: &str = "session_pin";
const BUCKET_SESSION_LIFECYCLE: &str = "session_lifecycle";
const BUCKET_SESSION_LABEL_DEF: &str = "session_label_def";
const BUCKET_DELETED_LABEL: &str = "deleted_label";
const BUCKET_SESSION_LABELS: &str = "session_labels";
const BUCKET_SESSION_PROJECT: &str = "session_project";
const BUCKET_DELETED_SESSION: &str = "deleted_session";

const DEFAULT_SEED_LABELS: [(&str, &str); 4] = [
    ("Work", "blue"),
    ("Bug", "red"),
    ("Research", "purple"),
    ("Feature", "green"),
];

static LABEL_ID_SEQ: AtomicU64 = AtomicU64::new(1);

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

/// Writable session/label overrides and tombstones read from `state.db`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StateOverrides {
    pub session_titles: HashMap<String, TitleOverride>,
    pub session_pins: HashMap<String, Option<i64>>,
    pub session_lifecycles: HashMap<String, Option<SessionLifecycleState>>,
    pub labels: HashMap<String, SessionLabel>,
    pub deleted_labels: HashSet<String>,
    pub session_labels: HashMap<String, Vec<String>>,
    pub session_projects: HashMap<String, SessionProjectOverride>,
    pub deleted_sessions: HashSet<String>,
}

struct ParsedStateOverrides {
    overrides: StateOverrides,
    label_created_at: HashMap<String, i64>,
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
        sess.lifecycle_state = lifecycle_opt.unwrap_or(SessionLifecycleState::Active);
    }

    if let Some(label_ids) = overrides.session_labels.get(&sess.id) {
        sess.label_ids = label_ids.clone();
    }
    filter_and_dedupe_session_labels(&mut sess.label_ids, valid_label_ids);

    if !sess.parent_session_id.is_empty()
        && (is_deleted_in_state_overrides(overrides, &sess.parent_session_id)
            || sess.parent_session_id == sess.id)
    {
        sess.parent_session_id.clear();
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

/// Persists a session workflow lifecycle state in `state.db`, mapping `""` to `{"state": null}`
/// (`Active`) to override any non-active lifecycle in `hub.db`.
pub fn set_session_lifecycle(
    store: &SettingsStore,
    session_id: &str,
    raw_state: &str,
) -> Result<SessionLifecycleState, MetadataError> {
    let sid = validate_session_id(session_id)?;
    let normalized = raw_state.trim().to_ascii_lowercase();
    let (stored_state, effective_state) = match normalized.as_str() {
        "" => (None, SessionLifecycleState::Active),
        "active" => (
            Some(SessionLifecycleState::Active),
            SessionLifecycleState::Active,
        ),
        "on_hold" => (
            Some(SessionLifecycleState::OnHold),
            SessionLifecycleState::OnHold,
        ),
        "complete" => (
            Some(SessionLifecycleState::Complete),
            SessionLifecycleState::Complete,
        ),
        "dropped" => (
            Some(SessionLifecycleState::Dropped),
            SessionLifecycleState::Dropped,
        ),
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
    Ok(effective_state)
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
    store.set_kv(BUCKET_SESSION_PROJECT, sid, &payload)?;

    Ok(SessionProjectOverride {
        workspace_path: clean_path,
        project_name,
    })
}

/// Atomically hides/deletes `session_id` via a `deleted_session` tombstone and removes its
/// five writable override buckets from `state.db` without modifying `hub.db` or Antigravity files.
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

    store.with_transaction(|tx| {
        let tombstone_payload = to_json_string(
            &DeletedAtRecord { deleted_at: now_ms },
            BUCKET_DELETED_SESSION,
        )?;
        tx.set_kv(BUCKET_DELETED_SESSION, sid, &tombstone_payload)?;
        for bucket in [
            BUCKET_SESSION_TITLE,
            BUCKET_SESSION_PIN,
            BUCKET_SESSION_LIFECYCLE,
            BUCKET_SESSION_LABELS,
            BUCKET_SESSION_PROJECT,
        ] {
            tx.delete_kv(bucket, sid)?;
        }
        Ok(())
    })?;

    Ok(())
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

fn read_state_overrides_tx(tx: &SettingsTx<'_>) -> Result<ParsedStateOverrides, CoreError> {
    let mut overrides = StateOverrides::default();
    let mut label_created_at = HashMap::new();
    let mut warnings = Vec::new();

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
    read_session_titles_bucket(tx, &mut overrides.session_titles, &mut warnings)?;
    read_session_pins_bucket(tx, &mut overrides.session_pins, &mut warnings)?;
    read_session_lifecycles_bucket(tx, &mut overrides.session_lifecycles, &mut warnings)?;
    read_session_labels_bucket(tx, &mut overrides.session_labels, &mut warnings)?;
    read_session_projects_bucket(tx, &mut overrides.session_projects, &mut warnings)?;
    read_deleted_tombstone_bucket(
        tx,
        BUCKET_DELETED_SESSION,
        &mut overrides.deleted_sessions,
        &mut warnings,
    )?;

    Ok(ParsedStateOverrides {
        overrides,
        label_created_at,
        warnings,
    })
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

fn next_label_id(occupied: &HashSet<String>) -> String {
    for _ in 0..64 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let pid = u64::from(std::process::id());
        let seq = LABEL_ID_SEQ.fetch_add(1, Ordering::Relaxed);
        let seed = nanos ^ pid.rotate_left(21) ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let hex48 = splitmix64(seed) & 0x0000_FFFF_FFFF_FFFF;
        let candidate = format!("lbl_{hex48:012x}");
        if !occupied.contains(&candidate) {
            return candidate;
        }
    }

    let seq = LABEL_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("lbl_{:012x}", splitmix64(seq) & 0x0000_FFFF_FFFF_FFFF)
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

fn normalize_project_path(raw: &str) -> String {
    let cleaned = clean_unix_path(raw);
    if cleaned.is_empty() {
        return String::new();
    }
    if cleaned == "/" {
        return "/".to_string();
    }
    cleaned.trim_end_matches('/').to_lowercase()
}

fn to_json_string<T: Serialize>(value: &T, bucket: &str) -> Result<String, CoreError> {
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeletedAtRecord {
    deleted_at: i64,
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

        // Lifecycle reset "" overrides hub.db OnHold back to Active; invalid strings rejected.
        assert_eq!(
            set_session_lifecycle(&store, "s-agy", "unknown_state")
                .unwrap_err()
                .code(),
            Some("invalid_lifecycle")
        );
        assert_eq!(
            set_session_lifecycle(&store, "s-agy", "").unwrap(),
            SessionLifecycleState::Active
        );
        assert_eq!(
            set_session_lifecycle(&store, "s-blank-123456", "complete").unwrap(),
            SessionLifecycleState::Complete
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
        assert_eq!(s_agy.lifecycle_state, SessionLifecycleState::Active);
        assert!(s_agy.label_ids.is_empty());

        let s_blank = snap2
            .sessions
            .iter()
            .find(|s| s.id == "s-blank-123456")
            .unwrap();
        assert_eq!(s_blank.title, "Session #s-blank-");
        assert_eq!(s_blank.pinned_at_ms, Some(1_796_816_111_000));
        assert_eq!(s_blank.lifecycle_state, SessionLifecycleState::Complete);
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
            lifecycle_state: SessionLifecycleState::OnHold,
            parent_session_id: "s-deleted".to_string(),
            ..Session::default()
        };
        let valid_labels: HashSet<String> = ["lbl_valid".to_string()].into_iter().collect();
        apply_state_overrides_to_session(&mut synth, "Base Synthetic", &overrides, &valid_labels);

        assert_eq!(synth.title, "Base Synthetic");
        assert_eq!(synth.pinned_at_ms, Some(999_000));
        assert_eq!(synth.lifecycle_state, SessionLifecycleState::Active);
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
}
