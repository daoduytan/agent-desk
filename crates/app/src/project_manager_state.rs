use std::path::Path;

use agent_desk_core::models::{DirListing, EditorInfo, EditorsSnapshot};
use agent_desk_core::projectfs::{parse_and_validate_clone_url, validate_project_name};

/// Active tab inside the Desktop Project & Editors Manager modal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProjectManagerTab {
    #[default]
    ImportLocal,
    CreateLocal,
    CloneGit,
    ManageAndEditors,
}

/// Target project pending inline hide confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDeleteTarget {
    pub name: String,
    pub path: String,
    pub project_id: Option<String>,
}

/// Pure UI state for the Project & Editors Manager modal (testable without GPUI/GPU).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectManagerState {
    pub active_tab: ProjectManagerTab,
    pub browse_path: String,
    pub browse_listing: Option<DirListing>,
    pub browse_loading: bool,
    pub browse_error: Option<String>,
    pub create_name_draft: String,
    pub create_parent_draft: String,
    pub create_init_git: bool,
    pub show_create_browser: bool,
    pub clone_url_draft: String,
    pub clone_parent_draft: String,
    pub clone_folder_draft: String,
    pub clone_account_id: Option<String>,
    pub clone_token_draft: String,
    pub clone_folder_custom: bool,
    pub show_clone_token: bool,
    pub default_workspace_dir_draft: String,
    pub confirm_hide_project: Option<ProjectDeleteTarget>,
    pub confirm_clean_idle: bool,
    pub busy: bool,
    pub error: Option<String>,
    pub notice: Option<String>,
}

impl Default for ProjectManagerState {
    fn default() -> Self {
        Self {
            active_tab: ProjectManagerTab::ImportLocal,
            browse_path: String::new(),
            browse_listing: None,
            browse_loading: false,
            browse_error: None,
            create_name_draft: String::new(),
            create_parent_draft: String::new(),
            create_init_git: true,
            show_create_browser: false,
            clone_url_draft: String::new(),
            clone_parent_draft: String::new(),
            clone_folder_draft: String::new(),
            clone_account_id: None,
            clone_token_draft: String::new(),
            clone_folder_custom: false,
            show_clone_token: false,
            default_workspace_dir_draft: String::new(),
            confirm_hide_project: None,
            confirm_clean_idle: false,
            busy: false,
            error: None,
            notice: None,
        }
    }
}

impl ProjectManagerState {
    /// Resets transient form drafts and selects `tab` when opening the modal.
    pub fn reset_for_open(&mut self, tab: ProjectManagerTab, default_ws_dir: &str) {
        let base_dir = default_ws_dir.trim().to_string();
        self.active_tab = tab;
        self.browse_path = base_dir.clone();
        self.browse_error = None;
        self.create_name_draft.clear();
        self.create_parent_draft = base_dir.clone();
        self.create_init_git = true;
        self.show_create_browser = false;
        self.clone_url_draft.clear();
        self.clone_parent_draft = base_dir.clone();
        self.clone_folder_draft.clear();
        self.clone_account_id = None;
        self.clear_sensitive_drafts();
        self.clone_folder_custom = false;
        self.default_workspace_dir_draft = base_dir;
        self.confirm_hide_project = None;
        self.confirm_clean_idle = false;
        self.busy = false;
        self.error = None;
        self.notice = None;
    }

    /// Clears sensitive ephemeral credentials (PAT) and hides reveal toggle.
    pub fn clear_sensitive_drafts(&mut self) {
        self.clone_token_draft.clear();
        self.show_clone_token = false;
    }

    /// Computes the effective folder name for Clone Git (custom override or derived from URL).
    pub fn derived_clone_folder_name(&self) -> String {
        if self.clone_folder_custom {
            let custom = self.clone_folder_draft.trim();
            if !custom.is_empty() {
                return custom.to_string();
            }
        }
        parse_and_validate_clone_url(&self.clone_url_draft)
            .map(|parsed| parsed.default_folder_name)
            .unwrap_or_default()
    }

    /// Returns the preview target path for creating a new local project.
    pub fn create_target_preview(&self) -> String {
        join_path_preview(&self.create_parent_draft, &self.create_name_draft)
    }

    /// Returns the preview target path for cloning a Git repository.
    pub fn clone_target_preview(&self) -> String {
        let folder = self.derived_clone_folder_name();
        join_path_preview(&self.clone_parent_draft, &folder)
    }

    /// Returns `true` when the Create Local form is valid and idle.
    pub fn can_submit_create(&self) -> bool {
        !self.busy
            && !self.create_parent_draft.trim().is_empty()
            && validate_project_name(&self.create_name_draft).is_ok()
    }

    /// Returns `true` when the Clone Git form is valid and idle.
    pub fn can_submit_clone(&self) -> bool {
        if self.busy || self.clone_parent_draft.trim().is_empty() {
            return false;
        }
        let Ok(parsed) = parse_and_validate_clone_url(&self.clone_url_draft) else {
            return false;
        };
        let folder = if self.clone_folder_custom && !self.clone_folder_draft.trim().is_empty() {
            self.clone_folder_draft.trim()
        } else {
            parsed.default_folder_name.as_str()
        };
        validate_project_name(folder).is_ok()
    }

    /// Resolves the active default editor from an [`EditorsSnapshot`].
    pub fn resolve_default_editor(editors: &EditorsSnapshot) -> Option<&EditorInfo> {
        if editors.editors.is_empty() {
            return None;
        }
        let wanted = editors.default_editor.trim();
        if !wanted.is_empty()
            && let Some(found) = editors.editors.iter().find(|e| e.id == wanted)
        {
            return Some(found);
        }
        editors.editors.first()
    }
}

fn join_path_preview(parent: &str, name: &str) -> String {
    let clean_parent = parent.trim().trim_end_matches('/');
    let clean_name = name.trim().trim_start_matches('/');
    if clean_parent.is_empty() {
        return clean_name.to_string();
    }
    if clean_name.is_empty() {
        return clean_parent.to_string();
    }
    Path::new(clean_parent)
        .join(clean_name)
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_for_open_populates_dirs_and_clears_sensitive_token() {
        let mut state = ProjectManagerState {
            clone_token_draft: "ghp_secret".into(),
            show_clone_token: true,
            clone_folder_custom: true,
            clone_folder_draft: "custom-dir".into(),
            error: Some("old err".into()),
            ..Default::default()
        };
        state.reset_for_open(ProjectManagerTab::CloneGit, "/Users/dev/Documents/ws");
        assert_eq!(state.active_tab, ProjectManagerTab::CloneGit);
        assert_eq!(state.browse_path, "/Users/dev/Documents/ws");
        assert_eq!(state.create_parent_draft, "/Users/dev/Documents/ws");
        assert_eq!(state.clone_parent_draft, "/Users/dev/Documents/ws");
        assert_eq!(state.default_workspace_dir_draft, "/Users/dev/Documents/ws");
        assert!(state.clone_token_draft.is_empty());
        assert!(!state.show_clone_token);
        assert!(!state.clone_folder_custom);
        assert!(state.error.is_none());
    }

    #[test]
    fn previews_validation_and_clone_folder_derivation() {
        let mut state = ProjectManagerState::default();
        state.reset_for_open(ProjectManagerTab::CreateLocal, "/Users/dev/ws/");
        assert!(!state.can_submit_create());
        state.create_name_draft = "alpha-app".into();
        assert!(state.can_submit_create());
        assert_eq!(state.create_target_preview(), "/Users/dev/ws/alpha-app");
        state.create_name_draft = "../bad".into();
        assert!(!state.can_submit_create());

        state.clone_url_draft = "https://github.com/acme/demo-tool.git".into();
        assert_eq!(state.derived_clone_folder_name(), "demo-tool");
        assert_eq!(state.clone_target_preview(), "/Users/dev/ws/demo-tool");
        assert!(state.can_submit_clone());

        state.clone_folder_custom = true;
        state.clone_folder_draft = "my-custom".into();
        assert_eq!(state.derived_clone_folder_name(), "my-custom");
        assert_eq!(state.clone_target_preview(), "/Users/dev/ws/my-custom");
        assert!(state.can_submit_clone());

        state.clone_folder_draft = "-invalid".into();
        assert!(!state.can_submit_clone());

        state.clone_url_draft = "file:///tmp/bad".into();
        assert!(!state.can_submit_clone());
    }

    #[test]
    fn resolve_default_editor_prefers_configured_then_first() {
        let empty = EditorsSnapshot::default();
        assert!(ProjectManagerState::resolve_default_editor(&empty).is_none());

        let snap = EditorsSnapshot {
            local_supported: true,
            default_editor: "zed".into(),
            editors: vec![
                EditorInfo {
                    id: "cursor".into(),
                    name: "Cursor".into(),
                    supports_line_jump: true,
                },
                EditorInfo {
                    id: "zed".into(),
                    name: "Zed".into(),
                    supports_line_jump: true,
                },
            ],
        };
        assert_eq!(
            ProjectManagerState::resolve_default_editor(&snap).map(|e| e.id.as_str()),
            Some("zed")
        );

        let fallback_snap = EditorsSnapshot {
            default_editor: "missing".into(),
            ..snap
        };
        assert_eq!(
            ProjectManagerState::resolve_default_editor(&fallback_snap).map(|e| e.id.as_str()),
            Some("cursor")
        );
    }
}
