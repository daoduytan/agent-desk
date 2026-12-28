use std::collections::{HashMap, HashSet};

use agent_desk_core::extensions::{
    CustomSubagent, ExtensionModelBinding, ExtensionModelMode, ExtensionScope,
    ExtensionSkillRecord, ExtensionSyncTargets, ExtensionsSnapshot, ExtensionsSummary,
    ExternalMCPItem, ExternalSubagentItem, MCPServerPublic, MCPTestResult, MCPTransport,
    ManagedSkillOverlay, SecretKVInput, build_subagent_hidden_context, get_scoped_subagents,
    is_likely_secret_key, parse_leading_subagent_mention,
};
use agent_desk_core::models::AgentType;
use agent_desk_core::skills::SkillInfo;

/// Active tab inside the Desktop GPUI Extensions workspace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExtensionsTab {
    #[default]
    Subagents,
    Skills,
    Mcp,
    Scripts,
}

impl ExtensionsTab {}

/// Scope filter for Extensions listings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ExtensionsScopeFilter {
    #[default]
    All,
    Global,
    Project(String),
}

/// Modal dialog currently active inside Extensions.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ExtensionsModalKind {
    #[default]
    None,
    SubagentEditor,
    SkillEditor,
    SkillOverlayEditor,
    SkillDuplicate,
    McpEditor,
    McpImportJson,
}

/// Target item awaiting two-step inline delete confirmation in Extensions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingExtensionDelete {
    Subagent(String),
    Skill(String),
    Mcp(String),
    Script(String),
}

#[derive(Debug, Clone, Default)]
pub struct SubagentDraft {
    pub editing_id: Option<String>,
    pub handle: String,
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub permission_mode: String,
    pub skill_names_csv: String,
    pub model_binding: ExtensionModelBinding,
    pub scope: ExtensionScope,
    pub workspace_path: String,
    pub sync_targets: ExtensionSyncTargets,
}

#[derive(Debug, Clone, Default)]
pub struct SkillDraft {
    pub editing_path: Option<String>,
    pub slug: String,
    pub description: String,
    pub body: String,
    pub scope: ExtensionScope,
    pub workspace_path: String,
    pub model_binding: ExtensionModelBinding,
    pub sync_targets: ExtensionSyncTargets,
}

#[derive(Debug, Clone, Default)]
pub struct SkillOverlayDraft {
    pub overlay_key: String,
    pub slug: String,
    pub scope: ExtensionScope,
    pub project_id: String,
    pub workspace_path: String,
    pub model_binding: ExtensionModelBinding,
    pub sync_targets: ExtensionSyncTargets,
}

#[derive(Debug, Clone, Default)]
pub struct SkillDuplicateDraft {
    pub source_path: String,
    pub source_slug: String,
    pub target_slug: String,
    pub target_scope: ExtensionScope,
    pub target_workspace_path: String,
}

#[derive(Debug, Clone, Default)]
pub struct McpSecretKvRow {
    pub key: String,
    pub value: String,
    pub is_secret: bool,
    pub preserve_existing: bool,
}

impl McpSecretKvRow {
    pub fn to_input(&self) -> SecretKVInput {
        SecretKVInput {
            key: self.key.trim().to_string(),
            value: self.value.clone(),
            is_secret: self.is_secret,
            preserve_existing: self.preserve_existing,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct McpDraft {
    pub editing_id: Option<String>,
    pub name: String,
    pub description: String,
    pub transport: MCPTransport,
    pub command: String,
    pub args_text: String,
    pub url: String,
    pub env_rows: Vec<McpSecretKvRow>,
    pub header_rows: Vec<McpSecretKvRow>,
    pub new_kv_key: String,
    pub new_kv_value: String,
    pub new_kv_is_secret: bool,
    pub scope: ExtensionScope,
    pub workspace_path: String,
    pub sync_targets: ExtensionSyncTargets,
}

#[derive(Debug, Clone, Default)]
pub struct McpImportJsonDraft {
    pub raw: String,
    pub scope: ExtensionScope,
    pub workspace_path: String,
    pub preview: Vec<MCPServerPublic>,
}

/// Inline Composer pill when a skill's model binding was auto-applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillModelHintState {
    pub skill_name: String,
    pub prev_agent: AgentType,
    pub prev_model: Option<String>,
    pub applied_agent: AgentType,
    pub applied_model: Option<String>,
}

/// Resolved leading `@<handle>` custom subagent mention preview inside the Composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentMentionState {
    pub subagent_id: String,
    pub handle: String,
    pub name: String,
    pub read_only: bool,
    pub body: String,
    pub hidden_context: String,
    pub resolved_agent: Option<AgentType>,
    pub resolved_model: Option<String>,
}

/// Pure, GPU-free state for the Desktop Extensions workspace and Composer hints.
#[derive(Debug, Clone, Default)]
pub struct ExtensionsUiState {
    pub summary: ExtensionsSummary,
    pub snapshot: Option<ExtensionsSnapshot>,
    pub active_tab: ExtensionsTab,
    pub scope_filter: ExtensionsScopeFilter,
    pub sidebar_collapsed: bool,
    pub search_query: String,
    pub loading: bool,
    pub busy: bool,
    pub error: Option<String>,
    pub notice: Option<String>,

    pub active_modal: ExtensionsModalKind,
    pub pending_delete: Option<PendingExtensionDelete>,
    pub subagent_draft: SubagentDraft,
    pub skill_draft: SkillDraft,
    pub skill_overlay_draft: SkillOverlayDraft,
    pub skill_duplicate_draft: SkillDuplicateDraft,
    pub mcp_draft: McpDraft,
    pub mcp_import_draft: McpImportJsonDraft,

    pub mcp_test_results: HashMap<String, MCPTestResult>,
    pub testing_mcp_ids: HashSet<String>,
    pub expanded_mcp_test_id: Option<String>,
    pub draft_test_result: Option<MCPTestResult>,
    pub draft_testing: bool,
}

impl ExtensionsUiState {
    /// Toggles the Extensions vertical scope/project sidebar independently.
    pub fn toggle_sidebar(&mut self) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
    }

    pub fn apply_snapshot(&mut self, snap: ExtensionsSnapshot) {
        self.summary.subagents = snap.subagents.clone();
        self.summary.mcp_count = snap.mcp_servers.len();
        self.summary.external_count = snap
            .external_subagents
            .len()
            .saturating_add(snap.external_mcp_servers.len());
        self.snapshot = Some(snap);
        self.loading = false;
    }

    pub fn apply_summary(&mut self, summary: ExtensionsSummary) {
        self.summary = summary;
    }

    pub fn matches_scope(&self, scope: ExtensionScope, workspace_path: &str) -> bool {
        match &self.scope_filter {
            ExtensionsScopeFilter::All => true,
            ExtensionsScopeFilter::Global => scope == ExtensionScope::Global,
            ExtensionsScopeFilter::Project(ws) => {
                scope == ExtensionScope::Project && workspace_path.trim() == ws.trim()
            }
        }
    }

    fn matches_query(&self, fields: &[&str]) -> bool {
        let q = self.search_query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        fields.iter().any(|f| f.to_ascii_lowercase().contains(&q))
    }

    pub fn filtered_subagents(&self) -> Vec<&CustomSubagent> {
        let src = self
            .snapshot
            .as_ref()
            .map(|s| s.subagents.as_slice())
            .unwrap_or(self.summary.subagents.as_slice());
        src.iter()
            .filter(|s| {
                self.matches_scope(s.scope, &s.workspace_path)
                    && self.matches_query(&[&s.handle, &s.name, &s.description, &s.instructions])
            })
            .collect()
    }

    pub fn filtered_external_subagents(&self) -> Vec<&ExternalSubagentItem> {
        let Some(snap) = &self.snapshot else {
            return Vec::new();
        };
        snap.external_subagents
            .iter()
            .filter(|s| {
                self.matches_scope(s.scope, &s.workspace_path)
                    && self.matches_query(&[&s.handle, &s.name, &s.description, &s.source_path])
            })
            .collect()
    }

    pub fn filtered_skills(&self) -> Vec<&ExtensionSkillRecord> {
        let Some(snap) = &self.snapshot else {
            return Vec::new();
        };
        snap.skills
            .iter()
            .filter(|sk| {
                self.matches_scope(sk.scope, &sk.workspace_path)
                    && self.matches_query(&[&sk.slug, &sk.name, &sk.description, &sk.path])
            })
            .collect()
    }

    pub fn filtered_mcp_servers(&self) -> Vec<&MCPServerPublic> {
        let Some(snap) = &self.snapshot else {
            return Vec::new();
        };
        snap.mcp_servers
            .iter()
            .filter(|m| {
                self.matches_scope(m.scope, &m.workspace_path)
                    && self.matches_query(&[&m.name, &m.description, &m.command, &m.url])
            })
            .collect()
    }

    pub fn filtered_external_mcp(&self) -> Vec<&ExternalMCPItem> {
        let Some(snap) = &self.snapshot else {
            return Vec::new();
        };
        snap.external_mcp_servers
            .iter()
            .filter(|m| {
                self.matches_scope(m.scope, &m.workspace_path)
                    && self.matches_query(&[&m.name, &m.command, &m.url, &m.source_path])
            })
            .collect()
    }

    pub fn default_create_scope(&self, fallback_ws: &str) -> (ExtensionScope, String) {
        match &self.scope_filter {
            ExtensionsScopeFilter::Project(ws) => (ExtensionScope::Project, ws.clone()),
            _ => (ExtensionScope::Global, fallback_ws.to_string()),
        }
    }

    pub fn open_create_subagent(&mut self, fallback_ws: &str) {
        let (scope, ws) = self.default_create_scope(fallback_ws);
        self.subagent_draft = SubagentDraft {
            permission_mode: "default".to_string(),
            scope,
            workspace_path: ws,
            sync_targets: ExtensionSyncTargets::all_enabled(),
            ..Default::default()
        };
        self.error = None;
        self.active_modal = ExtensionsModalKind::SubagentEditor;
    }

    pub fn open_edit_subagent(&mut self, sub: &CustomSubagent) {
        self.subagent_draft = SubagentDraft {
            editing_id: Some(sub.id.clone()),
            handle: sub.handle.clone(),
            name: sub.name.clone(),
            description: sub.description.clone(),
            instructions: sub.instructions.clone(),
            permission_mode: if sub.permission_mode.is_empty() {
                "default".to_string()
            } else {
                sub.permission_mode.clone()
            },
            skill_names_csv: sub.skill_names.join(", "),
            model_binding: sub.model_binding.clone(),
            scope: sub.scope,
            workspace_path: sub.workspace_path.clone(),
            sync_targets: sub.sync_targets,
        };
        self.error = None;
        self.active_modal = ExtensionsModalKind::SubagentEditor;
    }

    pub fn open_create_skill(&mut self, fallback_ws: &str) {
        let (scope, ws) = self.default_create_scope(fallback_ws);
        self.skill_draft = SkillDraft {
            scope,
            workspace_path: ws,
            sync_targets: ExtensionSyncTargets::all_enabled(),
            ..Default::default()
        };
        self.error = None;
        self.active_modal = ExtensionsModalKind::SkillEditor;
    }

    pub fn open_edit_skill(
        &mut self,
        sk: &ExtensionSkillRecord,
        description: String,
        body: String,
    ) {
        self.skill_draft = SkillDraft {
            editing_path: Some(sk.path.clone()),
            slug: sk.slug.clone(),
            description,
            body,
            scope: sk.scope,
            workspace_path: sk.workspace_path.clone(),
            model_binding: sk.model_binding.clone(),
            sync_targets: sk.sync_targets,
        };
        self.error = None;
        self.active_modal = ExtensionsModalKind::SkillEditor;
    }

    pub fn open_skill_overlay(&mut self, sk: &ExtensionSkillRecord) {
        self.skill_overlay_draft = SkillOverlayDraft {
            overlay_key: sk.overlay_key.clone(),
            slug: sk.slug.clone(),
            scope: sk.scope,
            project_id: sk.project_id.clone(),
            workspace_path: sk.workspace_path.clone(),
            model_binding: sk.model_binding.clone(),
            sync_targets: sk.sync_targets,
        };
        self.error = None;
        self.active_modal = ExtensionsModalKind::SkillOverlayEditor;
    }

    pub fn open_duplicate_skill(&mut self, sk: &ExtensionSkillRecord, fallback_ws: &str) {
        self.skill_duplicate_draft = SkillDuplicateDraft {
            source_path: sk.path.clone(),
            source_slug: sk.slug.clone(),
            target_slug: format!("{}-copy", sk.slug),
            target_scope: ExtensionScope::Global,
            target_workspace_path: fallback_ws.to_string(),
        };
        self.error = None;
        self.active_modal = ExtensionsModalKind::SkillDuplicate;
    }

    pub fn open_create_mcp(&mut self, fallback_ws: &str) {
        let (scope, ws) = self.default_create_scope(fallback_ws);
        self.mcp_draft = McpDraft {
            transport: MCPTransport::Stdio,
            scope,
            workspace_path: ws,
            sync_targets: ExtensionSyncTargets::for_scope(scope, true),
            ..Default::default()
        };
        self.draft_test_result = None;
        self.error = None;
        self.active_modal = ExtensionsModalKind::McpEditor;
    }

    pub fn open_edit_mcp(&mut self, srv: &MCPServerPublic) {
        let env_rows = srv
            .env_entries
            .iter()
            .map(|e| McpSecretKvRow {
                key: e.key.clone(),
                value: if e.is_secret {
                    String::new()
                } else {
                    e.value.clone()
                },
                is_secret: e.is_secret,
                preserve_existing: e.is_secret && e.has_value,
            })
            .collect();
        let header_rows = srv
            .header_entries
            .iter()
            .map(|e| McpSecretKvRow {
                key: e.key.clone(),
                value: if e.is_secret {
                    String::new()
                } else {
                    e.value.clone()
                },
                is_secret: e.is_secret,
                preserve_existing: e.is_secret && e.has_value,
            })
            .collect();
        self.mcp_draft = McpDraft {
            editing_id: Some(srv.id.clone()),
            name: srv.name.clone(),
            description: srv.description.clone(),
            transport: srv.transport,
            command: srv.command.clone(),
            args_text: srv.args.join(" "),
            url: srv.url.clone(),
            env_rows,
            header_rows,
            new_kv_key: String::new(),
            new_kv_value: String::new(),
            new_kv_is_secret: false,
            scope: srv.scope,
            workspace_path: srv.workspace_path.clone(),
            sync_targets: srv.sync_targets,
        };
        self.draft_test_result = None;
        self.error = None;
        self.active_modal = ExtensionsModalKind::McpEditor;
    }

    pub fn add_mcp_kv_row(&mut self) {
        let key = self.mcp_draft.new_kv_key.trim().to_string();
        if key.is_empty() {
            return;
        }
        let is_secret = self.mcp_draft.new_kv_is_secret || is_likely_secret_key(&key);
        let row = McpSecretKvRow {
            key,
            value: self.mcp_draft.new_kv_value.clone(),
            is_secret,
            preserve_existing: false,
        };
        if self.mcp_draft.transport == MCPTransport::Stdio {
            self.mcp_draft.env_rows.push(row);
        } else {
            self.mcp_draft.header_rows.push(row);
        }
        self.mcp_draft.new_kv_key.clear();
        self.mcp_draft.new_kv_value.clear();
        self.mcp_draft.new_kv_is_secret = false;
    }

    pub fn open_mcp_import_json(&mut self, fallback_ws: &str) {
        let (scope, ws) = self.default_create_scope(fallback_ws);
        self.mcp_import_draft = McpImportJsonDraft {
            raw: String::new(),
            scope,
            workspace_path: ws,
            preview: Vec::new(),
        };
        self.error = None;
        self.active_modal = ExtensionsModalKind::McpImportJson;
    }

    pub fn close_modal(&mut self) {
        self.active_modal = ExtensionsModalKind::None;
        self.pending_delete = None;
        self.draft_test_result = None;
    }

    /// Resolves a skill's model binding into a Composer [`SkillModelHintState`] if non-inherit.
    pub fn resolve_skill_model_hint(
        &self,
        skill: &SkillInfo,
        current_agent: &AgentType,
        current_model: Option<&str>,
    ) -> Option<SkillModelHintState> {
        let binding = self
            .find_skill_overlay(skill)
            .map(|o| &o.model_binding)
            .filter(|b| b.mode != ExtensionModelMode::Inherit)
            .or_else(|| {
                skill
                    .model_binding
                    .as_ref()
                    .filter(|b| b.mode != ExtensionModelMode::Inherit)
            })?;

        let (applied_agent, applied_model) = match binding.mode {
            ExtensionModelMode::Inherit => return None,
            ExtensionModelMode::PerAgent => {
                let m = binding
                    .models_by_agent
                    .get(current_agent)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                (current_agent.clone(), m)
            }
            ExtensionModelMode::Pinned => {
                let agent = binding
                    .pinned_agent
                    .clone()
                    .unwrap_or_else(|| current_agent.clone());
                let m = Some(binding.pinned_model.trim().to_string()).filter(|s| !s.is_empty());
                (agent, m)
            }
        };

        if applied_agent == *current_agent && applied_model.is_none() {
            return None;
        }
        Some(SkillModelHintState {
            skill_name: skill.name.clone(),
            prev_agent: current_agent.clone(),
            prev_model: current_model.map(ToString::to_string),
            applied_agent,
            applied_model,
        })
    }

    fn find_skill_overlay(&self, skill: &SkillInfo) -> Option<&ManagedSkillOverlay> {
        let name_slug = skill.name.trim().to_ascii_lowercase();
        let norm_path = skill.path.trim().trim_end_matches('/');
        let dir_slug = if norm_path.is_empty() {
            String::new()
        } else {
            norm_path
                .strip_suffix("/SKILL.md")
                .or_else(|| norm_path.strip_suffix("/skill.md"))
                .unwrap_or(norm_path)
                .rsplit('/')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        };

        if !norm_path.is_empty() {
            for ov in &self.summary.skill_overlays {
                if ov.scope != ExtensionScope::Project || ov.workspace_path.trim().is_empty() {
                    continue;
                }
                let ov_slug = ov.slug.trim().to_ascii_lowercase();
                let slug_ok = (!dir_slug.is_empty() && ov_slug == dir_slug)
                    || (!name_slug.is_empty() && ov_slug == name_slug);
                let ov_ws = ov.workspace_path.trim().trim_end_matches('/');
                if slug_ok && (norm_path == ov_ws || norm_path.starts_with(&format!("{ov_ws}/"))) {
                    return Some(ov);
                }
            }
        }

        for slug in [dir_slug.as_str(), name_slug.as_str()] {
            if slug.is_empty() {
                continue;
            }
            if let Some(ov) =
                self.summary.skill_overlays.iter().find(|o| {
                    o.scope == ExtensionScope::Global && o.slug.eq_ignore_ascii_case(slug)
                })
            {
                return Some(ov);
            }
        }
        None
    }

    /// Resolves a leading `@<handle>` custom subagent mention for the given workspace.
    pub fn resolve_composer_subagent_mention(
        &self,
        prompt: &str,
        workspace_path: &str,
        current_agent: &AgentType,
    ) -> Option<SubagentMentionState> {
        let scoped = get_scoped_subagents(&self.summary.subagents, workspace_path, "");
        let (sub, body) = parse_leading_subagent_mention(prompt, &scoped)?;
        let (resolved_agent, resolved_model) = match sub.model_binding.mode {
            ExtensionModelMode::Inherit => (None, None),
            ExtensionModelMode::PerAgent => (
                None,
                sub.model_binding
                    .models_by_agent
                    .get(current_agent)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
            ),
            ExtensionModelMode::Pinned => (
                sub.model_binding.pinned_agent.clone(),
                Some(sub.model_binding.pinned_model.trim().to_string()).filter(|s| !s.is_empty()),
            ),
        };
        Some(SubagentMentionState {
            subagent_id: sub.id.clone(),
            handle: sub.handle.clone(),
            name: sub.name.clone(),
            read_only: sub.permission_mode.eq_ignore_ascii_case("read_only"),
            body,
            hidden_context: build_subagent_hidden_context(sub),
            resolved_agent,
            resolved_model,
        })
    }
}

pub fn format_model_binding_label(b: &ExtensionModelBinding) -> String {
    match b.mode {
        ExtensionModelMode::Inherit => "Inherit".to_string(),
        ExtensionModelMode::Pinned => {
            let agent = b
                .pinned_agent
                .as_ref()
                .map(|a| a.display_name())
                .unwrap_or("Pinned");
            let model = b.pinned_model.trim();
            if model.is_empty() {
                format!("Pinned: {agent}")
            } else {
                format!("Pinned: {agent} ({model})")
            }
        }
        ExtensionModelMode::PerAgent => {
            if b.models_by_agent.is_empty() {
                "CLI Default (Inherit)".to_string()
            } else {
                let mut labels: Vec<&str> = b
                    .models_by_agent
                    .iter()
                    .filter(|(_, v)| !v.trim().is_empty())
                    .map(|(a, _)| a.display_name())
                    .collect();
                labels.sort_unstable();
                if labels.is_empty() {
                    "CLI Default (Inherit)".to_string()
                } else {
                    format!("Theo CLI ({})", labels.join(", "))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::extensions::SecretKVEntry;

    #[test]
    fn filters_scopes_and_preserves_secret_rows_in_mcp_draft() {
        let mut st = ExtensionsUiState::default();
        st.apply_snapshot(ExtensionsSnapshot {
            subagents: vec![
                CustomSubagent {
                    id: "s1".to_string(),
                    handle: "rev".to_string(),
                    name: "Reviewer".to_string(),
                    scope: ExtensionScope::Global,
                    permission_mode: "read_only".to_string(),
                    instructions: "Review carefully".to_string(),
                    ..Default::default()
                },
                CustomSubagent {
                    id: "s2".to_string(),
                    handle: "db".to_string(),
                    name: "DB Helper".to_string(),
                    scope: ExtensionScope::Project,
                    workspace_path: "/ws/alpha".to_string(),
                    ..Default::default()
                },
            ],
            skills: Vec::new(),
            mcp_servers: vec![MCPServerPublic {
                id: "m1".to_string(),
                name: "docs".to_string(),
                transport: MCPTransport::Http,
                url: "https://docs.example/mcp".to_string(),
                header_entries: vec![SecretKVEntry {
                    key: "Authorization".to_string(),
                    value: String::new(),
                    is_secret: true,
                    has_value: true,
                }],
                scope: ExtensionScope::Global,
                ..Default::default()
            }],
            external_subagents: Vec::new(),
            external_mcp_servers: Vec::new(),
        });

        st.scope_filter = ExtensionsScopeFilter::Project("/ws/alpha".to_string());
        assert_eq!(st.filtered_subagents().len(), 1);
        assert_eq!(st.filtered_subagents()[0].handle, "db");

        let srv = st.snapshot.as_ref().unwrap().mcp_servers[0].clone();
        st.open_edit_mcp(&srv);
        assert_eq!(st.active_modal, ExtensionsModalKind::McpEditor);
        assert!(st.mcp_draft.header_rows[0].preserve_existing);
        assert!(st.mcp_draft.header_rows[0].value.is_empty());

        st.mcp_draft.new_kv_key = "X_API_TOKEN".to_string();
        st.mcp_draft.new_kv_value = "tok".to_string();
        st.add_mcp_kv_row();
        assert!(st.mcp_draft.header_rows[1].is_secret);
    }

    #[test]
    fn resolves_skill_model_hint_and_subagent_mention() {
        let mut st = ExtensionsUiState::default();
        st.summary.subagents.push(CustomSubagent {
            id: "sub_r".to_string(),
            handle: "reviewer".to_string(),
            name: "Reviewer".to_string(),
            instructions: "Inspect diffs".to_string(),
            permission_mode: "read_only".to_string(),
            model_binding: ExtensionModelBinding {
                mode: ExtensionModelMode::Pinned,
                pinned_agent: Some(AgentType::Codex),
                pinned_model: "gpt-5.3-codex".to_string(),
                ..Default::default()
            },
            scope: ExtensionScope::Global,
            ..Default::default()
        });
        st.summary.skill_overlays.push(ManagedSkillOverlay {
            overlay_key: "global::skill:tdd".to_string(),
            scope: ExtensionScope::Global,
            slug: "tdd".to_string(),
            model_binding: ExtensionModelBinding {
                mode: ExtensionModelMode::Pinned,
                pinned_agent: Some(AgentType::OpenCode),
                pinned_model: "opencode/sonnet".to_string(),
                ..Default::default()
            },
            ..Default::default()
        });

        let skill = SkillInfo {
            name: "tdd".to_string(),
            description: "TDD".to_string(),
            source: "global".to_string(),
            path: "/home/.agents/skills/tdd/SKILL.md".to_string(),
            workspace_path: String::new(),
            model_binding: None,
        };
        let hint = st
            .resolve_skill_model_hint(&skill, &AgentType::Antigravity, Some("gemini-pro"))
            .expect("hint expected");
        assert_eq!(hint.applied_agent, AgentType::OpenCode);
        assert_eq!(hint.applied_model.as_deref(), Some("opencode/sonnet"));
        assert_eq!(hint.prev_agent, AgentType::Antigravity);

        let mention = st
            .resolve_composer_subagent_mention(
                "@reviewer check main.rs",
                "/ws",
                &AgentType::Antigravity,
            )
            .expect("mention expected");
        assert_eq!(mention.handle, "reviewer");
        assert!(mention.read_only);
        assert_eq!(mention.body, "check main.rs");
        assert_eq!(mention.resolved_agent, Some(AgentType::Codex));
        assert!(mention.hidden_context.contains("Inspect diffs"));
    }

    #[test]
    fn pending_delete_clears_on_close_modal_and_tracks_targets() {
        let mut st = ExtensionsUiState::default();
        assert_eq!(st.pending_delete, None);

        st.pending_delete = Some(PendingExtensionDelete::Subagent("sub_1".into()));
        assert_eq!(
            st.pending_delete,
            Some(PendingExtensionDelete::Subagent("sub_1".into()))
        );
        st.close_modal();
        assert_eq!(st.pending_delete, None);

        st.pending_delete = Some(PendingExtensionDelete::Skill("/tmp/skill".into()));
        assert_eq!(
            st.pending_delete,
            Some(PendingExtensionDelete::Skill("/tmp/skill".into()))
        );
        st.pending_delete = Some(PendingExtensionDelete::Mcp("mcp_1".into()));
        assert_eq!(
            st.pending_delete,
            Some(PendingExtensionDelete::Mcp("mcp_1".into()))
        );
    }
}
