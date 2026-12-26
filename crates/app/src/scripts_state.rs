#![allow(dead_code)]

use crate::extensions_state::ExtensionsScopeFilter;
use agent_desk_core::scripts::{
    DEFAULT_SCRIPT_TIMEOUT_SECS, ScriptDefinition, ScriptRunResult, normalize_timeout_secs,
};

fn normalize_ws_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    trimmed.to_string()
}

/// Pure form state for creating or editing an inline [`ScriptDefinition`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptFormState {
    pub editing_id: Option<String>,
    pub name: String,
    pub description: String,
    pub command: String,
    pub is_global: bool,
    pub workspace_path_override: Option<String>,
    pub timeout_secs_input: String,
    pub validation_error: Option<String>,
}

impl Default for ScriptFormState {
    fn default() -> Self {
        Self {
            editing_id: None,
            name: String::new(),
            description: String::new(),
            command: String::new(),
            is_global: true,
            workspace_path_override: None,
            timeout_secs_input: DEFAULT_SCRIPT_TIMEOUT_SECS.to_string(),
            validation_error: None,
        }
    }
}

impl ScriptFormState {
    pub fn from_definition(def: &ScriptDefinition) -> Self {
        Self {
            editing_id: Some(def.id.clone()),
            name: def.name.clone(),
            description: def.description.clone(),
            command: def.command.clone(),
            is_global: def.is_global(),
            workspace_path_override: (!def.is_global()).then(|| def.workspace_path.clone()),
            timeout_secs_input: def.timeout_secs.to_string(),
            validation_error: None,
        }
    }

    pub fn validate_and_build(
        &mut self,
        active_workspace_path: &str,
    ) -> Result<ScriptDefinition, String> {
        let name = self.name.trim().to_string();
        if name.is_empty() {
            let msg = "Script name must not be empty.".to_string();
            self.validation_error = Some(msg.clone());
            return Err(msg);
        }
        let command = self.command.trim().to_string();
        if command.is_empty() {
            let msg = "Script command must not be empty.".to_string();
            self.validation_error = Some(msg.clone());
            return Err(msg);
        }
        let raw_timeout = self
            .timeout_secs_input
            .trim()
            .parse::<u64>()
            .unwrap_or(DEFAULT_SCRIPT_TIMEOUT_SECS);
        let timeout_secs = normalize_timeout_secs(raw_timeout);
        let workspace_path = if self.is_global {
            String::new()
        } else {
            self.workspace_path_override
                .as_deref()
                .filter(|p| !p.trim().is_empty())
                .unwrap_or(active_workspace_path)
                .trim()
                .to_string()
        };

        self.validation_error = None;
        Ok(ScriptDefinition {
            id: self.editing_id.clone().unwrap_or_default(),
            name,
            description: self.description.trim().to_string(),
            command,
            workspace_path,
            timeout_secs,
            ..Default::default()
        })
    }
}

/// Pure, GPU-independent state for the Script Library & Runner UI.
#[derive(Debug, Clone, Default)]
pub struct ScriptsState {
    pub open: bool,
    pub scripts: Vec<ScriptDefinition>,
    pub selected_script_id: Option<String>,
    pub form: ScriptFormState,
    pub form_open: bool,
    pub is_running: bool,
    pub last_run_script_name: String,
    pub last_result: Option<ScriptRunResult>,
    pub last_error: Option<String>,
}

impl ScriptsState {
    /// Returns global scripts plus scripts scoped to `workspace_path`.
    pub fn visible_scripts<'a>(&'a self, workspace_path: &str) -> Vec<&'a ScriptDefinition> {
        self.scripts
            .iter()
            .filter(|s| s.matches_workspace(workspace_path))
            .collect()
    }

    /// Returns scripts filtered by Extensions `scope_filter` and case-insensitive `search_query`.
    pub fn filtered_scripts<'a>(
        &'a self,
        scope_filter: &ExtensionsScopeFilter,
        search_query: &str,
    ) -> Vec<&'a ScriptDefinition> {
        let q = search_query.trim().to_ascii_lowercase();
        self.scripts
            .iter()
            .filter(|s| {
                let scope_ok = match scope_filter {
                    ExtensionsScopeFilter::All => true,
                    ExtensionsScopeFilter::Global => s.is_global(),
                    ExtensionsScopeFilter::Project(ws) => {
                        let target = normalize_ws_path(ws);
                        !s.is_global()
                            && !target.is_empty()
                            && normalize_ws_path(&s.workspace_path) == target
                    }
                };
                if !scope_ok {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                s.name.to_ascii_lowercase().contains(&q)
                    || s.description.to_ascii_lowercase().contains(&q)
                    || s.command.to_ascii_lowercase().contains(&q)
                    || s.workspace_path.to_ascii_lowercase().contains(&q)
            })
            .collect()
    }

    pub fn begin_create(&mut self, default_global: bool) {
        self.begin_create_with_scope(if default_global {
            None
        } else {
            Some(String::new())
        });
    }

    pub fn begin_create_with_scope(&mut self, workspace_path: Option<String>) {
        let is_global = workspace_path.is_none();
        self.form = ScriptFormState {
            is_global,
            workspace_path_override: workspace_path.filter(|p| !p.trim().is_empty()),
            ..Default::default()
        };
        self.form_open = true;
    }

    pub fn begin_edit(&mut self, id: &str) {
        if let Some(def) = self.scripts.iter().find(|s| s.id == id) {
            self.form = ScriptFormState::from_definition(def);
            self.form_open = true;
        }
    }

    pub fn close_form(&mut self) {
        self.form_open = false;
        self.form.validation_error = None;
    }

    pub fn mark_run_started(&mut self, script_id: &str, script_name: &str) {
        self.is_running = true;
        self.selected_script_id = Some(script_id.to_string());
        self.last_run_script_name = script_name.to_string();
        self.last_error = None;
    }

    pub fn mark_run_finished(&mut self, result: ScriptRunResult) {
        self.is_running = false;
        self.last_result = Some(result);
    }

    /// Builds a handoff prompt for the active chat composer when the last run failed.
    ///
    /// Returns `None` when there is no run result or the last run succeeded (0 tokens).
    pub fn build_fix_handoff_prompt(&self) -> Option<String> {
        let result = self.last_result.as_ref()?;
        if result.is_success() {
            return None;
        }
        Some(result.format_agent_handoff_prompt(&self.last_run_script_name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::scripts::ScriptRunStatus;

    #[test]
    fn visible_scripts_filters_global_and_active_workspace() {
        let state = ScriptsState {
            scripts: vec![
                ScriptDefinition {
                    id: "g".into(),
                    name: "Push".into(),
                    command: "git push".into(),
                    ..Default::default()
                },
                ScriptDefinition {
                    id: "a".into(),
                    name: "Build A".into(),
                    command: "cargo build".into(),
                    workspace_path: "/repo/a".into(),
                    ..Default::default()
                },
                ScriptDefinition {
                    id: "b".into(),
                    name: "Build B".into(),
                    command: "npm run build".into(),
                    workspace_path: "/repo/b".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let visible = state.visible_scripts("/repo/a/");
        assert_eq!(visible.len(), 2);
        assert!(visible.iter().any(|s| s.id == "g"));
        assert!(visible.iter().any(|s| s.id == "a"));
        assert!(!visible.iter().any(|s| s.id == "b"));
    }

    #[test]
    fn form_validation_rejects_empty_name_and_command() {
        let mut form = ScriptFormState::default();
        assert!(form.validate_and_build("/repo/a").is_err());
        assert!(form.validation_error.is_some());

        form.name = "Check & Push".into();
        assert!(form.validate_and_build("/repo/a").is_err());

        form.command = "git status && git push".into();
        form.is_global = false;
        form.timeout_secs_input = "0".into();
        let def = form.validate_and_build("/repo/a").unwrap();
        assert_eq!(def.name, "Check & Push");
        assert_eq!(def.workspace_path, "/repo/a");
        assert_eq!(def.timeout_secs, DEFAULT_SCRIPT_TIMEOUT_SECS);
        assert!(form.validation_error.is_none());
    }

    #[test]
    fn build_fix_handoff_prompt_only_triggers_on_failure() {
        let mut state = ScriptsState::default();
        assert!(state.build_fix_handoff_prompt().is_none());

        state.mark_run_started("scr_1", "Check & Push");
        state.mark_run_finished(ScriptRunResult {
            status: ScriptRunStatus::Succeeded,
            exit_code: Some(0),
            stdout: "Everything up-to-date".into(),
            ..Default::default()
        });
        assert!(state.build_fix_handoff_prompt().is_none());

        state.mark_run_finished(ScriptRunResult {
            command: "git push".into(),
            cwd: "/repo/a".into(),
            status: ScriptRunStatus::Failed,
            exit_code: Some(1),
            stderr: "non-fast-forward".into(),
            ..Default::default()
        });
        let prompt = state.build_fix_handoff_prompt().unwrap();
        assert!(prompt.contains("Check & Push"));
        assert!(prompt.contains("exit code: 1"));
        assert!(prompt.contains("non-fast-forward"));
    }

    #[test]
    fn filtered_scripts_respects_scope_filter_and_search() {
        use crate::extensions_state::ExtensionsScopeFilter;

        let state = ScriptsState {
            scripts: vec![
                ScriptDefinition {
                    id: "g".into(),
                    name: "Push All".into(),
                    description: "Global git helper".into(),
                    command: "git push".into(),
                    ..Default::default()
                },
                ScriptDefinition {
                    id: "a".into(),
                    name: "Build App".into(),
                    description: "Compile rust desktop".into(),
                    command: "cargo build".into(),
                    workspace_path: "/repo/a".into(),
                    ..Default::default()
                },
                ScriptDefinition {
                    id: "b".into(),
                    name: "Test Web".into(),
                    description: "Run vitest".into(),
                    command: "npm test".into(),
                    workspace_path: "/repo/b".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        assert_eq!(
            state
                .filtered_scripts(&ExtensionsScopeFilter::All, "")
                .len(),
            3
        );
        let global = state.filtered_scripts(&ExtensionsScopeFilter::Global, "");
        assert_eq!(global.len(), 1);
        assert_eq!(global[0].id, "g");

        let proj_a = state.filtered_scripts(&ExtensionsScopeFilter::Project("/repo/a/".into()), "");
        assert_eq!(proj_a.len(), 1);
        assert_eq!(proj_a[0].id, "a");

        // Search across name, description, command, and workspace_path (case-insensitive)
        assert_eq!(
            state
                .filtered_scripts(&ExtensionsScopeFilter::All, "VITEST")
                .len(),
            1
        );
        assert_eq!(
            state
                .filtered_scripts(&ExtensionsScopeFilter::All, "cargo")
                .len(),
            1
        );
        assert_eq!(
            state
                .filtered_scripts(&ExtensionsScopeFilter::All, "/repo/b")
                .len(),
            1
        );
        assert_eq!(
            state
                .filtered_scripts(&ExtensionsScopeFilter::All, "push all")
                .len(),
            1
        );
    }

    #[test]
    fn form_preserves_target_workspace_on_create_and_edit() {
        let mut state = ScriptsState {
            scripts: vec![ScriptDefinition {
                id: "b".into(),
                name: "Test B".into(),
                command: "cargo test".into(),
                workspace_path: "/repo/b".into(),
                timeout_secs: 60,
                ..Default::default()
            }],
            ..Default::default()
        };

        state.begin_create_with_scope(Some("/repo/b".into()));
        state.form.name = "Lint B".into();
        state.form.command = "cargo clippy".into();
        let created = state.form.validate_and_build("/repo/a").unwrap();
        assert_eq!(created.workspace_path, "/repo/b");

        state.begin_edit("b");
        let edited = state.form.validate_and_build("/repo/a").unwrap();
        assert_eq!(edited.workspace_path, "/repo/b");
    }
}
