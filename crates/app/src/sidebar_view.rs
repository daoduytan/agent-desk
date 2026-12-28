//! Sidebar (Column 1) pure helpers, project appearance persistence, and the
//! `impl AgentDeskView` render/interaction code (spec §4.5/§4.6).

use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};

use agent_desk_core::gitforge::{
    GitAccountPublic, GitProvider, WatchedRepo, parse_git_remote_repo,
};
use agent_desk_core::metadata::VALID_LABEL_COLORS;
use agent_desk_core::models::{Project, Session, SessionLifecycleState};
use agent_desk_core::settings_store::SettingsStore;
use gpui::Rgba;
use serde::{Deserialize, Serialize};

use crate::icons::IconName;
use crate::theme::ThemeTokens;

// ---- Task 9 render/interaction imports (spec §4.6) ----
use agent_desk_core::auto_approve::AutoApproveScope;
use agent_desk_core::models::SessionStatus;
use gpui::{
    AnyElement, Context, Div, ElementId, FontWeight, MouseButton, MouseDownEvent, Pixels, Point,
    SharedString, Stateful, Window, div, prelude::*, px, size,
};

use crate::icons::icon;
use crate::project_manager_state::{ProjectDeleteTarget, ProjectManagerTab};
use crate::shell_layout::{self, ColumnResizeDrag, ResizeColumn, SidebarSection};
use crate::shortcuts::{ShortcutActionId, format_binding_mac, resolve_effective_bindings};
use crate::state::{ActiveModal, ChatViewMode, SessionStatusFilter, WorkspaceState};
use crate::theme;
use crate::ui_kit;
use crate::view::AgentDeskView;

pub const PROJECT_APPEARANCE_SETTING_BUCKET: &str = "setting";
pub const PROJECT_APPEARANCE_SETTING_KEY: &str = "desktop_project_appearance_v1";
const PROJECT_APPEARANCE_SCHEMA: u32 = 1;

/// Per-project color/icon overrides, keyed by normalized project name
/// (`trim().to_lowercase()`). Port of `projectColors` + `projectIcons` in the
/// Go `agent-manager` web app, persisted under one `state.db` key.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectAppearance {
    pub colors: HashMap<String, String>,
    pub icons: HashMap<String, String>,
}

/// Normalizes a project name into the appearance-map key
/// (`trim().to_lowercase()`); empty input yields an empty key.
pub fn normalize_project_key(project_name: &str) -> String {
    project_name.trim().to_lowercase()
}

/// The 16 project icons offered by the menu `Icon` grid, in display order.
/// Port of `PROJECT_ICON_ORDER` in `../agent-manager/web/src/lib/projectIcons.ts`;
/// persisted values are the kebab-case names.
pub const PROJECT_ICON_ORDER: [(&str, IconName); 16] = [
    ("folder", IconName::Folder),
    ("code", IconName::Code),
    ("terminal", IconName::Terminal),
    ("globe", IconName::Globe),
    ("smartphone", IconName::Smartphone),
    ("database", IconName::Database),
    ("server", IconName::Server),
    ("package", IconName::Package),
    ("bot", IconName::Bot),
    ("cpu", IconName::Cpu),
    ("rocket", IconName::Rocket),
    ("zap", IconName::Zap),
    ("layers", IconName::Layers),
    ("layout", IconName::Layout),
    ("git-branch", IconName::GitBranch),
    ("book", IconName::Book),
];

const DEFAULT_PROJECT_ICON: IconName = IconName::Folder;

fn project_icon_from_name(name: &str) -> Option<IconName> {
    PROJECT_ICON_ORDER
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, icon)| *icon)
}

/// Resolves the custom icon for a project; falls back to `folder`.
pub fn project_icon_name(appearance: &ProjectAppearance, project_name: &str) -> IconName {
    let key = normalize_project_key(project_name);
    if key.is_empty() {
        return DEFAULT_PROJECT_ICON;
    }
    appearance
        .icons
        .get(&key)
        .and_then(|raw| project_icon_from_name(raw.trim()))
        .unwrap_or(DEFAULT_PROJECT_ICON)
}

/// Resolves the sidebar row icon for a project. Grouped projects using the
/// default folder icon switch between `Folder` (collapsed) and `FolderOpen`
/// (expanded); custom non-folder icons are preserved.
pub fn project_row_icon(
    appearance: &ProjectAppearance,
    project_name: &str,
    has_groups: bool,
    is_expanded: bool,
) -> IconName {
    let base = project_icon_name(appearance, project_name);
    if has_groups && is_expanded && base == IconName::Folder {
        IconName::FolderOpen
    } else {
        base
    }
}

/// Computes whether a grouped project should be expanded after clicking its
/// sidebar row: clicking an unselected row expands it; clicking the already
/// active row toggles its expanded state.
pub fn next_project_expanded_on_click(
    has_groups: bool,
    was_row_active: bool,
    is_expanded: bool,
) -> bool {
    if !has_groups {
        return false;
    }
    if was_row_active { !is_expanded } else { true }
}

/// Resolves the custom label-color name for a project, or `None`.
/// Returns only the key; callers map it via `label_color_rgb` / theme tokens.
pub fn project_color_name(
    appearance: &ProjectAppearance,
    project_name: &str,
) -> Option<&'static str> {
    let key = normalize_project_key(project_name);
    if key.is_empty() {
        return None;
    }
    let raw = appearance.colors.get(&key)?;
    let normalized = raw.trim().to_lowercase();
    VALID_LABEL_COLORS
        .iter()
        .copied()
        .find(|color| *color == normalized)
}

#[derive(Serialize, Deserialize)]
struct ProjectAppearancePayload {
    schema: u32,
    #[serde(default)]
    colors: HashMap<String, String>,
    #[serde(default)]
    icons: HashMap<String, String>,
}

/// Keeps only entries with a non-empty normalized key and a valid color name
/// (8 label colors) / icon name (16 project icons); values are canonicalized.
fn sanitize_colors(input: HashMap<String, String>) -> HashMap<String, String> {
    input
        .into_iter()
        .filter_map(|(key, value)| {
            let key = normalize_project_key(&key);
            if key.is_empty() {
                return None;
            }
            let color = value.trim().to_lowercase();
            VALID_LABEL_COLORS
                .iter()
                .copied()
                .find(|valid| *valid == color)
                .map(|valid| (key, valid.to_string()))
        })
        .collect()
}

fn sanitize_icons(input: HashMap<String, String>) -> HashMap<String, String> {
    input
        .into_iter()
        .filter_map(|(key, value)| {
            let key = normalize_project_key(&key);
            if key.is_empty() {
                return None;
            }
            let icon = value.trim();
            PROJECT_ICON_ORDER
                .iter()
                .find(|(name, _)| *name == icon)
                .map(|(name, _)| (key, (*name).to_string()))
        })
        .collect()
}

fn sanitize_appearance(app: &ProjectAppearance) -> ProjectAppearance {
    ProjectAppearance {
        colors: sanitize_colors(app.colors.clone()),
        icons: sanitize_icons(app.icons.clone()),
    }
}

/// Loads persisted project appearance; missing/corrupt/unsupported data falls
/// back to an empty [`ProjectAppearance`] with a stderr warning. Invalid color
/// or icon values are dropped (spec §4.6 "Project Appearance persistence").
pub fn load_project_appearance(store: Option<&SettingsStore>) -> ProjectAppearance {
    let Some(store) = store else {
        return ProjectAppearance::default();
    };
    let raw = match store.get_kv(
        PROJECT_APPEARANCE_SETTING_BUCKET,
        PROJECT_APPEARANCE_SETTING_KEY,
    ) {
        Ok(Some(raw)) => raw,
        Ok(None) => return ProjectAppearance::default(),
        Err(err) => {
            eprintln!("agent-desk: failed to read {PROJECT_APPEARANCE_SETTING_KEY}: {err}");
            return ProjectAppearance::default();
        }
    };
    let payload: ProjectAppearancePayload = match serde_json::from_str(&raw) {
        Ok(payload) => payload,
        Err(err) => {
            eprintln!("agent-desk: corrupt {PROJECT_APPEARANCE_SETTING_KEY}: {err}");
            return ProjectAppearance::default();
        }
    };
    if payload.schema != PROJECT_APPEARANCE_SCHEMA {
        eprintln!(
            "agent-desk: unsupported {PROJECT_APPEARANCE_SETTING_KEY} schema {}",
            payload.schema
        );
        return ProjectAppearance::default();
    }
    sanitize_appearance(&ProjectAppearance {
        colors: payload.colors,
        icons: payload.icons,
    })
}

/// Persists project appearance. `None` store is a no-op; invalid entries are
/// filtered out before writing; write errors are returned, never panic.
pub fn save_project_appearance(
    store: Option<&SettingsStore>,
    app: &ProjectAppearance,
) -> Result<(), String> {
    let Some(store) = store else {
        return Ok(());
    };
    let sanitized = sanitize_appearance(app);
    let payload = ProjectAppearancePayload {
        schema: PROJECT_APPEARANCE_SCHEMA,
        colors: sanitized.colors,
        icons: sanitized.icons,
    };
    let raw = serde_json::to_string(&payload)
        .map_err(|err| format!("failed to serialize {PROJECT_APPEARANCE_SETTING_KEY}: {err}"))?;
    store
        .set_kv(
            PROJECT_APPEARANCE_SETTING_BUCKET,
            PROJECT_APPEARANCE_SETTING_KEY,
            &raw,
        )
        .map_err(|err| format!("failed to save {PROJECT_APPEARANCE_SETTING_KEY}: {err}"))
}

pub const EXPANDED_PROJECTS_SETTING_BUCKET: &str = "setting";
pub const EXPANDED_PROJECTS_SETTING_KEY: &str = "desktop_expanded_projects_v1";
const EXPANDED_PROJECTS_SCHEMA: u32 = 1;

#[derive(Serialize, Deserialize)]
struct ExpandedProjectsPayload {
    schema: u32,
    #[serde(default)]
    keys: Vec<String>,
}

/// Loads the Sidebar project-expansion keys (Go `expandedProjectIds`).
/// Missing/corrupt/unsupported data falls back to an empty set.
pub fn load_expanded_project_keys(store: Option<&SettingsStore>) -> HashSet<String> {
    let Some(store) = store else {
        return HashSet::new();
    };
    let raw = match store.get_kv(
        EXPANDED_PROJECTS_SETTING_BUCKET,
        EXPANDED_PROJECTS_SETTING_KEY,
    ) {
        Ok(Some(raw)) => raw,
        Ok(None) => return HashSet::new(),
        Err(err) => {
            eprintln!("agent-desk: failed to read {EXPANDED_PROJECTS_SETTING_KEY}: {err}");
            return HashSet::new();
        }
    };
    let payload: ExpandedProjectsPayload = match serde_json::from_str(&raw) {
        Ok(payload) => payload,
        Err(err) => {
            eprintln!("agent-desk: corrupt {EXPANDED_PROJECTS_SETTING_KEY}: {err}");
            return HashSet::new();
        }
    };
    if payload.schema != EXPANDED_PROJECTS_SCHEMA {
        eprintln!(
            "agent-desk: unsupported {EXPANDED_PROJECTS_SETTING_KEY} schema {}",
            payload.schema
        );
        return HashSet::new();
    }
    payload
        .keys
        .into_iter()
        .filter_map(|key| {
            let trimmed = key.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        })
        .collect()
}

/// Persists the Sidebar project-expansion keys. `None` store is a no-op;
/// empty keys are filtered out before writing.
pub fn save_expanded_project_keys(
    store: Option<&SettingsStore>,
    keys: &HashSet<String>,
) -> Result<(), String> {
    let Some(store) = store else {
        return Ok(());
    };
    let mut sanitized: Vec<String> = keys
        .iter()
        .filter_map(|key| {
            let trimmed = key.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        })
        .collect();
    sanitized.sort();
    sanitized.dedup();
    let payload = ExpandedProjectsPayload {
        schema: EXPANDED_PROJECTS_SCHEMA,
        keys: sanitized,
    };
    let raw = serde_json::to_string(&payload)
        .map_err(|err| format!("failed to serialize {EXPANDED_PROJECTS_SETTING_KEY}: {err}"))?;
    store
        .set_kv(
            EXPANDED_PROJECTS_SETTING_BUCKET,
            EXPANDED_PROJECTS_SETTING_KEY,
            &raw,
        )
        .map_err(|err| format!("failed to save {EXPANDED_PROJECTS_SETTING_KEY}: {err}"))
}

/// Key used for per-project group expansion, matching Go `g.projectId ||
/// g.projectName`: prefer the project id, otherwise the trimmed name.
pub fn project_expand_key(project_id: Option<&str>, project_name: &str) -> String {
    project_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| project_name.trim().to_string())
}

/// Group tree row stats (Go `getGroupThreadStats`): root thread count plus
/// waiting/running flags across the root and its sub-sessions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GroupRowStats {
    pub thread_count: usize,
    pub has_waiting: bool,
    pub has_running: bool,
}

fn resolve_session_root<'a>(
    sessions: &HashMap<&'a str, &'a Session>,
    session_id: &'a str,
) -> &'a str {
    let mut current = session_id;
    let mut visited: HashSet<&str> = HashSet::new();
    while visited.insert(current) {
        let Some(session) = sessions.get(current) else {
            break;
        };
        let parent = session.parent_session_id.trim();
        if parent.is_empty() || !sessions.contains_key(parent) {
            break;
        }
        current = parent;
    }
    current
}

/// Computes [`GroupRowStats`] for every group referenced by a root session.
pub fn group_row_stats(state: &WorkspaceState) -> HashMap<String, GroupRowStats> {
    let mut sessions: HashMap<&str, &Session> = HashMap::new();
    for session in state
        .synthetic_sessions
        .values()
        .chain(state.snapshot.sessions.iter())
    {
        let sid = session.id.trim();
        if !sid.is_empty() {
            sessions.entry(sid).or_insert(session);
        }
    }

    let mut stats: HashMap<String, GroupRowStats> = HashMap::new();
    let mut counted_roots: HashSet<&str> = HashSet::new();
    for (&sid, session) in &sessions {
        let root_id = resolve_session_root(&sessions, sid);
        let Some(root) = sessions.get(root_id) else {
            continue;
        };
        let gid = root.group_id.trim();
        if gid.is_empty() {
            continue;
        }
        let entry = stats.entry(gid.to_string()).or_default();
        if counted_roots.insert(root_id) {
            entry.thread_count = entry.thread_count.saturating_add(1);
        }
        match state.effective_session_status(session) {
            SessionStatus::WaitingPermission => entry.has_waiting = true,
            SessionStatus::Running => entry.has_running = true,
            _ => {}
        }
    }
    stats
}

/// Status dot shown on a project row: waiting wins over running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectRowStatus {
    Waiting,
    Running,
}

/// Computes the status dot per normalized project name from effective session statuses.
pub fn project_row_statuses(state: &WorkspaceState) -> HashMap<String, ProjectRowStatus> {
    let mut statuses: HashMap<String, ProjectRowStatus> = HashMap::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for session in state
        .synthetic_sessions
        .values()
        .chain(state.snapshot.sessions.iter())
    {
        let sid = session.id.trim();
        if !sid.is_empty() && !seen.insert(sid) {
            continue;
        }
        let key = normalize_project_key(&session.project_name);
        if key.is_empty() {
            continue;
        }
        let status = match state.effective_session_status(session) {
            SessionStatus::WaitingPermission => ProjectRowStatus::Waiting,
            SessionStatus::Running => ProjectRowStatus::Running,
            _ => continue,
        };
        let entry = statuses.entry(key).or_insert(status);
        if status == ProjectRowStatus::Waiting {
            *entry = ProjectRowStatus::Waiting;
        }
    }
    statuses
}

/// Indicator dot shown on the sidebar ⚙️ Settings button (spec §4.6.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsIndicator {
    None,
    Active,
    Danger,
}

/// Pure decision for the ⚙️ dot: server `Failed` → `Danger`;
/// keep-awake / global auto-approve / tunnel running → `Active`; else `None`.
/// `server_running` is accepted for parity with the server status input and
/// currently does not light the dot on its own.
pub fn settings_indicator(
    server_running: bool,
    server_failed: bool,
    keep_awake: bool,
    auto_approve_global: bool,
    tunnel_running: bool,
) -> SettingsIndicator {
    let _ = server_running;
    if server_failed {
        SettingsIndicator::Danger
    } else if keep_awake || auto_approve_global || tunnel_running {
        SettingsIndicator::Active
    } else {
        SettingsIndicator::None
    }
}

/// Returns `true` when Auto-Approve is explicitly enabled for `project_name`
/// (case- and whitespace-insensitive via [`normalize_project_key`]).
pub fn is_project_auto_approve_enabled(
    projects: &std::collections::BTreeMap<String, bool>,
    project_name: &str,
) -> bool {
    let proj_key = normalize_project_key(project_name);
    if proj_key.is_empty() {
        return false;
    }
    projects
        .iter()
        .any(|(key, &enabled)| enabled && normalize_project_key(key) == proj_key)
}

/// Resolved external GitHub or GitLab repository link for a sidebar project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRemoteLink {
    pub provider: GitProvider,
    pub url: String,
}

fn is_safe_http_url(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

fn open_external_url_safe(raw: &str) {
    let trimmed = raw.trim();
    if !is_safe_http_url(trimmed) {
        return;
    }
    let _ = Command::new("open")
        .arg(trimmed)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn default_provider_web_url(provider: GitProvider) -> &'static str {
    match provider {
        GitProvider::Github => "https://github.com",
        GitProvider::Gitlab => "https://gitlab.com",
    }
}

fn join_repo_web_url(base_url: &str, full_name: &str) -> Option<String> {
    let base = base_url.trim().trim_end_matches('/');
    let repo = full_name.trim().trim_matches('/');
    if repo.is_empty() || !is_safe_http_url(base) {
        return None;
    }
    Some(format!("{base}/{repo}"))
}

fn extract_url_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next()?.trim();
    (!host.is_empty()).then(|| host.to_string())
}

fn account_matches_host(acc: &GitAccountPublic, host: &str) -> bool {
    let matches = |candidate: &str| {
        extract_url_host(candidate)
            .is_some_and(|h| h == host || h.split(':').next() == host.split(':').next())
    };
    matches(&acc.web_url) || matches(&acc.base_url)
}

/// Resolves a linked GitHub or GitLab repository web URL for a sidebar project from:
/// 1. Explicit `project.git_account_id` + `project.remote_full_name` paired with a
///    connected `GitAccountPublic`,
/// 2. Explicit `project.remote_full_name` matching a `WatchedRepo`,
/// 3. Fallback local git `origin` remote URL matching a connected account,
///    a `WatchedRepo`, or `github.com` / `gitlab.com`.
pub fn resolve_project_remote_link(
    project: Option<&Project>,
    accounts: &[GitAccountPublic],
    watched_repos: &[WatchedRepo],
    local_remote_url: Option<&str>,
) -> Option<ProjectRemoteLink> {
    if let Some(proj) = project {
        let full_name = proj.remote_full_name.trim().trim_matches('/');
        let account_id = proj.git_account_id.trim();

        if !full_name.is_empty()
            && !account_id.is_empty()
            && let Some(acc) = accounts.iter().find(|a| a.id == account_id)
        {
            let base = if is_safe_http_url(&acc.web_url) {
                acc.web_url.as_str()
            } else {
                default_provider_web_url(acc.provider)
            };
            if let Some(url) = join_repo_web_url(base, full_name) {
                return Some(ProjectRemoteLink {
                    provider: acc.provider,
                    url,
                });
            }
        }

        if !full_name.is_empty() {
            let watched = watched_repos
                .iter()
                .find(|r| {
                    !account_id.is_empty()
                        && r.account_id == account_id
                        && r.full_name.eq_ignore_ascii_case(full_name)
                })
                .or_else(|| {
                    watched_repos
                        .iter()
                        .find(|r| r.full_name.eq_ignore_ascii_case(full_name))
                });
            if let Some(repo) = watched {
                let url = if is_safe_http_url(&repo.web_url) {
                    Some(repo.web_url.trim().to_string())
                } else {
                    let base = accounts
                        .iter()
                        .find(|a| a.id == repo.account_id)
                        .map(|a| a.web_url.as_str())
                        .filter(|u| is_safe_http_url(u))
                        .unwrap_or_else(|| default_provider_web_url(repo.provider));
                    join_repo_web_url(base, &repo.full_name)
                };
                if let Some(url) = url {
                    return Some(ProjectRemoteLink {
                        provider: repo.provider,
                        url,
                    });
                }
            }
        }
    }

    if let Some(raw_remote) = local_remote_url
        && let Some((host, full_name)) = parse_git_remote_repo(raw_remote)
    {
        if let Some(acc) = accounts.iter().find(|a| account_matches_host(a, &host)) {
            let base = if is_safe_http_url(&acc.web_url) {
                acc.web_url.as_str()
            } else {
                default_provider_web_url(acc.provider)
            };
            if let Some(url) = join_repo_web_url(base, &full_name) {
                return Some(ProjectRemoteLink {
                    provider: acc.provider,
                    url,
                });
            }
        }

        if let Some(repo) = watched_repos.iter().find(|r| {
            r.full_name.eq_ignore_ascii_case(&full_name)
                && extract_url_host(&r.web_url).is_some_and(|h| h == host)
        }) {
            return Some(ProjectRemoteLink {
                provider: repo.provider,
                url: repo.web_url.trim().to_string(),
            });
        }

        let host_no_port = host.split(':').next().unwrap_or(host.as_str());
        let provider = match host_no_port {
            "github.com" => Some(GitProvider::Github),
            "gitlab.com" => Some(GitProvider::Gitlab),
            _ => None,
        };
        if let Some(provider) = provider
            && let Some(url) = join_repo_web_url(default_provider_web_url(provider), &full_name)
        {
            return Some(ProjectRemoteLink { provider, url });
        }
    }

    None
}

/// Clickable actions inside the project `…` menu (spec §4.6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectMenuAction {
    NewSession,
    OpenInEditor,
    OpenInFinder,
    OpenRemoteRepo,
    Groups,
    AutoApprove,
    Hide,
}

impl ProjectMenuAction {
    /// Single-key quick shortcut active while the Project `…` menu is open.
    pub fn shortcut_key(self) -> &'static str {
        match self {
            Self::NewSession => "n",
            Self::OpenInEditor => "e",
            Self::OpenInFinder => "f",
            Self::OpenRemoteRepo => "o",
            Self::Groups => "g",
            Self::AutoApprove => "a",
            Self::Hide => "h",
        }
    }
}

/// Maps an unmodified single-letter key to its Project menu action.
pub fn project_menu_action_for_key(key: &str) -> Option<ProjectMenuAction> {
    match key.to_ascii_lowercase().as_str() {
        "n" => Some(ProjectMenuAction::NewSession),
        "e" => Some(ProjectMenuAction::OpenInEditor),
        "f" => Some(ProjectMenuAction::OpenInFinder),
        "o" => Some(ProjectMenuAction::OpenRemoteRepo),
        "g" => Some(ProjectMenuAction::Groups),
        "a" => Some(ProjectMenuAction::AutoApprove),
        "h" => Some(ProjectMenuAction::Hide),
        _ => None,
    }
}

/// One row of the project context menu.
#[derive(Debug, Clone, PartialEq)]
pub enum ProjectMenuItem {
    /// Icon + label row; `checked` renders the trailing check (Auto-Approve),
    /// `danger` tints the label `status_negative_ink` (Hide).
    Action {
        action: ProjectMenuAction,
        icon: IconName,
        label: &'static str,
        checked: bool,
        danger: bool,
    },
    Divider,
    /// 8 color dots + `None` reset row backed by `ProjectAppearance.colors`.
    ColorRow,
    /// 4×4 grid of the 16 `PROJECT_ICON_ORDER` icons.
    IconGrid,
}

/// Builds the project `…` menu model (spec §4.6.4). `New session` and
/// Editor/Finder require a workspace path; the editor item additionally
/// requires an available editor; `Open on GitHub` / `Open on GitLab` appears
/// when the project is linked to a remote forge; `Add group` requires a
/// managed project id; `Auto-Approve` carries the check.
pub fn project_menu_model(
    has_workspace: bool,
    has_editor: bool,
    has_project_id: bool,
    auto_approve_enabled: bool,
    remote_provider: Option<GitProvider>,
) -> Vec<ProjectMenuItem> {
    let mut items = Vec::new();
    if has_workspace {
        items.push(ProjectMenuItem::Action {
            action: ProjectMenuAction::NewSession,
            icon: IconName::Plus,
            label: "New session",
            checked: false,
            danger: false,
        });
    }
    if has_workspace && has_editor {
        items.push(ProjectMenuItem::Action {
            action: ProjectMenuAction::OpenInEditor,
            icon: IconName::ExternalLink,
            label: "Open in Editor",
            checked: false,
            danger: false,
        });
    }
    if has_workspace {
        items.push(ProjectMenuItem::Action {
            action: ProjectMenuAction::OpenInFinder,
            icon: IconName::FolderOpen,
            label: "Open in Finder",
            checked: false,
            danger: false,
        });
    }
    if let Some(provider) = remote_provider {
        let label = match provider {
            GitProvider::Github => "Open on GitHub",
            GitProvider::Gitlab => "Open on GitLab",
        };
        items.push(ProjectMenuItem::Action {
            action: ProjectMenuAction::OpenRemoteRepo,
            icon: IconName::ExternalLink,
            label,
            checked: false,
            danger: false,
        });
    }
    if has_project_id {
        items.push(ProjectMenuItem::Action {
            action: ProjectMenuAction::Groups,
            icon: IconName::Layers,
            label: "Add group",
            checked: false,
            danger: false,
        });
    }
    items.push(ProjectMenuItem::Action {
        action: ProjectMenuAction::AutoApprove,
        icon: IconName::ShieldCheck,
        label: "Auto-Approve",
        checked: auto_approve_enabled,
        danger: false,
    });
    items.push(ProjectMenuItem::Divider);
    items.push(ProjectMenuItem::ColorRow);
    items.push(ProjectMenuItem::IconGrid);
    items.push(ProjectMenuItem::Divider);
    items.push(ProjectMenuItem::Action {
        action: ProjectMenuAction::Hide,
        icon: IconName::Trash,
        label: "Hide",
        checked: false,
        danger: true,
    });
    items
}

/// Clickable actions inside the sidebar group `…` menu (Go parity).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupMenuAction {
    NewSession,
    ManageSessions,
    RenameGroup,
    DeleteGroup,
}

/// One row of the sidebar group context menu.
#[derive(Debug, Clone, PartialEq)]
pub enum GroupMenuItem {
    Action {
        action: GroupMenuAction,
        icon: IconName,
        label: &'static str,
        danger: bool,
    },
    Divider,
}

/// Builds the group `…` menu model matching `DesktopSidebar.tsx`.
/// `New session` is included only when the parent project has a workspace path.
pub fn group_menu_model(has_workspace: bool) -> Vec<GroupMenuItem> {
    let mut items = Vec::new();
    if has_workspace {
        items.push(GroupMenuItem::Action {
            action: GroupMenuAction::NewSession,
            icon: IconName::Plus,
            label: "New session",
            danger: false,
        });
    }
    items.push(GroupMenuItem::Action {
        action: GroupMenuAction::ManageSessions,
        icon: IconName::Layers,
        label: "Manage sessions",
        danger: false,
    });
    items.push(GroupMenuItem::Action {
        action: GroupMenuAction::RenameGroup,
        icon: IconName::Pencil,
        label: "Rename group",
        danger: false,
    });
    items.push(GroupMenuItem::Divider);
    items.push(GroupMenuItem::Action {
        action: GroupMenuAction::DeleteGroup,
        icon: IconName::Trash,
        label: "Delete group",
        danger: true,
    });
    items
}

/// Lifecycle color token key resolved against [`ThemeTokens`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleColor {
    Active,
    OnHold,
    Complete,
    Dropped,
}

impl LifecycleColor {
    /// Maps the key onto the matching `lifecycle_*_ink` field of `ThemeTokens`.
    pub fn resolve(self, p: &ThemeTokens) -> Rgba {
        match self {
            Self::Active => p.lifecycle_active_ink,
            Self::OnHold => p.lifecycle_on_hold_ink,
            Self::Complete => p.lifecycle_complete_ink,
            Self::Dropped => p.lifecycle_dropped_ink,
        }
    }
}

/// Static display metadata for one `Status` sidebar row (spec §4.6.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LifecycleMeta {
    pub label: &'static str,
    pub icon: IconName,
    pub color_key: LifecycleColor,
}

/// English lifecycle row metadata: label + icon + token color key.
pub fn lifecycle_meta_en(state: SessionLifecycleState) -> LifecycleMeta {
    match state {
        SessionLifecycleState::Active => LifecycleMeta {
            label: "Active",
            icon: IconName::CircleDot,
            color_key: LifecycleColor::Active,
        },
        SessionLifecycleState::OnHold => LifecycleMeta {
            label: "On Hold",
            icon: IconName::PauseCircle,
            color_key: LifecycleColor::OnHold,
        },
        SessionLifecycleState::Complete => LifecycleMeta {
            label: "Complete",
            icon: IconName::CheckCircle,
            color_key: LifecycleColor::Complete,
        },
        SessionLifecycleState::Dropped => LifecycleMeta {
            label: "Dropped",
            icon: IconName::XCircle,
            color_key: LifecycleColor::Dropped,
        },
    }
}

// ===========================================================================
// Task 9 — Sidebar (Column 1) render + interaction (spec §4.5/§4.6)
// ===========================================================================

/// Target entity for the sidebar `…` context menu popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SidebarPopoverTarget {
    Project {
        project_name: String,
    },
    Group {
        project_name: String,
        project_id: String,
        group_id: String,
    },
}

/// State for the project/group `…` context menu, rendered as a root-level
/// overlay so it is never clipped by the sidebar scroll area (spec §4.4/§4.6).
#[derive(Debug, Clone)]
pub(crate) struct SidebarPopoverState {
    pub target: SidebarPopoverTarget,
    pub position: Point<Pixels>,
}

/// Estimated pixel height of the group menu for [`ui_kit::clamp_menu_position`].
fn group_menu_height_px(items: &[GroupMenuItem]) -> f32 {
    let mut height = 12.0f32;
    for item in items {
        height += match item {
            GroupMenuItem::Action { .. } => 32.0,
            GroupMenuItem::Divider => 10.0,
        };
    }
    height
}

/// Estimated pixel height of the project menu for [`ui_kit::clamp_menu_position`];
/// only used to decide whether the menu flips above the anchor. Values
/// deliberately overestimate the rendered rows so the menu bottom never lands
/// outside the viewport.
fn project_menu_height_px(items: &[ProjectMenuItem]) -> f32 {
    let mut height = 12.0f32; // menu p(4) top + bottom, padded
    for item in items {
        height += match item {
            ProjectMenuItem::Action { .. } => 32.0, // menu_item_row is exactly 30px
            ProjectMenuItem::Divider => 10.0,       // 1px + my(4)
            // "Color" caption + dot row + "None" row ≈ 90px rendered.
            ProjectMenuItem::ColorRow => 100.0,
            // "Icon" caption + 4 rows of 30px cells + gaps ≈ 170px rendered.
            ProjectMenuItem::IconGrid => 195.0,
        };
    }
    height
}

/// Small muted caption row inside the project menu ("Color" / "Icon").
fn project_menu_caption(text: &'static str, p: &ThemeTokens) -> Div {
    div()
        .w_full()
        .px(px(8.0))
        .pt(px(6.0))
        .pb(px(2.0))
        .text_size(px(11.0))
        .text_color(p.text_muted)
        .child(text)
}

fn sidebar_optional_count(count: usize) -> Option<usize> {
    (count > 0).then_some(count)
}

fn sidebar_count_text(count: usize, active: bool, p: &ThemeTokens) -> Div {
    let count_color = if active {
        p.text_secondary
    } else {
        p.text_muted
    };
    div()
        .flex_shrink_0()
        .font_family("Menlo")
        .text_size(px(11.0))
        .text_color(count_color)
        .child(count.to_string())
}

fn sidebar_shortcut_label(
    effective: &HashMap<ShortcutActionId, Option<String>>,
    action: ShortcutActionId,
) -> Option<String> {
    format_binding_mac(effective.get(&action).and_then(|opt| opt.as_deref()))
}

fn sidebar_trailing_with_shortcut(
    dot: Option<Rgba>,
    count: Option<usize>,
    text_label: Option<&str>,
    shortcut: Option<String>,
    active: bool,
    p: &ThemeTokens,
) -> Option<AnyElement> {
    if dot.is_none() && count.is_none() && text_label.is_none() && shortcut.is_none() {
        return None;
    }
    let mut wrap = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
    if let Some(color) = dot {
        wrap = wrap.child(ui_kit::status_dot(color, px(6.0)));
    }
    if let Some(n) = count {
        wrap = wrap.child(sidebar_count_text(n, active, p));
    } else if let Some(text) = text_label {
        wrap = wrap.child(
            div()
                .flex_shrink_0()
                .font_family("Menlo")
                .text_size(px(11.0))
                .text_color(if active {
                    p.text_secondary
                } else {
                    p.text_muted
                })
                .child(text.to_string()),
        );
    }
    if let Some(label) = shortcut {
        wrap = wrap.child(ui_kit::kbd_chip(label, p));
    }
    Some(wrap.into_any_element())
}

/// Keyboard-focusable row inside Column 1 (Sidebar), ordered top-to-bottom as rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarNavItem {
    Search,
    AllSessions,
    RunningSessions,
    RecentlyFinished,
    Features,
    Project {
        name: String,
    },
    Group {
        project_name: String,
        group_id: String,
    },
    Lifecycle(SessionLifecycleState),
    Label {
        label_id: String,
    },
}

/// Builds the ordered list of currently visible Sidebar rows for `↑`/`↓`/`j`/`k` navigation.
pub fn build_sidebar_nav_items(state: &WorkspaceState) -> Vec<SidebarNavItem> {
    let mut items = vec![
        SidebarNavItem::Search,
        SidebarNavItem::AllSessions,
        SidebarNavItem::RunningSessions,
        SidebarNavItem::RecentlyFinished,
        SidebarNavItem::Features,
    ];
    if !state
        .shell_layout
        .is_section_collapsed(SidebarSection::Projects)
    {
        for entry in state.project_entries() {
            items.push(SidebarNavItem::Project {
                name: entry.name.clone(),
            });
            let groups = state.groups_for_project_name(&entry.name);
            if !groups.is_empty() {
                let expand_key = project_expand_key(
                    state.resolve_project_id_for_name(&entry.name).as_deref(),
                    &entry.name,
                );
                if state.expanded_project_ids.contains(&expand_key) {
                    for grp in groups {
                        items.push(SidebarNavItem::Group {
                            project_name: entry.name.clone(),
                            group_id: grp.id.clone(),
                        });
                    }
                }
            }
        }
    }
    if !state
        .shell_layout
        .is_section_collapsed(SidebarSection::Status)
    {
        for (lc, _) in state.lifecycle_counts() {
            items.push(SidebarNavItem::Lifecycle(lc));
        }
    }
    if !state.snapshot.labels.is_empty()
        && !state
            .shell_layout
            .is_section_collapsed(SidebarSection::Labels)
    {
        for (label, _) in state.label_counts() {
            items.push(SidebarNavItem::Label {
                label_id: label.id.clone(),
            });
        }
    }
    items
}

/// Returns the Sidebar item that best matches the active view/filter state.
pub fn active_sidebar_nav_item(state: &WorkspaceState) -> SidebarNavItem {
    if state.chat_view_mode == ChatViewMode::Features {
        return SidebarNavItem::Features;
    }
    if let (Some(project), Some(group_id)) = (
        state.selected_project.as_ref(),
        state.selected_group_id.as_ref(),
    ) {
        return SidebarNavItem::Group {
            project_name: project.clone(),
            group_id: group_id.clone(),
        };
    }
    if let Some(project) = state.selected_project.as_ref() {
        return SidebarNavItem::Project {
            name: project.clone(),
        };
    }
    if let Some(lc) = state.selected_lifecycle {
        return SidebarNavItem::Lifecycle(lc);
    }
    if let Some(label_id) = state.selected_label_id.as_ref() {
        return SidebarNavItem::Label {
            label_id: label_id.clone(),
        };
    }
    match state.status_filter() {
        SessionStatusFilter::Running => SidebarNavItem::RunningSessions,
        SessionStatusFilter::RecentlyFinished => SidebarNavItem::RecentlyFinished,
        SessionStatusFilter::All => SidebarNavItem::AllSessions,
    }
}

/// Steps the highlighted Sidebar item forward (`delta > 0`) or backward (`delta < 0`) with wrap-around.
pub fn step_sidebar_nav_item(
    items: &[SidebarNavItem],
    current: Option<&SidebarNavItem>,
    delta: isize,
) -> Option<SidebarNavItem> {
    if items.is_empty() {
        return None;
    }
    let idx = current.and_then(|cur| items.iter().position(|item| item == cur));
    let next_idx = match idx {
        Some(i) => {
            let len = items.len() as isize;
            ((i as isize + delta).rem_euclid(len)) as usize
        }
        None => {
            if delta < 0 {
                items.len() - 1
            } else {
                0
            }
        }
    };
    items.get(next_idx).cloned()
}

fn sidebar_return_to_chat(state: &mut WorkspaceState) {
    if matches!(
        state.chat_view_mode,
        ChatViewMode::Workflows
            | ChatViewMode::PullRequests
            | ChatViewMode::Extensions
            | ChatViewMode::Features
    ) {
        state.set_chat_view_mode(ChatViewMode::Chat);
    }
}

/// True when a project or group scope filter is active — top-nav rows
/// (`All sessions`, `Running sessions`, `Recently finished`) stay highlighted
/// while narrowing with `Status` (lifecycle) or `Labels`.
fn sidebar_scope_filters_active_for(state: &WorkspaceState) -> bool {
    state.selected_project.is_some() || state.selected_group_id.is_some()
}

/// Switches the sidebar to `project`, clearing top-nav status and agent filters
/// so stale `Running` / `Recently finished` filters cannot hide project sessions.
fn sidebar_select_project(state: &mut WorkspaceState, project: String) {
    sidebar_return_to_chat(state);
    state.only_active = false;
    state.finished_only = false;
    state.selected_agent = None;
    state.select_project(Some(project));
}

/// Selects (or clears) a group under `project`, ensuring `selected_project`
/// matches the owning project and clearing top-nav status and agent filters.
fn sidebar_select_group(
    state: &mut WorkspaceState,
    project: String,
    target_group_id: Option<String>,
) {
    sidebar_return_to_chat(state);
    state.only_active = false;
    state.finished_only = false;
    state.selected_agent = None;
    let clean_project = project.trim();
    state.selected_project = (!clean_project.is_empty()).then(|| clean_project.to_string());
    state.select_group(target_group_id);
}

impl AgentDeskView {
    // ----- Column resize drag (spec §4.5) -----

    /// Persists `state.shell_layout` to `state.db`; write errors only log.
    pub(crate) fn persist_shell_layout(&self) {
        if let Err(err) = shell_layout::save_shell_layout(
            self.settings_store.as_deref(),
            &self.state.shell_layout,
        ) {
            eprintln!("agent-desk: {err}");
        }
    }

    /// `on_mouse_down` on a column resize handle: double-click resets the
    /// column width to its default, single click starts a drag. Ignored while
    /// another column drag is already active.
    pub(crate) fn on_column_resize_down(
        &mut self,
        column: ResizeColumn,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if self.column_drag.is_some() {
            return;
        }
        if event.click_count >= 2 {
            self.state.shell_layout.reset_width(column);
            self.persist_shell_layout();
            cx.notify();
            return;
        }
        let start_width = match column {
            ResizeColumn::Sidebar => self.state.shell_layout.sidebar_width,
            ResizeColumn::Inbox => self.state.shell_layout.inbox_width,
        };
        self.column_drag = Some(ColumnResizeDrag {
            column,
            start_x: f32::from(event.position.x),
            start_width,
        });
        cx.notify();
    }

    /// Applies an in-progress column drag to the current pointer x.
    /// Returns `true` when a drag was active.
    pub(crate) fn on_column_drag_move(&mut self, current_x: f32, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.column_drag else {
            return false;
        };
        self.state.shell_layout = self.state.shell_layout.apply_resize_drag(&drag, current_x);
        cx.notify();
        true
    }

    /// Ends the column drag (mouse up / mouse up out) and persists the layout.
    pub(crate) fn finish_column_drag(&mut self, cx: &mut Context<Self>) {
        if self.column_drag.take().is_some() {
            self.persist_shell_layout();
            cx.notify();
        }
    }

    // ----- Sidebar popover (project `…` menu) -----

    pub(crate) fn open_sidebar_project_menu(
        &mut self,
        project_name: String,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_inbox_overlays(cx);
        self.state.close_header_popover();
        self.handle_close_composer_pickers(cx);
        self.menu_nav_index = None;
        self.sidebar_popover = Some(SidebarPopoverState {
            target: SidebarPopoverTarget::Project {
                project_name: project_name.clone(),
            },
            position,
        });
        if let Some(workspace) = self.sidebar_project_workspace_path(&project_name)
            && !self.sidebar_project_remote_cache.contains_key(&workspace)
        {
            self.fetch_sidebar_project_origin_remote(workspace, cx);
        }
        window.focus(&self.focus_handle);
        cx.notify();
    }

    fn fetch_sidebar_project_origin_remote(&mut self, workspace: String, cx: &mut Context<Self>) {
        // Insert placeholder so rapid re-opens don't spawn duplicate git calls.
        self.sidebar_project_remote_cache
            .insert(workspace.clone(), None);
        let ws_bg = workspace.clone();
        cx.spawn(async move |this, cx| {
            let origin = cx
                .background_executor()
                .spawn(async move {
                    let output = Command::new("git")
                        .args(["-C", &ws_bg, "remote", "get-url", "origin"])
                        .env("GIT_TERMINAL_PROMPT", "0")
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .output()
                        .ok()?;
                    if !output.status.success() {
                        return None;
                    }
                    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    (!text.is_empty()).then_some(text)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let changed = view.sidebar_project_remote_cache.get(&workspace) != Some(&origin);
                view.sidebar_project_remote_cache.insert(workspace, origin);
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn open_sidebar_group_menu(
        &mut self,
        project_name: String,
        project_id: String,
        group_id: String,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_inbox_overlays(cx);
        self.state.close_header_popover();
        self.handle_close_composer_pickers(cx);
        self.menu_nav_index = None;
        self.sidebar_popover = Some(SidebarPopoverState {
            target: SidebarPopoverTarget::Group {
                project_name,
                project_id,
                group_id,
            },
            position,
        });
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn close_sidebar_popover(&mut self, cx: &mut Context<Self>) {
        if self.sidebar_popover.take().is_some() {
            self.menu_nav_index = None;
            cx.notify();
        }
    }

    // ----- Project appearance -----

    fn persist_project_appearance(&self) {
        if let Err(err) = save_project_appearance(
            self.settings_store.as_deref(),
            &self.state.project_appearance,
        ) {
            eprintln!("agent-desk: {err}");
        }
    }

    /// Sets (or clears with `None`) a project's color override. Only the 8
    /// valid label color names are accepted; anything else is ignored.
    pub(crate) fn set_project_color(
        &mut self,
        project_name: &str,
        color: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let key = normalize_project_key(project_name);
        if key.is_empty() {
            return;
        }
        match color {
            Some(raw) => {
                let normalized = raw.trim().to_lowercase();
                let Some(valid) = VALID_LABEL_COLORS
                    .iter()
                    .copied()
                    .find(|candidate| *candidate == normalized)
                else {
                    return;
                };
                self.state
                    .project_appearance
                    .colors
                    .insert(key, valid.to_string());
            }
            None => {
                self.state.project_appearance.colors.remove(&key);
            }
        }
        self.persist_project_appearance();
        cx.notify();
    }

    /// Sets a project's icon override. Only the 16 `PROJECT_ICON_ORDER` names
    /// are accepted; anything else is ignored.
    pub(crate) fn set_project_icon(
        &mut self,
        project_name: &str,
        icon_name: &str,
        cx: &mut Context<Self>,
    ) {
        let key = normalize_project_key(project_name);
        if key.is_empty() {
            return;
        }
        let normalized = icon_name.trim();
        let Some((canonical, _)) = PROJECT_ICON_ORDER
            .iter()
            .find(|(name, _)| *name == normalized)
        else {
            return;
        };
        self.state
            .project_appearance
            .icons
            .insert(key, (*canonical).to_string());
        self.persist_project_appearance();
        cx.notify();
    }

    pub(crate) fn clear_project_icon(&mut self, project_name: &str, cx: &mut Context<Self>) {
        let key = normalize_project_key(project_name);
        if key.is_empty() {
            return;
        }
        if self.state.project_appearance.icons.remove(&key).is_some() {
            self.persist_project_appearance();
            cx.notify();
        }
    }

    // ----- Sidebar section / nav handlers -----

    pub(crate) fn sidebar_toggle_section(
        &mut self,
        section: SidebarSection,
        cx: &mut Context<Self>,
    ) {
        self.state.shell_layout.toggle_section(section);
        self.persist_shell_layout();
        cx.notify();
    }

    fn persist_expanded_projects(&self) {
        if let Err(err) = save_expanded_project_keys(
            self.settings_store.as_deref(),
            &self.state.expanded_project_ids,
        ) {
            eprintln!("agent-desk: {err}");
        }
    }

    /// Persists the expanded/collapsed state for a project's nested group list.
    fn set_project_expanded(&mut self, project_name: &str, expanded: bool) {
        let key = project_expand_key(
            self.state
                .resolve_project_id_for_name(project_name)
                .as_deref(),
            project_name,
        );
        if key.is_empty() {
            return;
        }
        let changed = if expanded {
            self.state.expanded_project_ids.insert(key)
        } else {
            self.state.expanded_project_ids.remove(&key)
        };
        if changed {
            self.persist_expanded_projects();
        }
    }

    /// Reveals (and persists) the project containing `project_name` so its
    /// nested group list is visible (Go expands on `openProject` with groupId).
    pub(crate) fn sidebar_reveal_group_project(
        &mut self,
        project_name: &str,
        cx: &mut Context<Self>,
    ) {
        let key = project_expand_key(
            self.state
                .resolve_project_id_for_name(project_name)
                .as_deref(),
            project_name,
        );
        if key.is_empty() {
            return;
        }
        if self.state.expanded_project_ids.insert(key) {
            self.persist_expanded_projects();
            cx.notify();
        }
    }

    /// True when a project or group scope filter is active — the top-nav rows
    /// only highlight when no project/group scope narrows the list.
    fn sidebar_scope_filters_active(&self) -> bool {
        sidebar_scope_filters_active_for(&self.state)
    }

    /// "All sessions": back to Chat view (from Workflows/PR/Extensions),
    /// clears every filter, then selects the default session.
    pub(crate) fn sidebar_nav_select_all(&mut self, cx: &mut Context<Self>) {
        self.close_inbox_overlays(cx);
        self.update_selection_and_notify(cx, |state| {
            sidebar_return_to_chat(state);
            state.clear_filters();
        });
    }

    /// "Running sessions" / "Recently finished": same reset as All sessions
    /// plus the requested status filter (the Go `resetHomeFilters` +
    /// `setHomeStatusFilter` behavior).
    pub(crate) fn sidebar_nav_status_filter(
        &mut self,
        filter: SessionStatusFilter,
        cx: &mut Context<Self>,
    ) {
        self.close_inbox_overlays(cx);
        self.update_selection_and_notify(cx, |state| {
            sidebar_return_to_chat(state);
            state.clear_filters();
            state.set_status_filter(filter);
        });
    }

    fn is_sidebar_item_kb_focused(&self, item: &SidebarNavItem) -> bool {
        self.focused_column == Some(shell_layout::FocusedColumn::Sidebar)
            && self.sidebar_nav_item.as_ref() == Some(item)
    }

    pub(crate) fn activate_sidebar_nav_item(
        &mut self,
        item: SidebarNavItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match item {
            SidebarNavItem::Search => {
                self.open_spotlight_modal(window, cx);
            }
            SidebarNavItem::AllSessions => {
                self.sidebar_nav_select_all(cx);
            }
            SidebarNavItem::RunningSessions => {
                self.sidebar_nav_status_filter(SessionStatusFilter::Running, cx);
            }
            SidebarNavItem::RecentlyFinished => {
                self.sidebar_nav_status_filter(SessionStatusFilter::RecentlyFinished, cx);
            }
            SidebarNavItem::Features => {
                self.handle_open_features(None, window, cx);
            }
            SidebarNavItem::Project { name } => {
                let is_row_active = self
                    .state
                    .selected_project
                    .as_deref()
                    .is_some_and(|sel| sel.trim().eq_ignore_ascii_case(name.trim()))
                    && self.state.chat_view_mode == ChatViewMode::Chat
                    && self.state.selected_group_id.is_none();
                let has_groups = !self.state.groups_for_project_name(&name).is_empty();
                let expand_key = project_expand_key(
                    self.state.resolve_project_id_for_name(&name).as_deref(),
                    &name,
                );
                let is_expanded =
                    has_groups && self.state.expanded_project_ids.contains(&expand_key);
                self.close_inbox_overlays(cx);
                if has_groups {
                    let next_expanded =
                        next_project_expanded_on_click(true, is_row_active, is_expanded);
                    self.set_project_expanded(&name, next_expanded);
                }
                self.update_selection_and_notify(cx, move |state| {
                    sidebar_select_project(state, name);
                });
            }
            SidebarNavItem::Group {
                project_name,
                group_id,
            } => {
                let g_active = self.state.selected_group_id.as_deref() == Some(group_id.as_str())
                    && self.state.chat_view_mode == ChatViewMode::Chat;
                let target_gid = (!g_active).then_some(group_id);
                self.close_inbox_overlays(cx);
                self.update_selection_and_notify(cx, move |state| {
                    sidebar_select_group(state, project_name, target_gid);
                });
            }
            SidebarNavItem::Lifecycle(lc) => {
                self.close_inbox_overlays(cx);
                self.update_selection_and_notify(cx, move |state| {
                    sidebar_return_to_chat(state);
                    state.toggle_lifecycle(lc);
                });
            }
            SidebarNavItem::Label { label_id } => {
                self.close_inbox_overlays(cx);
                self.update_selection_and_notify(cx, move |state| {
                    sidebar_return_to_chat(state);
                    state.toggle_label(label_id);
                });
            }
        }
    }

    // ----- Sidebar render -----

    /// Renders Column 1 (the new English sidebar). Only called while the
    /// sidebar is expanded; `sidebar_w` is the effective width computed by
    /// the root render from `ShellLayout::effective_widths`.
    pub(crate) fn render_sidebar(
        &self,
        sidebar_w: f32,
        now_ms: i64,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let is_focused = self.focused_column == Some(shell_layout::FocusedColumn::Sidebar);
        div()
            .relative()
            .w(px(sidebar_w))
            .h_full()
            .flex_shrink_0()
            .bg(p.bg_deep)
            .flex()
            .flex_col()
            .text_color(p.text_primary)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.focused_column.take().is_some()
                        || this.sidebar_nav_item.take().is_some()
                    {
                        cx.notify();
                    }
                }),
            )
            .child(self.render_sidebar_scroll(now_ms, cx, p))
            .when(is_focused, |el| el.child(ui_kit::column_focus_bar(p)))
    }

    /// Scrollable nav + collapsible sections + tools group (spec §4.6.3–4.6.8).
    fn render_sidebar_scroll(
        &self,
        now_ms: i64,
        cx: &mut Context<Self>,
        p: &ThemeTokens,
    ) -> Stateful<Div> {
        let scope_filtered = self.sidebar_scope_filters_active();
        let status_filter = self.state.status_filter();
        let effective_shortcuts = resolve_effective_bindings(&self.state.shortcut_overrides);

        // --- Top nav: Search / All / Running / Recently finished ---
        let search_row = ui_kit::with_menu_focus_highlight(
            ui_kit::sidebar_row(
                "sidebar-nav-search",
                Some(ui_kit::SidebarRowLeading::Icon {
                    name: IconName::Search,
                    accent: None,
                }),
                "Search",
                None,
                self.state.active_modal == ActiveModal::Spotlight,
                sidebar_shortcut_label(&effective_shortcuts, ShortcutActionId::OpenSpotlight)
                    .map(|label| ui_kit::kbd_chip(label, p).into_any_element()),
                p,
            ),
            self.is_sidebar_item_kb_focused(&SidebarNavItem::Search),
            p,
        )
        .on_click(cx.listener(|this, _event, window, cx| {
            this.open_spotlight_modal(window, cx);
        }));

        let all_active = status_filter == SessionStatusFilter::All
            && !scope_filtered
            && self.state.chat_view_mode == ChatViewMode::Chat;
        let all_row = ui_kit::with_menu_focus_highlight(
            ui_kit::sidebar_row(
                "sidebar-nav-all",
                Some(ui_kit::SidebarRowLeading::Icon {
                    name: IconName::MessageSquare,
                    accent: None,
                }),
                "All sessions",
                Some(self.state.snapshot.sessions.len()),
                all_active,
                None,
                p,
            ),
            self.is_sidebar_item_kb_focused(&SidebarNavItem::AllSessions),
            p,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.sidebar_nav_select_all(cx);
        }));

        let running_count = self.state.running_session_count();
        let waiting_count = self
            .state
            .snapshot
            .sessions
            .iter()
            .filter(|session| {
                self.state.effective_session_status(session) == SessionStatus::WaitingPermission
            })
            .count();
        let running_active = status_filter == SessionStatusFilter::Running
            && !scope_filtered
            && self.state.chat_view_mode == ChatViewMode::Chat;
        let running_dot = (running_count > 0).then_some(if waiting_count > 0 {
            p.accent_amber
        } else {
            p.status_positive
        });
        let (running_count_arg, running_trailing) = if running_count > 0 {
            (
                None,
                sidebar_trailing_with_shortcut(
                    running_dot,
                    Some(running_count),
                    None,
                    None,
                    running_active,
                    p,
                ),
            )
        } else {
            (Some(0), None)
        };
        let running_row = ui_kit::with_menu_focus_highlight(
            ui_kit::sidebar_row(
                "sidebar-nav-running",
                Some(ui_kit::SidebarRowLeading::Icon {
                    name: IconName::Activity,
                    accent: None,
                }),
                "Running sessions",
                running_count_arg,
                running_active,
                running_trailing,
                p,
            ),
            self.is_sidebar_item_kb_focused(&SidebarNavItem::RunningSessions),
            p,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.sidebar_nav_status_filter(SessionStatusFilter::Running, cx);
        }));

        let finished_count = self.state.recently_finished_count(now_ms);
        let finished_active = status_filter == SessionStatusFilter::RecentlyFinished
            && !scope_filtered
            && self.state.chat_view_mode == ChatViewMode::Chat;
        let has_unread_finished = self.state.has_unread_recently_finished(now_ms);
        let (finished_count_arg, finished_trailing) = if has_unread_finished {
            (
                None,
                sidebar_trailing_with_shortcut(
                    Some(p.status_positive),
                    Some(finished_count),
                    None,
                    None,
                    finished_active,
                    p,
                ),
            )
        } else {
            (Some(finished_count), None)
        };
        let finished_row = ui_kit::with_menu_focus_highlight(
            ui_kit::sidebar_row(
                "sidebar-nav-finished",
                Some(ui_kit::SidebarRowLeading::Icon {
                    name: IconName::Clock,
                    accent: None,
                }),
                "Recently finished",
                finished_count_arg,
                finished_active,
                finished_trailing,
                p,
            ),
            self.is_sidebar_item_kb_focused(&SidebarNavItem::RecentlyFinished),
            p,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.sidebar_nav_status_filter(SessionStatusFilter::RecentlyFinished, cx);
        }));

        let feat_summary =
            crate::feature_state::top_bar_feature_indicators(&self.state.features.features);
        let features_active = self.state.chat_view_mode == ChatViewMode::Features;
        let (feat_dot, feat_count) = if feat_summary.has_waiting_confirm {
            (
                Some(p.accent_amber),
                sidebar_optional_count(feat_summary.active_count),
            )
        } else if self.state.features.offline_unavailable {
            (
                Some(p.text_muted),
                sidebar_optional_count(feat_summary.active_count),
            )
        } else if feat_summary.has_running {
            (
                Some(p.status_positive),
                sidebar_optional_count(feat_summary.active_count),
            )
        } else {
            (None, sidebar_optional_count(feat_summary.active_count))
        };
        let feat_trailing = sidebar_trailing_with_shortcut(
            feat_dot,
            feat_count,
            None,
            sidebar_shortcut_label(&effective_shortcuts, ShortcutActionId::OpenFeatures),
            features_active,
            p,
        );
        let features_row = ui_kit::with_menu_focus_highlight(
            ui_kit::sidebar_row(
                "sidebar-nav-features",
                Some(ui_kit::SidebarRowLeading::Icon {
                    name: IconName::Layers,
                    accent: None,
                }),
                "Features",
                None,
                features_active,
                feat_trailing,
                p,
            ),
            self.is_sidebar_item_kb_focused(&SidebarNavItem::Features),
            p,
        )
        .on_click(cx.listener(|this, _event, window, cx| {
            this.handle_open_features(None, window, cx);
        }));

        let mut content = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(2.0))
            .child(search_row)
            .child(all_row)
            .child(running_row)
            .child(finished_row)
            .child(features_row)
            .child(self.render_sidebar_projects_section(cx, p))
            .child(self.render_sidebar_status_section(cx, p));
        if !self.state.snapshot.labels.is_empty() {
            content = content.child(self.render_sidebar_labels_section(cx, p));
        }

        div()
            .id("sidebar-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.sidebar_scroll)
            .px(px(10.0))
            .pt(px(8.0))
            .pb(px(6.0))
            .child(content)
    }

    /// Collapsible `Projects` section with `+` add button and per-project `…`
    /// menu (spec §4.6.4).
    fn render_sidebar_projects_section(&self, cx: &mut Context<Self>, p: &ThemeTokens) -> Div {
        let collapsed = self
            .state
            .shell_layout
            .is_section_collapsed(SidebarSection::Projects);
        let projects = self.state.project_entries();
        let meta = if collapsed && !projects.is_empty() {
            Some(SharedString::from(projects.len().to_string()))
        } else {
            None
        };
        let add_button = ui_kit::with_tooltip(
            ui_kit::icon_button(
                "sidebar-projects-add",
                IconName::Plus,
                px(22.0),
                px(13.0),
                false,
                p,
            ),
            "Add or import project",
            p,
        )
        .on_click(cx.listener(|this, _event, window, cx| {
            cx.stop_propagation();
            this.open_project_manager_modal(ProjectManagerTab::ImportLocal, window, cx);
        }));
        let header = ui_kit::section_header(
            "sidebar-section-projects",
            "Projects",
            collapsed,
            meta,
            Some(add_button.into_any_element()),
            p,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.sidebar_toggle_section(SidebarSection::Projects, cx);
        }));

        let mut section = div().flex().flex_col().w_full().child(header);
        if !collapsed {
            section = section.child(crate::motion::with_overlay_enter(
                self.render_sidebar_project_rows(cx, p),
                "anim-sidebar-section-projects",
            ));
        }
        section
    }

    /// Project rows + group subtrees for expanded projects, matching Go
    /// `DesktopSidebar.tsx` (no `Groups` sub-header).
    fn render_sidebar_project_rows(&self, cx: &mut Context<Self>, p: &ThemeTokens) -> Div {
        let projects = self.state.project_entries();
        let selected_key = self
            .state
            .selected_project
            .as_deref()
            .map(|name| name.trim().to_lowercase());
        let group_stats = group_row_stats(&self.state);
        let project_statuses = project_row_statuses(&self.state);
        let mut list = div().flex().flex_col().w_full();

        if projects.is_empty() {
            let add_button = div()
                .id("sidebar-projects-empty-add")
                .w_full()
                .min_h(px(34.0))
                .px(px(12.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(p.border_hairline)
                .flex()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .cursor_pointer()
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_secondary)
                .hover(|style| style.bg(ui_kit::sidebar_row_bg(false, true, p)))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.open_project_manager_modal(ProjectManagerTab::ImportLocal, window, cx);
                }))
                .child(icon(IconName::Plus, p.text_muted, px(14.0)))
                .child("Add project");
            return list.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(8.0))
                    .px(px(8.0))
                    .py(px(6.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(p.text_muted)
                            .child("No projects yet"),
                    )
                    .child(add_button),
            );
        }

        for (idx, entry) in projects.iter().enumerate() {
            let name_key = entry.name.trim().to_lowercase();
            let is_selected = selected_key.as_deref() == Some(name_key.as_str());
            let is_row_active = is_selected
                && self.state.chat_view_mode == ChatViewMode::Chat
                && self.state.selected_group_id.is_none();
            let groups = self.state.groups_for_project_name(&entry.name);
            let has_groups = !groups.is_empty();
            let expand_key = project_expand_key(
                self.state
                    .resolve_project_id_for_name(&entry.name)
                    .as_deref(),
                &entry.name,
            );
            let is_expanded = has_groups && self.state.expanded_project_ids.contains(&expand_key);
            let icon_name = project_row_icon(
                &self.state.project_appearance,
                &entry.name,
                has_groups,
                is_expanded,
            );
            let accent = project_color_name(&self.state.project_appearance, &entry.name)
                .map(|color| theme::label_color_tokens(color, self.state.theme.mode).dot);

            let row_id = ElementId::named_usize("sidebar-project", idx);
            let hover_group = SharedString::from(format!("sidebar-project-hover-{idx}"));
            let is_menu_open = self.sidebar_popover.as_ref().is_some_and(|pop| {
                matches!(
                    &pop.target,
                    SidebarPopoverTarget::Project { project_name }
                        if project_name.eq_ignore_ascii_case(&entry.name)
                )
            });
            let menu_name = entry.name.clone();
            let more_button = ui_kit::with_tooltip(
                ui_kit::icon_button(
                    ElementId::named_usize("sidebar-project-menu", idx),
                    IconName::MoreHorizontal,
                    px(22.0),
                    px(14.0),
                    is_menu_open,
                    p,
                ),
                "Project actions",
                p,
            )
            .opacity(if is_menu_open { 1.0 } else { 0.0 })
            .group_hover(hover_group.clone(), |style| style.opacity(1.0))
            .absolute()
            .right(px(5.0))
            .top(px(5.0))
            .on_click(cx.listener(
                move |this, event: &gpui::ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_sidebar_project_menu(menu_name.clone(), event.position(), window, cx);
                },
            ));

            let auto_approve_on =
                is_project_auto_approve_enabled(&self.state.auto_approve.projects, &entry.name);
            let trailing_opacity = if is_menu_open { 0.0 } else { 1.0 };
            let mut trailing = div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .flex_shrink_0()
                .opacity(trailing_opacity);
            if !is_menu_open {
                trailing = trailing.group_hover(hover_group.clone(), |style| style.opacity(0.0));
            }
            if auto_approve_on {
                trailing =
                    trailing.child(icon(IconName::ShieldCheck, p.status_positive_ink, px(12.0)));
            }
            if let Some(status) = project_statuses.get(&name_key) {
                let color = match status {
                    ProjectRowStatus::Waiting => p.accent_amber,
                    ProjectRowStatus::Running => p.status_positive,
                };
                trailing = trailing.child(ui_kit::status_dot(color, px(6.0)));
            }
            trailing = trailing.child(sidebar_count_text(entry.session_count, is_row_active, p));

            let select_name = entry.name.clone();
            let kb_focused = self.is_sidebar_item_kb_focused(&SidebarNavItem::Project {
                name: entry.name.clone(),
            });
            let row = ui_kit::with_menu_focus_highlight(
                ui_kit::sidebar_row(
                    row_id,
                    Some(ui_kit::SidebarRowLeading::Icon {
                        name: icon_name,
                        accent,
                    }),
                    entry.name.clone(),
                    None,
                    is_row_active,
                    Some(trailing.into_any_element()),
                    p,
                ),
                kb_focused,
                p,
            )
            .on_click(cx.listener(move |this, _event, _window, cx| {
                let project = select_name.clone();
                this.close_inbox_overlays(cx);
                if has_groups {
                    let next_expanded =
                        next_project_expanded_on_click(true, is_row_active, is_expanded);
                    this.set_project_expanded(&project, next_expanded);
                }
                this.update_selection_and_notify(cx, move |state| {
                    sidebar_select_project(state, project);
                });
            }));
            let ctx_name = entry.name.clone();
            let row = div()
                .group(hover_group)
                .relative()
                .w_full()
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_sidebar_project_menu(
                            ctx_name.clone(),
                            event.position,
                            window,
                            cx,
                        );
                    }),
                )
                .child(row)
                .child(more_button);

            list = list.child(row);

            if is_expanded {
                list = list.child(self.render_sidebar_project_groups(
                    &entry.name,
                    &group_stats,
                    cx,
                    p,
                ));
            }
        }
        list
    }

    /// Nested group list for an expanded project (Go `.sidebar-group-list`):
    /// indented with a left hairline, group rows without a leading dot,
    /// trailing status dot + thread count + hover-revealed `…` menu.
    fn render_sidebar_project_groups(
        &self,
        project_name: &str,
        group_stats: &HashMap<String, GroupRowStats>,
        cx: &mut Context<Self>,
        p: &ThemeTokens,
    ) -> Div {
        let groups = self.state.groups_for_project_name(project_name);
        let mut tree = div()
            .ml(px(16.0))
            .pl(px(8.0))
            .mt(px(1.0))
            .mb(px(3.0))
            .border_l_1()
            .border_color(p.border_hairline)
            .flex()
            .flex_col()
            .gap(px(1.0));

        let fallback_project_id = self
            .state
            .resolve_project_id_for_name(project_name)
            .unwrap_or_else(|| format!("inferred:{}", normalize_project_key(project_name)));

        for grp in groups {
            let g_active = self.state.selected_group_id.as_deref() == Some(grp.id.as_str())
                && self.state.chat_view_mode == ChatViewMode::Chat;
            let stats = group_stats.get(&grp.id).copied().unwrap_or_default();
            let gid = grp.id.clone();
            let row_id = ElementId::from(SharedString::from(format!("sidebar-group-{}", grp.id)));
            let hover_group = SharedString::from(format!("sidebar-group-hover-{}", grp.id));
            let is_menu_open = self.sidebar_popover.as_ref().is_some_and(|pop| {
                matches!(
                    &pop.target,
                    SidebarPopoverTarget::Group { group_id, .. } if group_id == &grp.id
                )
            });
            let menu_project_name = project_name.to_string();
            let menu_project_id = if !grp.project_id.trim().is_empty() {
                grp.project_id.clone()
            } else {
                fallback_project_id.clone()
            };
            let menu_group_id = grp.id.clone();
            let more_button = ui_kit::with_tooltip(
                ui_kit::icon_button(
                    ElementId::from(SharedString::from(format!("sidebar-group-menu-{}", grp.id))),
                    IconName::MoreHorizontal,
                    px(22.0),
                    px(14.0),
                    is_menu_open,
                    p,
                ),
                "Group actions",
                p,
            )
            .opacity(if is_menu_open { 1.0 } else { 0.0 })
            .group_hover(hover_group.clone(), |style| style.opacity(1.0))
            .absolute()
            .right(px(5.0))
            .top(px(5.0))
            .on_click(cx.listener(
                move |this, event: &gpui::ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_sidebar_group_menu(
                        menu_project_name.clone(),
                        menu_project_id.clone(),
                        menu_group_id.clone(),
                        event.position(),
                        window,
                        cx,
                    );
                },
            ));

            let trailing_opacity = if is_menu_open { 0.0 } else { 1.0 };
            let mut trailing = div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .flex_shrink_0()
                .opacity(trailing_opacity);
            if !is_menu_open {
                trailing = trailing.group_hover(hover_group.clone(), |style| style.opacity(0.0));
            }
            if stats.has_waiting {
                trailing = trailing.child(ui_kit::status_dot(p.accent_amber, px(6.0)));
            } else if stats.has_running {
                trailing = trailing.child(ui_kit::status_dot(p.status_positive, px(6.0)));
            }
            trailing = trailing.child(sidebar_count_text(stats.thread_count, g_active, p));

            let select_project_name = project_name.to_string();
            let kb_focused = self.is_sidebar_item_kb_focused(&SidebarNavItem::Group {
                project_name: project_name.to_string(),
                group_id: grp.id.clone(),
            });
            let group_row = ui_kit::with_menu_focus_highlight(
                ui_kit::sidebar_row(
                    row_id,
                    None,
                    grp.name.clone(),
                    None,
                    g_active,
                    Some(trailing.into_any_element()),
                    p,
                ),
                kb_focused,
                p,
            )
            .on_click(cx.listener(move |this, _event, _window, cx| {
                let target_gid = (!g_active).then(|| gid.clone());
                let target_project = select_project_name.clone();
                this.close_inbox_overlays(cx);
                this.update_selection_and_notify(cx, move |state| {
                    sidebar_select_group(state, target_project, target_gid);
                });
            }));
            let ctx_project_name = project_name.to_string();
            let ctx_project_id = if !grp.project_id.trim().is_empty() {
                grp.project_id.clone()
            } else {
                fallback_project_id.clone()
            };
            let ctx_group_id = grp.id.clone();
            tree = tree.child(
                div()
                    .group(hover_group)
                    .relative()
                    .w_full()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_sidebar_group_menu(
                                ctx_project_name.clone(),
                                ctx_project_id.clone(),
                                ctx_group_id.clone(),
                                event.position,
                                window,
                                cx,
                            );
                        }),
                    )
                    .child(group_row)
                    .child(more_button),
            );
        }
        tree
    }

    /// Collapsible `Status` section: 4 lifecycle rows + `Clear` action
    /// (spec §4.6.5).
    fn render_sidebar_status_section(&self, cx: &mut Context<Self>, p: &ThemeTokens) -> Div {
        let collapsed = self
            .state
            .shell_layout
            .is_section_collapsed(SidebarSection::Status);
        let selected = self.state.selected_lifecycle;
        let meta = if collapsed && selected.is_some() {
            Some(SharedString::from("1"))
        } else {
            None
        };
        let clear_action = selected.map(|_| {
            div()
                .id("sidebar-status-clear")
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .text_size(px(11.0))
                .text_color(p.text_muted)
                .hover(|style| style.text_color(p.text_primary))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    cx.stop_propagation();
                    this.close_inbox_overlays(cx);
                    this.update_selection_and_notify(cx, |state| {
                        sidebar_return_to_chat(state);
                        state.selected_lifecycle = None;
                        state.reset_visible_recent_count();
                        state.select_default_session();
                    });
                }))
                .child("Clear")
                .into_any_element()
        });
        let header = ui_kit::section_header(
            "sidebar-section-status",
            "Status",
            collapsed,
            meta,
            clear_action,
            p,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.sidebar_toggle_section(SidebarSection::Status, cx);
        }));

        let mut section = div().flex().flex_col().w_full().child(header);
        if !collapsed {
            let mut body = div().flex().flex_col().w_full();
            for (idx, (lc, count)) in self.state.lifecycle_counts().into_iter().enumerate() {
                let meta = lifecycle_meta_en(lc);
                let color = meta.color_key.resolve(p);
                let is_selected =
                    selected == Some(lc) && self.state.chat_view_mode == ChatViewMode::Chat;
                let kb_focused = self.is_sidebar_item_kb_focused(&SidebarNavItem::Lifecycle(lc));
                body = body.child(
                    ui_kit::with_menu_focus_highlight(
                        ui_kit::sidebar_row(
                            ElementId::named_usize("sidebar-lifecycle", idx),
                            Some(ui_kit::SidebarRowLeading::Icon {
                                name: meta.icon,
                                accent: Some(color),
                            }),
                            meta.label,
                            sidebar_optional_count(count),
                            is_selected,
                            None,
                            p,
                        ),
                        kb_focused,
                        p,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.close_inbox_overlays(cx);
                        this.update_selection_and_notify(cx, move |state| {
                            sidebar_return_to_chat(state);
                            state.toggle_lifecycle(lc);
                        });
                    })),
                );
            }
            section = section.child(crate::motion::with_overlay_enter(
                body,
                "anim-sidebar-section-status",
            ));
        }
        section
    }

    /// Collapsible `Labels` section with `Clear` action when a label filter is
    /// active (Go `DesktopSidebar.tsx`). The section itself is only rendered
    /// when at least one label exists.
    fn render_sidebar_labels_section(&self, cx: &mut Context<Self>, p: &ThemeTokens) -> Div {
        let collapsed = self
            .state
            .shell_layout
            .is_section_collapsed(SidebarSection::Labels);
        let active_label_id = self.state.selected_label_id.clone();
        let clear_action = active_label_id.is_some().then(|| {
            div()
                .id("sidebar-labels-clear")
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .text_size(px(11.0))
                .text_color(p.text_muted)
                .hover(|style| style.text_color(p.text_primary))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    cx.stop_propagation();
                    this.close_inbox_overlays(cx);
                    this.update_selection_and_notify(cx, |state| {
                        sidebar_return_to_chat(state);
                        state.selected_label_id = None;
                        state.reset_visible_recent_count();
                        state.select_default_session();
                    });
                }))
                .child("Clear")
                .into_any_element()
        });
        let meta = if collapsed {
            if active_label_id.is_some() {
                Some(SharedString::from("1"))
            } else {
                Some(SharedString::from(
                    self.state.snapshot.labels.len().to_string(),
                ))
            }
        } else {
            None
        };
        let header = ui_kit::section_header(
            "sidebar-section-labels",
            "Labels",
            collapsed,
            meta,
            clear_action,
            p,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.sidebar_toggle_section(SidebarSection::Labels, cx);
        }));

        let mut section = div().flex().flex_col().w_full().child(header);
        if !collapsed {
            let labels = self.state.label_counts();
            let mut body = div().flex().flex_col().w_full();
            if labels.is_empty() {
                body = body.child(
                    div()
                        .px(px(10.0))
                        .py(px(4.0))
                        .text_size(px(12.0))
                        .text_color(p.text_muted)
                        .child("No labels"),
                );
            } else {
                for (idx, (label, count)) in labels.iter().enumerate() {
                    let is_selected = self.state.selected_label_id.as_deref()
                        == Some(label.id.as_str())
                        && self.state.chat_view_mode == ChatViewMode::Chat;
                    let label_id = label.id.clone();
                    let dot_color =
                        theme::label_color_tokens(&label.color, self.state.theme.mode).dot;
                    let kb_focused = self.is_sidebar_item_kb_focused(&SidebarNavItem::Label {
                        label_id: label.id.clone(),
                    });
                    body = body.child(
                        ui_kit::with_menu_focus_highlight(
                            ui_kit::sidebar_row(
                                ElementId::named_usize("sidebar-label", idx),
                                Some(ui_kit::SidebarRowLeading::Dot(dot_color)),
                                label.name.clone(),
                                sidebar_optional_count(*count),
                                is_selected,
                                None,
                                p,
                            ),
                            kb_focused,
                            p,
                        )
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                let target_id = label_id.clone();
                                this.close_inbox_overlays(cx);
                                this.update_selection_and_notify(cx, move |state| {
                                    sidebar_return_to_chat(state);
                                    state.toggle_label(target_id);
                                });
                            },
                        )),
                    );
                }
            }
            section = section.child(crate::motion::with_overlay_enter(
                body,
                "anim-sidebar-section-labels",
            ));
        }
        section
    }

    // ----- Project `…` menu (popover) -----

    /// Workspace path of a managed project, or `None` when unknown/empty.
    fn sidebar_project_workspace_path(&self, project_name: &str) -> Option<String> {
        self.state
            .snapshot
            .projects
            .iter()
            .find(|project| {
                project
                    .name
                    .trim()
                    .eq_ignore_ascii_case(project_name.trim())
            })
            .map(|project| project.path.trim().to_string())
            .filter(|path| !path.is_empty())
    }

    /// Resolves a linked GitHub/GitLab repository URL for a sidebar project.
    pub(crate) fn sidebar_project_remote_link(
        &self,
        project_name: &str,
    ) -> Option<ProjectRemoteLink> {
        let project = self.state.snapshot.projects.iter().find(|project| {
            project
                .name
                .trim()
                .eq_ignore_ascii_case(project_name.trim())
        });
        let local_remote_url = project
            .map(|p| p.path.trim())
            .filter(|p| !p.is_empty())
            .and_then(|path| self.sidebar_project_remote_cache.get(path))
            .and_then(|opt| opt.as_deref());
        resolve_project_remote_link(
            project,
            &self.state.gitforge.accounts,
            &self.state.gitforge.watched_repos,
            local_remote_url,
        )
    }

    /// Inputs for [`project_menu_model`] resolved from live state.
    pub(crate) fn sidebar_project_menu_items(&self, project_name: &str) -> Vec<ProjectMenuItem> {
        let has_workspace = self.sidebar_project_workspace_path(project_name).is_some();
        let has_editor = !self.state.editors.editors.is_empty();
        let has_project_id = self
            .state
            .resolve_project_id_for_name(project_name)
            .is_some();
        let auto_approve_enabled =
            is_project_auto_approve_enabled(&self.state.auto_approve.projects, project_name);
        let remote_provider = self
            .sidebar_project_remote_link(project_name)
            .map(|link| link.provider);
        project_menu_model(
            has_workspace,
            has_editor,
            has_project_id,
            auto_approve_enabled,
            remote_provider,
        )
    }

    /// Dispatches a project menu action; the popover always closes first
    /// (color/icon picks keep it open by not going through this path).
    pub(crate) fn sidebar_project_menu_action(
        &mut self,
        project_name: String,
        action: ProjectMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Notify so the popover dismisses even when the action early-returns
        // without its own notify (e.g. Open in Editor/Finder with no server).
        self.close_sidebar_popover(cx);
        match action {
            ProjectMenuAction::NewSession => {
                self.handle_begin_new_session_draft_for_project(&project_name, window, cx);
            }
            ProjectMenuAction::OpenInEditor => {
                if let Some(workspace) = self.sidebar_project_workspace_path(&project_name) {
                    self.handle_open_project_in_editor(workspace, None, cx);
                }
            }
            ProjectMenuAction::OpenInFinder => {
                if let Some(workspace) = self.sidebar_project_workspace_path(&project_name) {
                    self.handle_open_folder(workspace, cx);
                }
            }
            ProjectMenuAction::OpenRemoteRepo => {
                if let Some(link) = self.sidebar_project_remote_link(&project_name) {
                    open_external_url_safe(&link.url);
                }
            }
            ProjectMenuAction::Groups => {
                if let Some(project_id) = self.state.resolve_project_id_for_name(&project_name) {
                    self.open_group_manager_modal(project_id, window, cx);
                }
            }
            ProjectMenuAction::AutoApprove => {
                let enabled = is_project_auto_approve_enabled(
                    &self.state.auto_approve.projects,
                    &project_name,
                );
                self.toggle_auto_approve(
                    AutoApproveScope::Project,
                    Some(project_name),
                    !enabled,
                    cx,
                );
            }
            ProjectMenuAction::Hide => {
                let workspace = self.sidebar_project_workspace_path(&project_name);
                let project_id = self.state.resolve_project_id_for_name(&project_name);
                self.open_project_manager_modal(ProjectManagerTab::ManageAndEditors, window, cx);
                self.state.project_manager.confirm_hide_project = Some(ProjectDeleteTarget {
                    name: project_name,
                    path: workspace.unwrap_or_default(),
                    project_id,
                });
                cx.notify();
            }
        }
    }

    /// Dispatches a group menu action; the popover always closes first.
    pub(crate) fn sidebar_group_menu_action(
        &mut self,
        project_name: String,
        project_id: String,
        group_id: String,
        action: GroupMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_sidebar_popover(cx);
        match action {
            GroupMenuAction::NewSession => {
                self.handle_begin_new_session_draft_for_group(&project_name, &group_id, window, cx);
            }
            GroupMenuAction::ManageSessions | GroupMenuAction::RenameGroup => {
                let target_group = self
                    .state
                    .snapshot
                    .groups
                    .iter()
                    .find(|grp| grp.id == group_id)
                    .cloned();
                self.open_group_manager_modal(project_id, window, cx);
                if let Some(group) = target_group {
                    self.start_edit_group(group, window, cx);
                }
            }
            GroupMenuAction::DeleteGroup => {
                self.open_group_manager_modal(project_id, window, cx);
                if !self.state.metadata_pending
                    && matches!(self.state.active_modal, ActiveModal::GroupManager { .. })
                {
                    self.state.group_form.request_delete(group_id);
                    cx.notify();
                }
            }
        }
    }

    /// Root-level overlay: transparent click-catcher + clamped menu card
    /// (spec §4.4 popover_menu). Rendered before modals/lightbox.
    pub(crate) fn render_sidebar_popover(
        &self,
        popover: &SidebarPopoverState,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let menu = match &popover.target {
            SidebarPopoverTarget::Project { project_name } => {
                let items = self.sidebar_project_menu_items(project_name);
                let menu_size = size(px(254.0), px(project_menu_height_px(&items)));
                let (x, y) = ui_kit::clamp_menu_position(
                    popover.position,
                    window.viewport_size(),
                    menu_size,
                );
                let project_name = project_name.clone();

                let mut card = div()
                    .id("sidebar-project-menu-card")
                    .occlude()
                    .absolute()
                    .left(x)
                    .top(y)
                    .w(px(254.0))
                    .flex()
                    .flex_col()
                    .p(px(4.0))
                    .bg(ui_kit::popover_menu_bg(p))
                    .text_color(p.text_primary)
                    .border_1()
                    .border_color(p.menu_border)
                    .rounded(px(10.0))
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_mouse_down(MouseButton::Right, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(|_event, _window, cx| {
                        cx.stop_propagation();
                    });

                for (idx, item) in items.iter().enumerate() {
                    card =
                        card.child(self.render_project_menu_entry(idx, item, &project_name, cx, p));
                }
                card
            }
            SidebarPopoverTarget::Group {
                project_name,
                project_id,
                group_id,
            } => {
                let has_workspace = self
                    .state
                    .resolve_project_workspace_for_name(project_name)
                    .is_some();
                let items = group_menu_model(has_workspace);
                let menu_size = size(px(220.0), px(group_menu_height_px(&items)));
                let (x, y) = ui_kit::clamp_menu_position(
                    popover.position,
                    window.viewport_size(),
                    menu_size,
                );

                let mut card = div()
                    .id("sidebar-group-menu-card")
                    .occlude()
                    .absolute()
                    .left(x)
                    .top(y)
                    .w(px(220.0))
                    .flex()
                    .flex_col()
                    .p(px(4.0))
                    .bg(ui_kit::popover_menu_bg(p))
                    .text_color(p.text_primary)
                    .border_1()
                    .border_color(p.menu_border)
                    .rounded(px(10.0))
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_mouse_down(MouseButton::Right, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(|_event, _window, cx| {
                        cx.stop_propagation();
                    });

                for (idx, item) in items.iter().enumerate() {
                    let entry = match item {
                        GroupMenuItem::Action {
                            action,
                            icon: icon_name,
                            label,
                            danger,
                        } => {
                            let action = *action;
                            let p_name = project_name.clone();
                            let p_id = project_id.clone();
                            let g_id = group_id.clone();
                            let highlighted = self.menu_nav_index == Some(idx);
                            ui_kit::with_menu_focus_highlight(
                                ui_kit::menu_item_row(
                                    ElementId::named_usize("group-menu-action", idx),
                                    Some(*icon_name),
                                    *label,
                                    *danger,
                                    false,
                                    false,
                                    p,
                                ),
                                highlighted,
                                p,
                            )
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.sidebar_group_menu_action(
                                    p_name.clone(),
                                    p_id.clone(),
                                    g_id.clone(),
                                    action,
                                    window,
                                    cx,
                                );
                            }))
                            .into_any_element()
                        }
                        GroupMenuItem::Divider => ui_kit::menu_divider(p).into_any_element(),
                    };
                    card = card.child(entry);
                }
                card
            }
        };

        div()
            .id("sidebar-popover-overlay")
            .occlude()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _event, _window, cx| {
                    this.close_sidebar_popover(cx);
                }),
            )
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.close_sidebar_popover(cx);
            }))
            .child(crate::motion::with_overlay_enter(
                menu,
                "anim-sidebar-popover",
            ))
    }

    /// Renders one [`ProjectMenuItem`] inside the project popover.
    fn render_project_menu_entry(
        &self,
        idx: usize,
        item: &ProjectMenuItem,
        project_name: &str,
        cx: &mut Context<Self>,
        p: &ThemeTokens,
    ) -> AnyElement {
        match item {
            ProjectMenuItem::Action {
                action,
                icon: icon_name,
                label,
                checked,
                danger,
            } => {
                let action = *action;
                let name = project_name.to_string();
                let highlighted = self.menu_nav_index == Some(idx);
                ui_kit::with_menu_focus_highlight(
                    ui_kit::menu_item_row(
                        ElementId::named_usize("project-menu-action", idx),
                        Some(*icon_name),
                        *label,
                        *danger,
                        *checked,
                        false,
                        p,
                    )
                    .child(ui_kit::kbd_chip(action.shortcut_key(), p)),
                    highlighted,
                    p,
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.sidebar_project_menu_action(name.clone(), action, window, cx);
                }))
                .into_any_element()
            }
            ProjectMenuItem::Divider => ui_kit::menu_divider(p).into_any_element(),
            ProjectMenuItem::ColorRow => self
                .render_project_menu_color_row(idx, project_name, cx, p)
                .into_any_element(),
            ProjectMenuItem::IconGrid => self
                .render_project_menu_icon_grid(idx, project_name, cx, p)
                .into_any_element(),
        }
    }

    /// `Color` row: header + inline `Reset` + single row of 8 dots (spec §4.6.4).
    fn render_project_menu_color_row(
        &self,
        idx: usize,
        project_name: &str,
        cx: &mut Context<Self>,
        p: &ThemeTokens,
    ) -> Div {
        let current =
            project_color_name(&self.state.project_appearance, project_name).map(str::to_string);
        let mut header = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .child(project_menu_caption("Color", p));
        if current.is_some() {
            let reset_name = project_name.to_string();
            header = header.child(
                div()
                    .id(ElementId::named_usize("project-menu-color-reset", idx))
                    .px(px(4.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .hover(|style| style.text_color(p.text_primary))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.set_project_color(&reset_name, None, cx);
                    }))
                    .child("Reset"),
            );
        }

        let mut dots = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0));
        for color in VALID_LABEL_COLORS {
            let is_selected = current.as_deref() == Some(color);
            let dot_color = theme::label_color_tokens(color, self.state.theme.mode).dot;
            let name = project_name.to_string();
            let color_name = color.to_string();
            dots = dots.child(
                div()
                    .id(ElementId::named_usize(
                        "project-menu-color",
                        idx.saturating_mul(16).saturating_add(
                            VALID_LABEL_COLORS
                                .iter()
                                .position(|c| *c == color)
                                .unwrap_or(0),
                        ),
                    ))
                    .w(px(16.0))
                    .h(px(16.0))
                    .rounded_full()
                    .flex_shrink_0()
                    .bg(dot_color)
                    .border_2()
                    .border_color(if is_selected {
                        p.accent_primary
                    } else {
                        Rgba {
                            a: 0.0,
                            ..p.menu_border
                        }
                    })
                    .cursor_pointer()
                    .hover(|style| style.border_color(p.text_primary))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if is_selected {
                            this.set_project_color(&name, None, cx);
                        } else {
                            this.set_project_color(&name, Some(&color_name), cx);
                        }
                    })),
            );
        }

        div()
            .w_full()
            .px(px(8.0))
            .py(px(6.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(header)
            .child(dots)
    }

    /// `Icon` grid: header + inline `Reset` + compact 2×8 grid of the 16 project icons.
    fn render_project_menu_icon_grid(
        &self,
        idx: usize,
        project_name: &str,
        cx: &mut Context<Self>,
        p: &ThemeTokens,
    ) -> Div {
        let current = project_icon_name(&self.state.project_appearance, project_name);
        let key = normalize_project_key(project_name);
        let has_override =
            !key.is_empty() && self.state.project_appearance.icons.contains_key(&key);
        let active_tint = project_color_name(&self.state.project_appearance, project_name)
            .map(|c| theme::label_color_tokens(c, self.state.theme.mode).dot)
            .unwrap_or(p.accent_primary);

        let mut header = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .child(project_menu_caption("Icon", p));
        if has_override {
            let reset_name = project_name.to_string();
            header = header.child(
                div()
                    .id(ElementId::named_usize("project-menu-icon-reset", idx))
                    .px(px(4.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .hover(|style| style.text_color(p.text_primary))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.clear_project_icon(&reset_name, cx);
                    }))
                    .child("Reset"),
            );
        }

        let mut grid = div()
            .w_full()
            .px(px(8.0))
            .py(px(6.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(header);
        for row in 0..2usize {
            let mut row_el = div().flex().gap(px(3.0));
            for col in 0..8usize {
                let cell_idx = row.saturating_mul(8).saturating_add(col);
                let Some((icon_str, icon_name)) = PROJECT_ICON_ORDER.get(cell_idx) else {
                    continue;
                };
                let is_selected = *icon_name == current;
                let name = project_name.to_string();
                let icon_value = (*icon_str).to_string();
                let icon_color = if is_selected {
                    active_tint
                } else {
                    p.text_muted
                };
                row_el = row_el.child(
                    div()
                        .id(ElementId::named_usize(
                            "project-menu-icon",
                            idx.saturating_mul(16).saturating_add(cell_idx),
                        ))
                        .w(px(26.0))
                        .h(px(26.0))
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .border_1()
                        .border_color(if is_selected {
                            active_tint
                        } else {
                            p.menu_border
                        })
                        .bg(if is_selected {
                            p.menu_active_bg
                        } else {
                            Rgba {
                                r: 0.0,
                                g: 0.0,
                                b: 0.0,
                                a: 0.0,
                            }
                        })
                        .cursor_pointer()
                        .hover(|style| style.bg(p.menu_hover_bg))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.set_project_icon(&name, &icon_value, cx);
                        }))
                        .child(icon(*icon_name, icon_color, px(14.0))),
                );
            }
            grid = grid.child(row_el);
        }
        grid
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{ColorSchemeId, ThemeMode, palette};
    use agent_desk_core::settings_store::SettingsStore;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-sidebar-{label}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn actions(model: &[ProjectMenuItem]) -> Vec<ProjectMenuAction> {
        model
            .iter()
            .filter_map(|item| match item {
                ProjectMenuItem::Action { action, .. } => Some(*action),
                _ => None,
            })
            .collect()
    }

    fn checked(model: &[ProjectMenuItem], action: ProjectMenuAction) -> bool {
        model.iter().any(|item| match item {
            ProjectMenuItem::Action {
                action: a, checked, ..
            } => *a == action && *checked,
            _ => false,
        })
    }

    #[test]
    fn settings_indicator_reports_danger_active_none() {
        // Danger: server failed wins over every other signal.
        assert_eq!(
            settings_indicator(false, true, true, true, true),
            SettingsIndicator::Danger
        );
        assert_eq!(
            settings_indicator(true, true, false, false, false),
            SettingsIndicator::Danger
        );
        // Active: keep-awake, global auto-approve, or tunnel running.
        assert_eq!(
            settings_indicator(true, false, true, false, false),
            SettingsIndicator::Active
        );
        assert_eq!(
            settings_indicator(false, false, false, true, false),
            SettingsIndicator::Active
        );
        assert_eq!(
            settings_indicator(false, false, false, false, true),
            SettingsIndicator::Active
        );
        // None: nothing noteworthy.
        assert_eq!(
            settings_indicator(true, false, false, false, false),
            SettingsIndicator::None
        );
        assert_eq!(
            settings_indicator(false, false, false, false, false),
            SettingsIndicator::None
        );
    }

    #[test]
    fn project_menu_model_hides_editor_and_finder_without_workspace_and_shows_check_when_auto_approve_on()
     {
        // No workspace: New session / Open in Editor / Open in Finder hidden;
        // Add group hidden without project id; Auto-Approve present with check flag.
        let model = project_menu_model(false, true, false, true, None);
        let acts = actions(&model);
        assert!(!acts.contains(&ProjectMenuAction::NewSession));
        assert!(!acts.contains(&ProjectMenuAction::OpenInEditor));
        assert!(!acts.contains(&ProjectMenuAction::OpenInFinder));
        assert!(!acts.contains(&ProjectMenuAction::OpenRemoteRepo));
        assert!(!acts.contains(&ProjectMenuAction::Groups));
        assert!(acts.contains(&ProjectMenuAction::AutoApprove));
        assert!(checked(&model, ProjectMenuAction::AutoApprove));
        assert!(acts.contains(&ProjectMenuAction::Hide));
        assert!(model.contains(&ProjectMenuItem::ColorRow));
        assert!(model.contains(&ProjectMenuItem::IconGrid));

        // Workspace + editor + project id + auto-approve off: all actions,
        // Auto-Approve unchecked.
        let model = project_menu_model(true, true, true, false, None);
        let acts = actions(&model);
        assert_eq!(
            acts,
            vec![
                ProjectMenuAction::NewSession,
                ProjectMenuAction::OpenInEditor,
                ProjectMenuAction::OpenInFinder,
                ProjectMenuAction::Groups,
                ProjectMenuAction::AutoApprove,
                ProjectMenuAction::Hide,
            ]
        );
        assert!(model.iter().any(|item| matches!(
            item,
            ProjectMenuItem::Action {
                action: ProjectMenuAction::Groups,
                label: "Add group",
                ..
            }
        )));
        assert!(!checked(&model, ProjectMenuAction::AutoApprove));

        // Workspace without editor: New session & Finder stay, Editor hidden.
        let model = project_menu_model(true, false, true, false, None);
        let acts = actions(&model);
        assert!(acts.contains(&ProjectMenuAction::NewSession));
        assert!(!acts.contains(&ProjectMenuAction::OpenInEditor));
        assert!(acts.contains(&ProjectMenuAction::OpenInFinder));

        // Divider placement: one after Auto-Approve, one before Hide.
        let dividers = model
            .iter()
            .filter(|item| matches!(item, ProjectMenuItem::Divider))
            .count();
        assert_eq!(dividers, 2);
    }

    fn group_actions(items: &[GroupMenuItem]) -> Vec<GroupMenuAction> {
        items
            .iter()
            .filter_map(|item| match item {
                GroupMenuItem::Action { action, .. } => Some(*action),
                GroupMenuItem::Divider => None,
            })
            .collect()
    }

    #[test]
    fn group_menu_model_with_and_without_workspace() {
        let with_ws = group_menu_model(true);
        assert_eq!(
            group_actions(&with_ws),
            vec![
                GroupMenuAction::NewSession,
                GroupMenuAction::ManageSessions,
                GroupMenuAction::RenameGroup,
                GroupMenuAction::DeleteGroup,
            ]
        );
        assert!(matches!(
            with_ws.last(),
            Some(GroupMenuItem::Action {
                action: GroupMenuAction::DeleteGroup,
                danger: true,
                ..
            })
        ));
        assert_eq!(
            with_ws
                .iter()
                .filter(|item| matches!(item, GroupMenuItem::Divider))
                .count(),
            1
        );

        let without_ws = group_menu_model(false);
        assert_eq!(
            group_actions(&without_ws),
            vec![
                GroupMenuAction::ManageSessions,
                GroupMenuAction::RenameGroup,
                GroupMenuAction::DeleteGroup,
            ]
        );
        assert!(group_menu_height_px(&with_ws) > group_menu_height_px(&without_ws));
    }

    #[test]
    fn project_appearance_normalizes_keys_and_ignores_invalid_colors_icons() {
        let mut colors = HashMap::new();
        colors.insert("  My Project ".to_string(), " Blue ".to_string());
        colors.insert("bad-color".to_string(), "chartreuse".to_string());
        colors.insert("".to_string(), "red".to_string());
        let mut icons = HashMap::new();
        icons.insert("My Project".to_string(), "git-branch".to_string());
        icons.insert("bad-icon".to_string(), "nonsense".to_string());
        icons.insert("Other".to_string(), "folder".to_string());
        let app = ProjectAppearance { colors, icons };

        let dir = TempDir::new("appearance");
        let store = SettingsStore::open(dir.path().join("state.db")).expect("open store");
        save_project_appearance(Some(&store), &app).expect("save appearance");
        let loaded = load_project_appearance(Some(&store));

        // Keys normalized (trim + lowercase); invalid values dropped.
        assert_eq!(
            loaded.colors.get("my project").map(String::as_str),
            Some("blue")
        );
        assert!(!loaded.colors.contains_key("bad-color"));
        assert!(!loaded.colors.contains_key(""));
        assert_eq!(
            loaded.icons.get("my project").map(String::as_str),
            Some("git-branch")
        );
        assert!(!loaded.icons.contains_key("bad-icon"));
        assert_eq!(
            loaded.icons.get("other").map(String::as_str),
            Some("folder")
        );

        // project_icon_name / project_color_name resolve through the table.
        assert_eq!(
            project_icon_name(&loaded, "  MY PROJECT "),
            IconName::GitBranch
        );
        assert_eq!(project_icon_name(&loaded, "unknown"), IconName::Folder);
        assert_eq!(project_color_name(&loaded, "my project"), Some("blue"));
        assert_eq!(project_color_name(&loaded, "unknown"), None);

        // Directly corrupted store payload is filtered on load too.
        store
            .set_kv(
                "setting",
                "desktop_project_appearance_v1",
                r#"{"schema":1,"colors":{"X":"not-a-color","Y":"red"},"icons":{"X":"bad","Y":"rocket"}}"#,
            )
            .expect("seed corrupt payload");
        let loaded = load_project_appearance(Some(&store));
        assert_eq!(
            loaded.colors,
            HashMap::from([("y".to_string(), "red".to_string())])
        );
        assert_eq!(
            loaded.icons,
            HashMap::from([("y".to_string(), "rocket".to_string())])
        );

        // None store: load defaults, save is a no-op Ok.
        assert_eq!(load_project_appearance(None), ProjectAppearance::default());
        assert!(save_project_appearance(None, &app).is_ok());
    }

    #[test]
    fn sidebar_includes_features_after_recently_finished_and_highlights_active() {
        let mut state = WorkspaceState::new(agent_desk_core::models::WorkspaceSnapshot::default());
        let items = build_sidebar_nav_items(&state);
        assert_eq!(
            &items[0..5],
            &[
                SidebarNavItem::Search,
                SidebarNavItem::AllSessions,
                SidebarNavItem::RunningSessions,
                SidebarNavItem::RecentlyFinished,
                SidebarNavItem::Features,
            ]
        );
        state.chat_view_mode = ChatViewMode::Features;
        assert_eq!(active_sidebar_nav_item(&state), SidebarNavItem::Features);
    }

    #[test]
    fn lifecycle_meta_en_maps_all_four_states_to_icons_and_tokens() {
        let tokens = palette(ColorSchemeId::Default, ThemeMode::Dark);
        let cases = [
            (
                SessionLifecycleState::Active,
                "Active",
                IconName::CircleDot,
                LifecycleColor::Active,
                tokens.lifecycle_active_ink,
            ),
            (
                SessionLifecycleState::OnHold,
                "On Hold",
                IconName::PauseCircle,
                LifecycleColor::OnHold,
                tokens.lifecycle_on_hold_ink,
            ),
            (
                SessionLifecycleState::Complete,
                "Complete",
                IconName::CheckCircle,
                LifecycleColor::Complete,
                tokens.lifecycle_complete_ink,
            ),
            (
                SessionLifecycleState::Dropped,
                "Dropped",
                IconName::XCircle,
                LifecycleColor::Dropped,
                tokens.lifecycle_dropped_ink,
            ),
        ];
        for (state, label, icon, color_key, expected_rgba) in cases {
            let meta = lifecycle_meta_en(state);
            assert_eq!(meta.label, label);
            assert_eq!(meta.icon, icon);
            assert_eq!(meta.color_key, color_key);
            let resolved = meta.color_key.resolve(tokens);
            assert!(
                (resolved.r - expected_rgba.r).abs() < 0.0001
                    && (resolved.g - expected_rgba.g).abs() < 0.0001
                    && (resolved.b - expected_rgba.b).abs() < 0.0001
                    && (resolved.a - expected_rgba.a).abs() < 0.0001,
                "{state:?} resolved to wrong token color"
            );
        }
    }

    #[test]
    fn sidebar_return_to_chat_resets_secondary_tool_modes_only() {
        let mut state = crate::state::WorkspaceState::new(
            agent_desk_core::models::WorkspaceSnapshot::default(),
        );
        for mode in [
            ChatViewMode::Workflows,
            ChatViewMode::PullRequests,
            ChatViewMode::Extensions,
            ChatViewMode::Features,
        ] {
            state.chat_view_mode = mode;
            sidebar_return_to_chat(&mut state);
            assert_eq!(state.chat_view_mode, ChatViewMode::Chat);
        }
        state.chat_view_mode = ChatViewMode::Diff;
        sidebar_return_to_chat(&mut state);
        assert_eq!(state.chat_view_mode, ChatViewMode::Diff);

        let sub = ChatViewMode::Subagent {
            parent_session_id: "p1".into(),
            subagent_id: "s1".into(),
        };
        state.chat_view_mode = sub.clone();
        sidebar_return_to_chat(&mut state);
        assert_eq!(state.chat_view_mode, sub);
    }

    #[test]
    fn sidebar_select_project_clears_status_and_agent_filters() {
        use agent_desk_core::models::{
            AgentType, Session, SessionGroup, SessionStatus, WorkspaceSnapshot,
        };

        let make_session = |id: &str, project: &str, status: SessionStatus| Session {
            id: id.into(),
            project_name: project.into(),
            status,
            agent_type: AgentType::Antigravity,
            lifecycle_state: None,
            ..Session::default()
        };

        let mut state = crate::state::WorkspaceState::new(WorkspaceSnapshot {
            groups: vec![SessionGroup {
                id: "g1".into(),
                project_id: "p-alpha".into(),
                name: "UI".into(),
            }],
            sessions: vec![
                make_session("s-alpha-idle", "Alpha", SessionStatus::Idle),
                make_session("s-beta-run", "Beta", SessionStatus::Running),
            ],
            ..WorkspaceSnapshot::default()
        });

        state.set_status_filter(SessionStatusFilter::Running);
        state.set_agent_filter(Some(AgentType::Codex));
        state.selected_group_id = Some("g1".into());
        state.chat_view_mode = ChatViewMode::Workflows;

        sidebar_select_project(&mut state, "Alpha".into());

        assert_eq!(state.chat_view_mode, ChatViewMode::Chat);
        assert_eq!(state.status_filter(), SessionStatusFilter::All);
        assert!(!state.only_active);
        assert!(!state.finished_only);
        assert_eq!(state.selected_agent, None);
        assert_eq!(state.selected_group_id, None);
        assert_eq!(state.selected_project.as_deref(), Some("Alpha"));
        assert_eq!(
            state
                .filtered_sessions()
                .into_iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            vec!["s-alpha-idle"]
        );
    }

    #[test]
    fn sidebar_select_group_scopes_project_and_clears_status_and_agent_filters() {
        use agent_desk_core::models::{
            AgentType, Session, SessionGroup, SessionStatus, WorkspaceSnapshot,
        };

        let mut state = crate::state::WorkspaceState::new(WorkspaceSnapshot {
            groups: vec![SessionGroup {
                id: "g-alpha".into(),
                project_id: "p-alpha".into(),
                name: "Backend".into(),
            }],
            sessions: vec![Session {
                id: "s-alpha".into(),
                project_name: "Alpha".into(),
                group_id: "g-alpha".into(),
                status: SessionStatus::Idle,
                agent_type: AgentType::Antigravity,
                ..Session::default()
            }],
            ..WorkspaceSnapshot::default()
        });

        state.set_status_filter(SessionStatusFilter::Running);
        state.selected_project = Some("Beta".into());
        state.set_agent_filter(Some(AgentType::Codex));

        sidebar_select_group(&mut state, "Alpha".into(), Some("g-alpha".into()));

        assert_eq!(state.status_filter(), SessionStatusFilter::All);
        assert_eq!(state.selected_agent, None);
        assert_eq!(state.selected_project.as_deref(), Some("Alpha"));
        assert_eq!(state.selected_group_id.as_deref(), Some("g-alpha"));
        assert_eq!(
            state
                .filtered_sessions()
                .into_iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            vec!["s-alpha"]
        );

        // Toggling off the active group keeps the owning project selected.
        sidebar_select_group(&mut state, "Alpha".into(), None);
        assert_eq!(state.selected_project.as_deref(), Some("Alpha"));
        assert_eq!(state.selected_group_id, None);
    }

    #[test]
    fn sidebar_scope_filters_active_ignores_lifecycle_and_label_filters() {
        use agent_desk_core::models::{SessionLifecycleState, WorkspaceSnapshot};

        let mut state = crate::state::WorkspaceState::new(WorkspaceSnapshot::default());
        assert!(!sidebar_scope_filters_active_for(&state));

        state.set_status_filter(SessionStatusFilter::Running);
        state.toggle_lifecycle(SessionLifecycleState::Active);
        state.toggle_label("lbl-bug".into());
        assert_eq!(state.status_filter(), SessionStatusFilter::Running);
        assert_eq!(
            state.selected_lifecycle,
            Some(SessionLifecycleState::Active)
        );
        assert_eq!(state.selected_label_id.as_deref(), Some("lbl-bug"));
        assert!(!sidebar_scope_filters_active_for(&state));

        state.selected_project = Some("Alpha".into());
        assert!(sidebar_scope_filters_active_for(&state));

        state.selected_project = None;
        state.selected_group_id = Some("g1".into());
        assert!(sidebar_scope_filters_active_for(&state));
    }

    #[test]
    fn sidebar_optional_count_hides_zero() {
        assert_eq!(sidebar_optional_count(0), None);
        assert_eq!(sidebar_optional_count(5), Some(5));
    }

    #[test]
    fn project_expand_key_prefers_trimmed_project_id_and_falls_back_to_name() {
        assert_eq!(project_expand_key(Some(" proj-a "), "Alpha"), "proj-a");
        assert_eq!(project_expand_key(Some("   "), " Alpha "), "Alpha");
        assert_eq!(project_expand_key(None, "  "), "");
    }

    #[test]
    fn expanded_project_keys_round_trip_and_ignore_corrupt_payloads() {
        use std::collections::HashSet;

        let dir = TempDir::new("expanded-projects");
        let store = SettingsStore::open(dir.path().join("state.db")).expect("open store");

        let keys = HashSet::from([
            "proj-a".to_string(),
            "  Alpha  ".to_string(),
            "   ".to_string(),
            String::new(),
        ]);
        save_expanded_project_keys(Some(&store), &keys).expect("save expanded keys");
        assert_eq!(
            load_expanded_project_keys(Some(&store)),
            HashSet::from(["proj-a".to_string(), "Alpha".to_string()])
        );

        // Corrupt payload and unsupported schema fall back to empty without panicking.
        store
            .set_kv("setting", "desktop_expanded_projects_v1", "{not-json")
            .expect("seed corrupt payload");
        assert!(load_expanded_project_keys(Some(&store)).is_empty());
        store
            .set_kv(
                "setting",
                "desktop_expanded_projects_v1",
                r#"{"schema":9,"keys":["proj-a"]}"#,
            )
            .expect("seed unsupported schema");
        assert!(load_expanded_project_keys(Some(&store)).is_empty());

        assert!(load_expanded_project_keys(None).is_empty());
        assert!(save_expanded_project_keys(None, &keys).is_ok());
    }

    #[test]
    fn group_row_stats_counts_threads_and_flags_waiting_and_running() {
        use agent_desk_core::models::{Session, SessionGroup, WorkspaceSnapshot};

        let sessions = vec![
            Session {
                id: "root-1".into(),
                group_id: "g1".into(),
                status: SessionStatus::Running,
                ..Session::default()
            },
            Session {
                id: "child-1".into(),
                parent_session_id: "root-1".into(),
                status: SessionStatus::WaitingPermission,
                ..Session::default()
            },
            Session {
                id: "root-2".into(),
                group_id: "g1".into(),
                status: SessionStatus::Idle,
                ..Session::default()
            },
            Session {
                id: "root-3".into(),
                group_id: "g2".into(),
                status: SessionStatus::WaitingPermission,
                ..Session::default()
            },
        ];
        let snapshot = WorkspaceSnapshot {
            groups: vec![SessionGroup {
                id: "g1".into(),
                project_id: "p1".into(),
                name: "Group 1".into(),
            }],
            sessions,
            ..WorkspaceSnapshot::default()
        };
        let state = WorkspaceState::new(snapshot);
        let stats = group_row_stats(&state);

        assert_eq!(
            stats.get("g1"),
            Some(&GroupRowStats {
                thread_count: 2,
                has_waiting: true,
                has_running: true,
            })
        );
        assert_eq!(
            stats.get("g2"),
            Some(&GroupRowStats {
                thread_count: 1,
                has_waiting: true,
                has_running: false,
            })
        );
    }

    #[test]
    fn project_row_statuses_waiting_beats_running() {
        use agent_desk_core::models::{Session, WorkspaceSnapshot};

        let snapshot = WorkspaceSnapshot {
            sessions: vec![
                Session {
                    id: "alpha-run".into(),
                    project_name: "Alpha".into(),
                    status: SessionStatus::Running,
                    ..Session::default()
                },
                Session {
                    id: "alpha-wait".into(),
                    project_name: "Alpha".into(),
                    status: SessionStatus::WaitingPermission,
                    ..Session::default()
                },
                Session {
                    id: "beta-run".into(),
                    project_name: "Beta".into(),
                    status: SessionStatus::Running,
                    ..Session::default()
                },
                Session {
                    id: "gamma-idle".into(),
                    project_name: "Gamma".into(),
                    status: SessionStatus::Idle,
                    ..Session::default()
                },
            ],
            ..WorkspaceSnapshot::default()
        };
        let state = WorkspaceState::new(snapshot);
        let statuses = project_row_statuses(&state);

        assert_eq!(statuses.get("alpha"), Some(&ProjectRowStatus::Waiting));
        assert_eq!(statuses.get("beta"), Some(&ProjectRowStatus::Running));
        assert!(!statuses.contains_key("gamma"));
    }

    #[test]
    fn is_project_auto_approve_enabled_matches_normalized_project_key() {
        let mut projects = std::collections::BTreeMap::new();
        projects.insert("  Agent-Desk ".to_string(), true);
        projects.insert("other".to_string(), false);

        assert!(is_project_auto_approve_enabled(&projects, "agent-desk"));
        assert!(is_project_auto_approve_enabled(&projects, "AGENT-DESK"));
        assert!(!is_project_auto_approve_enabled(&projects, "other"));
        assert!(!is_project_auto_approve_enabled(&projects, "missing"));
        assert!(!is_project_auto_approve_enabled(&projects, "   "));
    }

    #[test]
    fn project_row_icon_swaps_default_folder_when_grouped_and_expanded() {
        let mut appearance = ProjectAppearance::default();
        assert_eq!(
            project_row_icon(&appearance, "Alpha", false, false),
            IconName::Folder
        );
        assert_eq!(
            project_row_icon(&appearance, "Alpha", false, true),
            IconName::Folder
        );
        assert_eq!(
            project_row_icon(&appearance, "Alpha", true, false),
            IconName::Folder
        );
        assert_eq!(
            project_row_icon(&appearance, "Alpha", true, true),
            IconName::FolderOpen
        );

        appearance.icons.insert("alpha".into(), "code".into());
        assert_eq!(
            project_row_icon(&appearance, "Alpha", true, true),
            IconName::Code
        );
        assert_eq!(
            project_row_icon(&appearance, "Alpha", true, false),
            IconName::Code
        );
    }

    #[test]
    fn next_project_expanded_on_click_expands_unselected_and_toggles_active() {
        assert!(!next_project_expanded_on_click(false, false, false));
        assert!(!next_project_expanded_on_click(false, true, true));
        assert!(next_project_expanded_on_click(true, false, false));
        assert!(next_project_expanded_on_click(true, false, true));
        assert!(!next_project_expanded_on_click(true, true, true));
        assert!(next_project_expanded_on_click(true, true, false));
    }

    #[test]
    fn sidebar_nav_items_build_respects_sections_and_steps_with_wrap_around() {
        let mut state = WorkspaceState::new(agent_desk_core::models::WorkspaceSnapshot::default());
        let items = build_sidebar_nav_items(&state);
        assert_eq!(items.first(), Some(&SidebarNavItem::Search));
        let last = items.last().cloned().expect("sidebar has nav items");
        assert_eq!(active_sidebar_nav_item(&state), SidebarNavItem::AllSessions);

        // Wrapping backward from Search lands on the last visible item.
        assert_eq!(
            step_sidebar_nav_item(&items, Some(&SidebarNavItem::Search), -1),
            Some(last.clone())
        );
        // Wrapping forward from the last item lands on Search.
        assert_eq!(
            step_sidebar_nav_item(&items, Some(&last), 1),
            Some(SidebarNavItem::Search)
        );

        // Collapsing Status removes lifecycle rows from keyboard traversal.
        state.shell_layout.toggle_section(SidebarSection::Status);
        let collapsed_items = build_sidebar_nav_items(&state);
        assert!(
            !collapsed_items
                .iter()
                .any(|item| matches!(item, SidebarNavItem::Lifecycle(_)))
        );
    }

    #[test]
    fn project_menu_model_includes_remote_link_when_linked() {
        let gh_model = project_menu_model(true, true, true, false, Some(GitProvider::Github));
        let gh_acts = actions(&gh_model);
        assert!(gh_acts.contains(&ProjectMenuAction::OpenRemoteRepo));
        assert!(gh_model.iter().any(|item| matches!(
            item,
            ProjectMenuItem::Action {
                action: ProjectMenuAction::OpenRemoteRepo,
                label: "Open on GitHub",
                icon: IconName::ExternalLink,
                ..
            }
        )));

        let gl_model = project_menu_model(true, false, false, false, Some(GitProvider::Gitlab));
        assert!(gl_model.iter().any(|item| matches!(
            item,
            ProjectMenuItem::Action {
                action: ProjectMenuAction::OpenRemoteRepo,
                label: "Open on GitLab",
                icon: IconName::ExternalLink,
                ..
            }
        )));
    }

    #[test]
    fn resolve_project_remote_link_handles_account_watched_repo_and_origin() {
        use agent_desk_core::gitforge::{GitAccountPublic, WatchedRepo};
        use agent_desk_core::models::Project;

        let gh_acc = GitAccountPublic {
            id: "acc-gh".to_string(),
            provider: GitProvider::Github,
            web_url: "https://github.com".to_string(),
            ..Default::default()
        };
        let gl_self_acc = GitAccountPublic {
            id: "acc-gl".to_string(),
            provider: GitProvider::Gitlab,
            web_url: "https://gitlab.company.com/".to_string(),
            ..Default::default()
        };
        let accounts = vec![gh_acc, gl_self_acc];

        // 1. Direct project link via git_account_id + remote_full_name
        let p_gh = Project {
            name: "agent-desk".to_string(),
            git_account_id: "acc-gh".to_string(),
            remote_full_name: "acme/agent-desk".to_string(),
            ..Default::default()
        };
        assert_eq!(
            resolve_project_remote_link(Some(&p_gh), &accounts, &[], None),
            Some(ProjectRemoteLink {
                provider: GitProvider::Github,
                url: "https://github.com/acme/agent-desk".to_string(),
            })
        );

        // 2. Self-hosted GitLab account web_url
        let p_gl = Project {
            name: "svc".to_string(),
            git_account_id: "acc-gl".to_string(),
            remote_full_name: "team/sub/svc".to_string(),
            ..Default::default()
        };
        assert_eq!(
            resolve_project_remote_link(Some(&p_gl), &accounts, &[], None),
            Some(ProjectRemoteLink {
                provider: GitProvider::Gitlab,
                url: "https://gitlab.company.com/team/sub/svc".to_string(),
            })
        );

        // 3. Fallback to WatchedRepo when account is missing
        let p_watched = Project {
            name: "tracked".to_string(),
            remote_full_name: "org/tracked".to_string(),
            ..Default::default()
        };
        let watched = vec![WatchedRepo {
            id: "wr-1".to_string(),
            account_id: "deleted-acc".to_string(),
            provider: GitProvider::Gitlab,
            full_name: "org/tracked".to_string(),
            web_url: "https://gitlab.com/org/tracked".to_string(),
            ..Default::default()
        }];
        assert_eq!(
            resolve_project_remote_link(Some(&p_watched), &accounts, &watched, None),
            Some(ProjectRemoteLink {
                provider: GitProvider::Gitlab,
                url: "https://gitlab.com/org/tracked".to_string(),
            })
        );

        // 4. Fallback to local git origin URL (SSH/HTTPS) for GitHub / GitLab / connected host
        assert_eq!(
            resolve_project_remote_link(None, &accounts, &[], Some("git@github.com:acme/demo.git")),
            Some(ProjectRemoteLink {
                provider: GitProvider::Github,
                url: "https://github.com/acme/demo".to_string(),
            })
        );
        assert_eq!(
            resolve_project_remote_link(
                None,
                &accounts,
                &[],
                Some("ssh://git@gitlab.company.com/group/sub/app.git")
            ),
            Some(ProjectRemoteLink {
                provider: GitProvider::Gitlab,
                url: "https://gitlab.company.com/group/sub/app".to_string(),
            })
        );

        // 5. Rejects unknown hosts and non-http(s) URLs
        assert_eq!(
            resolve_project_remote_link(
                None,
                &accounts,
                &[],
                Some("https://bitbucket.org/acme/demo.git")
            ),
            None
        );
        assert_eq!(
            resolve_project_remote_link(None, &accounts, &[], Some("file:///tmp/demo.git")),
            None
        );
    }

    #[test]
    fn project_menu_shortcuts_are_unique_and_roundtrip() {
        let all = [
            ProjectMenuAction::NewSession,
            ProjectMenuAction::OpenInEditor,
            ProjectMenuAction::OpenInFinder,
            ProjectMenuAction::OpenRemoteRepo,
            ProjectMenuAction::Groups,
            ProjectMenuAction::AutoApprove,
            ProjectMenuAction::Hide,
        ];
        let mut seen = HashSet::new();
        for action in all {
            let key = action.shortcut_key();
            assert!(
                seen.insert(key),
                "duplicate project menu shortcut key {key}"
            );
            assert_eq!(project_menu_action_for_key(key), Some(action));
            assert_eq!(
                project_menu_action_for_key(&key.to_ascii_uppercase()),
                Some(action)
            );
        }
        assert_eq!(project_menu_action_for_key("z"), None);
    }
}
