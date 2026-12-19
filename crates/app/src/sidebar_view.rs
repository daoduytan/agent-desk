//! Sidebar pure helpers and project appearance persistence (spec §4.6).
//!
//! This module ships data/helpers only; the `impl AgentDeskView` render code
//! lands in Task 9. Items not yet consumed carry `dead_code` allowances,
//! matching `theme.rs`/`icons.rs`/`ui_kit.rs` precedent.
#![allow(dead_code)]

use std::collections::HashMap;

use agent_desk_core::metadata::VALID_LABEL_COLORS;
use agent_desk_core::models::SessionLifecycleState;
use agent_desk_core::settings_store::SettingsStore;
use gpui::Rgba;
use serde::{Deserialize, Serialize};

use crate::icons::IconName;
use crate::theme::ThemeTokens;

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

/// Clickable actions inside the project `…` menu (spec §4.6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectMenuAction {
    OpenInEditor,
    OpenInFinder,
    Groups,
    AutoApprove,
    Hide,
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
    /// Muted hint text row.
    Note(&'static str),
}

/// Builds the project `…` menu model (spec §4.6.4). Editor/Finder require a
/// workspace path; the editor item additionally requires an available editor;
/// `Groups…` requires a managed project id; `Auto-Approve` carries the check.
pub fn project_menu_model(
    has_workspace: bool,
    has_editor: bool,
    has_project_id: bool,
    auto_approve_enabled: bool,
) -> Vec<ProjectMenuItem> {
    let mut items = Vec::new();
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
    if has_project_id {
        items.push(ProjectMenuItem::Action {
            action: ProjectMenuAction::Groups,
            icon: IconName::Layers,
            label: "Groups…",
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

/// Footer node label (spec §4.6.9): empty node name shows `Local`,
/// otherwise `name:port` (e.g. `macbook:7420`).
pub fn footer_node_label(node_name: &str, port: u16) -> String {
    let node = node_name.trim();
    let node = if node.is_empty() { "Local" } else { node };
    format!("{node}:{port}")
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
        // No workspace: Open in Editor / Open in Finder hidden; Groups… hidden
        // without project id; Auto-Approve present with check flag.
        let model = project_menu_model(false, true, false, true);
        let acts = actions(&model);
        assert!(!acts.contains(&ProjectMenuAction::OpenInEditor));
        assert!(!acts.contains(&ProjectMenuAction::OpenInFinder));
        assert!(!acts.contains(&ProjectMenuAction::Groups));
        assert!(acts.contains(&ProjectMenuAction::AutoApprove));
        assert!(checked(&model, ProjectMenuAction::AutoApprove));
        assert!(acts.contains(&ProjectMenuAction::Hide));
        assert!(model.contains(&ProjectMenuItem::ColorRow));
        assert!(model.contains(&ProjectMenuItem::IconGrid));

        // Workspace + editor + project id + auto-approve off: all actions,
        // Auto-Approve unchecked.
        let model = project_menu_model(true, true, true, false);
        let acts = actions(&model);
        assert_eq!(
            acts,
            vec![
                ProjectMenuAction::OpenInEditor,
                ProjectMenuAction::OpenInFinder,
                ProjectMenuAction::Groups,
                ProjectMenuAction::AutoApprove,
                ProjectMenuAction::Hide,
            ]
        );
        assert!(!checked(&model, ProjectMenuAction::AutoApprove));

        // Workspace without editor: Finder stays, Editor hidden.
        let model = project_menu_model(true, false, true, false);
        let acts = actions(&model);
        assert!(!acts.contains(&ProjectMenuAction::OpenInEditor));
        assert!(acts.contains(&ProjectMenuAction::OpenInFinder));

        // Divider placement: one after Auto-Approve, one before Hide.
        let dividers = model
            .iter()
            .filter(|item| matches!(item, ProjectMenuItem::Divider))
            .count();
        assert_eq!(dividers, 2);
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
    fn footer_node_label_defaults_local() {
        assert_eq!(footer_node_label("", 7420), "Local:7420");
        assert_eq!(footer_node_label("   ", 7420), "Local:7420");
        assert_eq!(footer_node_label("macbook", 7420), "macbook:7420");
        assert_eq!(footer_node_label("  node-1 ", 9000), "node-1:9000");
    }
}
