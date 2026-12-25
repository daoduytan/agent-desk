use std::collections::HashMap;

use agent_desk_core::settings_store::SettingsStore;
use gpui::Keystroke;
use serde::{Deserialize, Serialize};

/// Bucket and key used to persist custom desktop keyboard shortcuts in `state.db`.
pub const SHORTCUTS_SETTING_BUCKET: &str = "setting";
pub const SHORTCUTS_SETTING_KEY: &str = "desktop_shortcuts_v1";

/// Logical grouping shown inside the shortcuts help modal and customize panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ShortcutCategory {
    Navigation,
    Chat,
    Workspace,
    Help,
}

impl ShortcutCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::Navigation => "Navigation",
            Self::Chat => "Chat",
            Self::Workspace => "Workspace",
            Self::Help => "Help",
        }
    }
}

pub const SHORTCUT_CATEGORY_ORDER: &[ShortcutCategory] = &[
    ShortcutCategory::Navigation,
    ShortcutCategory::Chat,
    ShortcutCategory::Workspace,
    ShortcutCategory::Help,
];

/// Every customizable keyboard shortcut action supported by the GPUI desktop app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ShortcutActionId {
    ToggleSidebar,
    ToggleRightPane,
    FocusSidebar,
    FocusInbox,
    FocusChat,
    OpenSpotlight,
    ShowAllSessions,
    ToggleRunningFilter,
    ShowRecentlyFinished,
    OpenFeatures,
    OpenWorkflows,
    OpenExtensions,
    OpenPullRequests,
    ToggleDiffView,
    FocusPrompt,
    NewSession,
    SplitRight,
    SplitDown,
    FocusNextPane,
    ClosePane,
    OpenSettings,
    ToggleTheme,
    OpenShortcutsHelp,
}

/// Static metadata and default binding for a shortcut action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutDefinition {
    pub id: ShortcutActionId,
    pub category: ShortcutCategory,
    pub label: &'static str,
    pub description: &'static str,
    pub default_binding: &'static str,
}

pub const SHORTCUT_DEFINITIONS: &[ShortcutDefinition] = &[
    ShortcutDefinition {
        id: ShortcutActionId::ToggleSidebar,
        category: ShortcutCategory::Navigation,
        label: "Toggle Sidebar",
        description: "Collapse or expand the left project sidebar",
        default_binding: "Mod+B",
    },
    ShortcutDefinition {
        id: ShortcutActionId::ToggleRightPane,
        category: ShortcutCategory::Navigation,
        label: "Toggle Right Sidebar",
        description: "Show or hide the right Diff / Files pane",
        default_binding: "Mod+Alt+B",
    },
    ShortcutDefinition {
        id: ShortcutActionId::FocusSidebar,
        category: ShortcutCategory::Navigation,
        label: "Focus Column 1 (Sidebar)",
        description: "Move keyboard focus to the sidebar (expands it if collapsed)",
        default_binding: "Mod+1",
    },
    ShortcutDefinition {
        id: ShortcutActionId::FocusInbox,
        category: ShortcutCategory::Navigation,
        label: "Focus Column 2 (Inbox)",
        description: "Move keyboard focus to the session list",
        default_binding: "Mod+2",
    },
    ShortcutDefinition {
        id: ShortcutActionId::FocusChat,
        category: ShortcutCategory::Navigation,
        label: "Focus Column 3 (Chat)",
        description: "Move keyboard focus to the chat panel and prompt composer",
        default_binding: "Mod+3",
    },
    ShortcutDefinition {
        id: ShortcutActionId::OpenSpotlight,
        category: ShortcutCategory::Navigation,
        label: "Quick Search (Spotlight)",
        description: "Open quick search for sessions, projects, labels, and commands",
        default_binding: "Mod+K",
    },
    ShortcutDefinition {
        id: ShortcutActionId::ShowAllSessions,
        category: ShortcutCategory::Navigation,
        label: "All Sessions",
        description: "Clear filters and show all sessions",
        default_binding: "a",
    },
    ShortcutDefinition {
        id: ShortcutActionId::ToggleRunningFilter,
        category: ShortcutCategory::Navigation,
        label: "Filter Running Sessions",
        description: "Toggle between all sessions and running sessions only",
        default_binding: "r",
    },
    ShortcutDefinition {
        id: ShortcutActionId::ShowRecentlyFinished,
        category: ShortcutCategory::Navigation,
        label: "Recently Finished",
        description: "Filter sessions that finished recently",
        default_binding: "f",
    },
    ShortcutDefinition {
        id: ShortcutActionId::OpenFeatures,
        category: ShortcutCategory::Navigation,
        label: "Open Features",
        description: "Toggle between chat view and Features",
        default_binding: "Shift+F",
    },
    ShortcutDefinition {
        id: ShortcutActionId::OpenWorkflows,
        category: ShortcutCategory::Navigation,
        label: "Open Workflows",
        description: "Toggle between chat view and Workflows",
        default_binding: "w",
    },
    ShortcutDefinition {
        id: ShortcutActionId::OpenExtensions,
        category: ShortcutCategory::Navigation,
        label: "Open Extensions",
        description: "Toggle between chat view and Extensions",
        default_binding: "e",
    },
    ShortcutDefinition {
        id: ShortcutActionId::OpenPullRequests,
        category: ShortcutCategory::Navigation,
        label: "Open Merge / Pull Request",
        description: "Toggle between chat view and Merge / Pull Request",
        default_binding: "p",
    },
    ShortcutDefinition {
        id: ShortcutActionId::ToggleDiffView,
        category: ShortcutCategory::Chat,
        label: "Toggle Git Diff",
        description: "Toggle between chat and Git diff for the current session",
        default_binding: "d",
    },
    ShortcutDefinition {
        id: ShortcutActionId::FocusPrompt,
        category: ShortcutCategory::Chat,
        label: "Focus Prompt Input",
        description: "Switch to chat view and focus the prompt composer",
        default_binding: "/",
    },
    ShortcutDefinition {
        id: ShortcutActionId::NewSession,
        category: ShortcutCategory::Workspace,
        label: "New Session",
        description: "Open a draft to create a new session",
        default_binding: "n",
    },
    ShortcutDefinition {
        id: ShortcutActionId::SplitRight,
        category: ShortcutCategory::Workspace,
        label: "Split Pane Right",
        description: "Split the focused pane horizontally",
        default_binding: "\\",
    },
    ShortcutDefinition {
        id: ShortcutActionId::SplitDown,
        category: ShortcutCategory::Workspace,
        label: "Split Pane Down",
        description: "Split the focused pane vertically",
        default_binding: "-",
    },
    ShortcutDefinition {
        id: ShortcutActionId::FocusNextPane,
        category: ShortcutCategory::Workspace,
        label: "Focus Next Pane",
        description: "Cycle focus across open split panes",
        default_binding: "]",
    },
    ShortcutDefinition {
        id: ShortcutActionId::ClosePane,
        category: ShortcutCategory::Workspace,
        label: "Close Current Pane",
        description: "Close the focused pane without deleting the session",
        default_binding: "x",
    },
    ShortcutDefinition {
        id: ShortcutActionId::OpenSettings,
        category: ShortcutCategory::Workspace,
        label: "Open Settings",
        description: "Open or close the Settings dialog",
        default_binding: "Mod+,",
    },
    ShortcutDefinition {
        id: ShortcutActionId::ToggleTheme,
        category: ShortcutCategory::Workspace,
        label: "Toggle Theme",
        description: "Switch between Dark and Light mode",
        default_binding: "t",
    },
    ShortcutDefinition {
        id: ShortcutActionId::OpenShortcutsHelp,
        category: ShortcutCategory::Help,
        label: "Keyboard Shortcuts Help",
        description: "Show or close the keyboard shortcuts dialog",
        default_binding: "?",
    },
];

pub fn definition_for(action: ShortcutActionId) -> &'static ShortcutDefinition {
    SHORTCUT_DEFINITIONS
        .iter()
        .find(|def| def.id == action)
        .expect("every ShortcutActionId has a static definition")
}

/// User overrides map:
/// - absent key: use `default_binding`
/// - `Some(None)`: explicitly unassigned
/// - `Some(Some(canonical))`: custom binding string
pub type ShortcutOverrides = HashMap<ShortcutActionId, Option<String>>;

/// Parsed representation of a canonical shortcut string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedBinding {
    pub mod_key: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: String,
}

fn is_modifier_required_key(key: &str) -> bool {
    matches!(key, "Tab" | "Enter" | "Space")
}

fn is_pure_modifier_token(lower: &str) -> bool {
    matches!(
        lower,
        "mod"
            | "cmd"
            | "command"
            | "meta"
            | "super"
            | "win"
            | "ctrl"
            | "control"
            | "alt"
            | "option"
            | "opt"
            | "shift"
            | "os"
            | "altgraph"
            | "process"
            | "unidentified"
            | "fn"
    )
}

fn is_shifted_punctuation_char(ch: char) -> bool {
    !ch.is_ascii_alphanumeric() && !ch.is_whitespace() && !ch.is_control()
}

fn canonicalize_key_token(raw_key: &str, has_modifiers: bool) -> Option<String> {
    let trimmed = if raw_key == " " { " " } else { raw_key.trim() };
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "escape" | "esc" | "dead") || is_pure_modifier_token(&lower) {
        return None;
    }
    let special = match lower.as_str() {
        "space" | " " => Some("Space"),
        "enter" | "return" => Some("Enter"),
        "tab" => Some("Tab"),
        "backspace" => Some("Backspace"),
        "delete" => Some("Delete"),
        "arrowup" | "up" => Some("ArrowUp"),
        "arrowdown" | "down" => Some("ArrowDown"),
        "arrowleft" | "left" => Some("ArrowLeft"),
        "arrowright" | "right" => Some("ArrowRight"),
        "home" => Some("Home"),
        "end" => Some("End"),
        "pageup" => Some("PageUp"),
        "pagedown" => Some("PageDown"),
        "plus" => Some("+"),
        _ => None,
    };
    if let Some(canon) = special {
        if !has_modifiers && is_modifier_required_key(canon) {
            return None;
        }
        return Some(canon.to_string());
    }
    if let Some(rest) = lower.strip_prefix('f')
        && let Ok(num) = rest.parse::<u8>()
        && (1..=12).contains(&num)
        && rest.chars().all(|c| c.is_ascii_digit())
    {
        return Some(format!("F{num}"));
    }
    let mut chars = trimmed.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    if ch.is_ascii_alphabetic() {
        return Some(if has_modifiers {
            ch.to_ascii_uppercase().to_string()
        } else {
            ch.to_ascii_lowercase().to_string()
        });
    }
    if ch.is_control() {
        return None;
    }
    Some(ch.to_string())
}

fn format_parsed(parsed: &ParsedBinding) -> String {
    let mut parts = Vec::with_capacity(5);
    if parsed.mod_key {
        parts.push("Mod");
    }
    if parsed.ctrl {
        parts.push("Ctrl");
    }
    if parsed.alt {
        parts.push("Alt");
    }
    if parsed.shift {
        parts.push("Shift");
    }
    parts.push(&parsed.key);
    parts.join("+")
}

pub fn parse_binding(raw: &str) -> Option<ParsedBinding> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let tokens: Vec<&str> = if trimmed == "+" {
        vec!["+"]
    } else if let Some(prefix) = trimmed.strip_suffix("++") {
        let mut list: Vec<&str> = prefix.split('+').collect();
        list.push("+");
        list
    } else {
        trimmed.split('+').collect()
    };

    let mut mod_key = false;
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut raw_key: Option<&str> = None;

    for (idx, part) in tokens.iter().enumerate() {
        let part = part.trim();
        if part.is_empty() {
            return None;
        }
        let is_last = idx + 1 == tokens.len();
        let lower = part.to_ascii_lowercase();
        if !is_last {
            match lower.as_str() {
                "mod" | "cmd" | "command" | "meta" | "super" | "win" => mod_key = true,
                "ctrl" | "control" => ctrl = true,
                "alt" | "option" | "opt" => alt = true,
                "shift" => shift = true,
                _ => return None,
            }
        } else {
            if is_pure_modifier_token(&lower) {
                return None;
            }
            raw_key = Some(part);
        }
    }

    let raw_key = raw_key?;
    let has_primary_mod = mod_key || ctrl || alt;
    let has_any_mod = has_primary_mod || shift;
    let key = canonicalize_key_token(raw_key, has_any_mod)?;

    // Shifted punctuation without primary modifiers stays as the literal glyph (e.g. `Shift+?` -> `?`).
    if shift && !has_primary_mod {
        let mut chars = key.chars();
        if let Some(ch) = chars.next()
            && chars.next().is_none()
            && is_shifted_punctuation_char(ch)
        {
            shift = false;
        }
    }

    Some(ParsedBinding {
        mod_key,
        ctrl,
        alt,
        shift,
        key,
    })
}

pub fn canonicalize_binding(raw: &str) -> Option<String> {
    parse_binding(raw).map(|parsed| format_parsed(&parsed))
}

pub fn keystroke_to_binding(ks: &Keystroke) -> Option<String> {
    let mods = ks.modifiers;
    let has_primary_mod = mods.platform || mods.control || mods.alt;

    // On macOS, GPUI emits `{ key: "/", shift: true, key_char: Some("?") }` for `?`.
    if !has_primary_mod && let Some(key_char) = ks.key_char.as_deref() {
        let mut chars = key_char.chars();
        if let Some(ch) = chars.next()
            && chars.next().is_none()
            && is_shifted_punctuation_char(ch)
        {
            return canonicalize_key_token(key_char, false);
        }
    }

    let has_any_mod = has_primary_mod || mods.shift;
    let key = canonicalize_key_token(&ks.key, has_any_mod)?;
    let mut shift = mods.shift;
    if shift && !has_primary_mod {
        let mut chars = key.chars();
        if let Some(ch) = chars.next()
            && chars.next().is_none()
            && is_shifted_punctuation_char(ch)
        {
            shift = false;
        }
    }

    Some(format_parsed(&ParsedBinding {
        mod_key: mods.platform,
        ctrl: mods.control,
        alt: mods.alt,
        shift,
        key,
    }))
}

#[cfg(test)]
pub fn matches_binding(ks: &Keystroke, binding: &str) -> bool {
    let Some(expected) = canonicalize_binding(binding) else {
        return false;
    };
    keystroke_to_binding(ks).as_deref() == Some(expected.as_str())
}

pub fn format_binding_mac(binding: Option<&str>) -> Option<String> {
    let parsed = parse_binding(binding?)?;
    let mut out = String::new();
    if parsed.mod_key {
        out.push('⌘');
    }
    if parsed.ctrl {
        out.push('⌃');
    }
    if parsed.alt {
        out.push('⌥');
    }
    if parsed.shift {
        out.push('⇧');
    }
    let display_key = match parsed.key.as_str() {
        "ArrowUp" => "↑",
        "ArrowDown" => "↓",
        "ArrowLeft" => "←",
        "ArrowRight" => "→",
        "Enter" => "↵",
        "Backspace" => "⌫",
        "Delete" => "⌦",
        "Tab" => "⇥",
        other => other,
    };
    out.push_str(display_key);
    Some(out)
}

pub fn resolve_effective_bindings(
    overrides: &ShortcutOverrides,
) -> HashMap<ShortcutActionId, Option<String>> {
    let mut out = HashMap::with_capacity(SHORTCUT_DEFINITIONS.len());
    for def in SHORTCUT_DEFINITIONS {
        let effective = match overrides.get(&def.id) {
            Some(Some(custom)) => canonicalize_binding(custom),
            Some(None) => None,
            None => canonicalize_binding(def.default_binding),
        };
        out.insert(def.id, effective);
    }
    out
}

pub fn find_conflicting_action(
    action: ShortcutActionId,
    binding: &str,
    effective: &HashMap<ShortcutActionId, Option<String>>,
) -> Option<ShortcutActionId> {
    let target = canonicalize_binding(binding)?;
    for def in SHORTCUT_DEFINITIONS {
        if def.id == action {
            continue;
        }
        if effective.get(&def.id).and_then(Option::as_deref) == Some(target.as_str()) {
            return Some(def.id);
        }
    }
    None
}

pub fn is_system_reserved_binding(binding: &str) -> bool {
    let Some(canon) = canonicalize_binding(binding) else {
        return false;
    };
    matches!(
        canon.as_str(),
        "Mod+Q" | "Mod+W" | "Mod+H" | "Mod+M" | "Mod+Shift+W"
    )
}

pub fn is_text_editing_reserved_binding(binding: &str) -> bool {
    let Some(canon) = canonicalize_binding(binding) else {
        return false;
    };
    matches!(
        canon.as_str(),
        "Mod+A"
            | "Mod+C"
            | "Mod+V"
            | "Mod+X"
            | "Mod+Z"
            | "Mod+Shift+Z"
            | "ArrowLeft"
            | "ArrowRight"
            | "ArrowUp"
            | "ArrowDown"
            | "Shift+ArrowLeft"
            | "Shift+ArrowRight"
            | "Shift+ArrowUp"
            | "Shift+ArrowDown"
            | "Backspace"
            | "Delete"
            | "Home"
            | "End"
    )
}

pub fn binding_requires_non_input_focus(binding: &str) -> bool {
    match parse_binding(binding) {
        Some(parsed) => !(parsed.mod_key || parsed.ctrl || parsed.alt),
        None => true,
    }
}

pub fn load_shortcut_overrides(store: &SettingsStore) -> ShortcutOverrides {
    let Ok(Some(raw)) = store.get_kv(SHORTCUTS_SETTING_BUCKET, SHORTCUTS_SETTING_KEY) else {
        return ShortcutOverrides::new();
    };
    let Ok(parsed_map) = serde_json::from_str::<HashMap<String, Option<String>>>(&raw) else {
        return ShortcutOverrides::new();
    };
    let mut out = ShortcutOverrides::new();
    for (key, value) in parsed_map {
        let Ok(action_id) =
            serde_json::from_value::<ShortcutActionId>(serde_json::Value::String(key))
        else {
            continue;
        };
        match value {
            None => {
                out.insert(action_id, None);
            }
            Some(raw_binding) => {
                if let Some(canon) = canonicalize_binding(&raw_binding) {
                    out.insert(action_id, Some(canon));
                }
            }
        }
    }
    out
}

pub fn save_shortcut_overrides(
    store: &SettingsStore,
    overrides: &ShortcutOverrides,
) -> Result<(), String> {
    let payload = serde_json::to_string(overrides)
        .map_err(|err| format!("Failed to serialize shortcuts: {err}"))?;
    store
        .set_kv(SHORTCUTS_SETTING_BUCKET, SHORTCUTS_SETTING_KEY, &payload)
        .map_err(|err| format!("Failed to save shortcuts: {err}"))
}

/// Active tab inside the shortcuts modal dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShortcutsModalTab {
    #[default]
    Help,
    Customize,
}

/// Pending conflict prompt when user tries to assign an already-used binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutConflictPending {
    pub action: ShortcutActionId,
    pub binding: String,
    pub conflicting_action: ShortcutActionId,
}

/// Pure UI state for the shortcuts help & customization modal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShortcutsModalState {
    pub tab: ShortcutsModalTab,
    pub recording_action: Option<ShortcutActionId>,
    pub pending_conflict: Option<ShortcutConflictPending>,
    pub error: Option<String>,
}

/// Result returned when processing a recorded binding during shortcut capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordBindingOutcome {
    Ignored,
    Assigned,
    Conflict,
}

impl ShortcutsModalState {
    pub fn open(&mut self, tab: ShortcutsModalTab) {
        self.tab = tab;
        self.recording_action = None;
        self.pending_conflict = None;
        self.error = None;
    }

    pub fn set_tab(&mut self, tab: ShortcutsModalTab) {
        self.tab = tab;
        self.recording_action = None;
        self.pending_conflict = None;
        self.error = None;
    }

    pub fn start_recording(&mut self, action: ShortcutActionId) {
        self.pending_conflict = None;
        self.error = None;
        if self.recording_action == Some(action) {
            self.recording_action = None;
        } else {
            self.recording_action = Some(action);
        }
    }

    pub fn cancel_recording(&mut self) {
        self.recording_action = None;
        self.pending_conflict = None;
        self.error = None;
    }

    pub fn cancel_conflict(&mut self) {
        self.pending_conflict = None;
    }

    pub fn apply_recorded_binding(
        &mut self,
        overrides: &mut ShortcutOverrides,
        raw_binding: &str,
    ) -> RecordBindingOutcome {
        let Some(action) = self.recording_action else {
            return RecordBindingOutcome::Ignored;
        };
        let Some(canon) = canonicalize_binding(raw_binding) else {
            return RecordBindingOutcome::Ignored;
        };
        let effective = resolve_effective_bindings(overrides);
        if let Some(conflicting_action) = find_conflicting_action(action, &canon, &effective) {
            self.pending_conflict = Some(ShortcutConflictPending {
                action,
                binding: canon,
                conflicting_action,
            });
            self.recording_action = None;
            return RecordBindingOutcome::Conflict;
        }
        if canon == definition_for(action).default_binding {
            overrides.remove(&action);
        } else {
            overrides.insert(action, Some(canon));
        }
        self.recording_action = None;
        self.pending_conflict = None;
        self.error = None;
        RecordBindingOutcome::Assigned
    }

    pub fn confirm_reassign(&mut self, overrides: &mut ShortcutOverrides) -> bool {
        let Some(conflict) = self.pending_conflict.take() else {
            return false;
        };
        overrides.insert(conflict.conflicting_action, None);
        overrides.insert(conflict.action, Some(conflict.binding));
        self.error = None;
        true
    }

    pub fn unassign(&mut self, overrides: &mut ShortcutOverrides, action: ShortcutActionId) {
        overrides.insert(action, None);
        if self.recording_action == Some(action) {
            self.recording_action = None;
        }
        if self
            .pending_conflict
            .as_ref()
            .is_some_and(|c| c.action == action)
        {
            self.pending_conflict = None;
        }
        self.error = None;
    }

    pub fn reset_one(&mut self, overrides: &mut ShortcutOverrides, action: ShortcutActionId) {
        overrides.remove(&action);
        if self.recording_action == Some(action) {
            self.recording_action = None;
        }
        if self
            .pending_conflict
            .as_ref()
            .is_some_and(|c| c.action == action)
        {
            self.pending_conflict = None;
        }
        self.error = None;
    }

    pub fn reset_all(&mut self, overrides: &mut ShortcutOverrides) {
        overrides.clear();
        self.recording_action = None;
        self.pending_conflict = None;
        self.error = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers;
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
                "agent-desk-shortcuts-{label}-{}-{nanos}",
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

    fn ks(key: &str, key_char: Option<&str>, mods: Modifiers) -> Keystroke {
        Keystroke {
            modifiers: mods,
            key: key.to_string(),
            key_char: key_char.map(str::to_string),
        }
    }

    #[test]
    fn parse_and_canonicalize_bindings_handle_modifiers_punctuation_and_rejections() {
        assert_eq!(canonicalize_binding("cmd+k").as_deref(), Some("Mod+K"));
        assert_eq!(
            canonicalize_binding("Mod+Shift+k").as_deref(),
            Some("Mod+Shift+K")
        );
        assert_eq!(canonicalize_binding("Mod++").as_deref(), Some("Mod++"));
        assert_eq!(canonicalize_binding("+").as_deref(), Some("+"));
        assert_eq!(canonicalize_binding("R").as_deref(), Some("r"));
        assert_eq!(canonicalize_binding("Shift+?").as_deref(), Some("?"));
        assert_eq!(canonicalize_binding("?").as_deref(), Some("?"));
        assert_eq!(
            canonicalize_binding("mod+left").as_deref(),
            Some("Mod+ArrowLeft")
        );

        // Rejected tokens
        assert_eq!(canonicalize_binding("Escape"), None);
        assert_eq!(canonicalize_binding("Mod+Escape"), None);
        assert_eq!(canonicalize_binding("Dead"), None);
        assert_eq!(canonicalize_binding("Shift"), None);
        assert_eq!(canonicalize_binding("Space"), None);
        assert_eq!(canonicalize_binding("Tab"), None);
        assert_eq!(canonicalize_binding("Enter"), None);
        assert_eq!(
            canonicalize_binding("Mod+Space").as_deref(),
            Some("Mod+Space")
        );
    }

    #[test]
    fn keystroke_to_binding_and_match_handle_macos_question_mark_and_mod_combos() {
        let shift_only = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        let q_ks = ks("/", Some("?"), shift_only);
        assert_eq!(keystroke_to_binding(&q_ks).as_deref(), Some("?"));
        assert!(matches_binding(&q_ks, "?"));
        assert!(!matches_binding(&q_ks, "/"));

        let slash_ks = ks("/", Some("/"), Modifiers::default());
        assert_eq!(keystroke_to_binding(&slash_ks).as_deref(), Some("/"));
        assert!(matches_binding(&slash_ks, "/"));

        let cmd_k = ks(
            "k",
            None,
            Modifiers {
                platform: true,
                ..Modifiers::default()
            },
        );
        assert_eq!(keystroke_to_binding(&cmd_k).as_deref(), Some("Mod+K"));
        assert!(matches_binding(&cmd_k, "Mod+K"));

        let cmd_shift_k = ks(
            "k",
            None,
            Modifiers {
                platform: true,
                shift: true,
                ..Modifiers::default()
            },
        );
        assert_eq!(
            keystroke_to_binding(&cmd_shift_k).as_deref(),
            Some("Mod+Shift+K")
        );
        assert!(matches_binding(&cmd_shift_k, "Mod+Shift+K"));
        assert!(!matches_binding(&cmd_shift_k, "Mod+K"));
    }

    #[test]
    fn format_and_reserved_helpers_behave_as_expected() {
        assert_eq!(
            format_binding_mac(Some("Mod+Shift+ArrowLeft")).as_deref(),
            Some("⌘⇧←")
        );
        assert_eq!(format_binding_mac(Some("?")).as_deref(), Some("?"));
        assert_eq!(format_binding_mac(Some("Mod+,")).as_deref(), Some("⌘,"));
        assert_eq!(format_binding_mac(Some("Mod+1")).as_deref(), Some("⌘1"));
        assert_eq!(format_binding_mac(Some("Mod+2")).as_deref(), Some("⌘2"));
        assert_eq!(format_binding_mac(Some("Mod+3")).as_deref(), Some("⌘3"));
        assert_eq!(format_binding_mac(None), None);

        // Every default binding in SHORTCUT_DEFINITIONS must be unique and canonical.
        let mut seen = std::collections::HashSet::new();
        for def in SHORTCUT_DEFINITIONS {
            let canonical = canonicalize_binding(def.default_binding)
                .unwrap_or_else(|| panic!("invalid default binding for {:?}", def.id));
            assert!(
                seen.insert(canonical.clone()),
                "duplicate default binding {canonical} for {:?}",
                def.id
            );
        }

        assert!(is_system_reserved_binding("Mod+Q"));
        assert!(is_system_reserved_binding("Mod+W"));
        assert!(!is_system_reserved_binding("Mod+K"));

        assert!(is_text_editing_reserved_binding("Mod+A"));
        assert!(is_text_editing_reserved_binding("ArrowLeft"));
        assert!(!is_text_editing_reserved_binding("Mod+K"));

        assert!(binding_requires_non_input_focus("r"));
        assert!(binding_requires_non_input_focus("?"));
        assert!(binding_requires_non_input_focus("Shift+R"));
        assert!(!binding_requires_non_input_focus("Mod+K"));
    }

    #[test]
    fn conflict_detection_reassign_unassign_and_reset_flow() {
        let mut overrides = ShortcutOverrides::new();
        let mut modal = ShortcutsModalState::default();
        modal.open(ShortcutsModalTab::Customize);

        modal.start_recording(ShortcutActionId::ToggleSidebar);
        let outcome = modal.apply_recorded_binding(&mut overrides, "n");
        assert_eq!(outcome, RecordBindingOutcome::Conflict);
        let pending = modal.pending_conflict.clone().expect("conflict pending");
        assert_eq!(pending.conflicting_action, ShortcutActionId::NewSession);

        assert!(modal.confirm_reassign(&mut overrides));
        let eff = resolve_effective_bindings(&overrides);
        assert_eq!(eff[&ShortcutActionId::ToggleSidebar].as_deref(), Some("n"));
        assert_eq!(eff[&ShortcutActionId::NewSession], None);

        modal.unassign(&mut overrides, ShortcutActionId::ToggleSidebar);
        assert_eq!(
            resolve_effective_bindings(&overrides)[&ShortcutActionId::ToggleSidebar],
            None
        );

        modal.reset_one(&mut overrides, ShortcutActionId::ToggleSidebar);
        assert_eq!(
            resolve_effective_bindings(&overrides)[&ShortcutActionId::ToggleSidebar].as_deref(),
            Some("Mod+B")
        );

        modal.reset_all(&mut overrides);
        assert!(overrides.is_empty());

        // Rebinding an action back to its default clears the override instead of storing a redundant entry.
        modal.start_recording(ShortcutActionId::ToggleSidebar);
        let outcome_default = modal.apply_recorded_binding(&mut overrides, "Mod+B");
        assert_eq!(outcome_default, RecordBindingOutcome::Assigned);
        assert!(!overrides.contains_key(&ShortcutActionId::ToggleSidebar));
    }

    #[test]
    fn sqlite_roundtrip_and_corrupted_entries_are_safe() {
        let dir = TempDir::new("sqlite");
        let store = SettingsStore::open(dir.path().join("state.db")).expect("open store");
        assert!(load_shortcut_overrides(&store).is_empty());

        let mut overrides = ShortcutOverrides::new();
        overrides.insert(ShortcutActionId::ToggleSidebar, Some("[".to_string()));
        overrides.insert(ShortcutActionId::OpenWorkflows, None);
        save_shortcut_overrides(&store, &overrides).expect("save overrides");

        let loaded = load_shortcut_overrides(&store);
        assert_eq!(
            loaded.get(&ShortcutActionId::ToggleSidebar),
            Some(&Some("[".to_string()))
        );
        assert_eq!(loaded.get(&ShortcutActionId::OpenWorkflows), Some(&None));

        // Corrupt JSON with unknown action id and invalid binding must never panic.
        store
            .set_kv(
                SHORTCUTS_SETTING_BUCKET,
                SHORTCUTS_SETTING_KEY,
                r#"{"unknownAction":"x","toggleSidebar":"Escape","newSession":"Mod+N"}"#,
            )
            .expect("write raw json");
        let safe = load_shortcut_overrides(&store);
        assert_eq!(
            safe.get(&ShortcutActionId::NewSession),
            Some(&Some("Mod+N".to_string()))
        );
        assert!(!safe.contains_key(&ShortcutActionId::ToggleSidebar));
    }
}
