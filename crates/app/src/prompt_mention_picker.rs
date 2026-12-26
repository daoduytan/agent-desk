//! Pure, GPU-free state and ranking engine for the unified composer `PromptMentionPicker`.
//!
//! Ports Go's `web/src/lib/promptMentions.ts` so typing `/`, `@`, `#`, or `$` in the prompt
//! opens a unified autocomplete popover covering:
//! - Built-in coding agents (`@agy`, `@opencode`, `@codex`, `@cline`, `@grok`, `@devin`)
//! - Workspace-scoped custom subagents (`@handle`)
//! - Saved workflow templates (`#workflow` or `/workflow`)
//! - Skills (`/skill` or `$skill`, auto-formatted for Codex vs other agents)
//! - Workspace files (`@path/to/file.rs`)

use std::collections::HashSet;

use agent_desk_core::extensions::{CustomSubagent, ExtensionModelMode};
use agent_desk_core::models::AgentType;
use agent_desk_core::scripts::ScriptDefinition;
use agent_desk_core::skills::SkillInfo;
use agent_desk_core::workflow::WorkflowTemplate;
use agent_desk_core::workspace_files::WorkspaceFileEntry;

use crate::attachment_state::{
    find_excluded_code_ranges, is_base_query_char, is_valid_preceding_boundary,
};
use crate::prompt_mention_bars::{
    BUILTIN_MENTION_SPECS, format_skill_token, parse_agent_mention_prompt_spans,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PromptMentionTrigger {
    Slash,
    At,
    Hash,
    Dollar,
}

impl PromptMentionTrigger {
    pub fn from_char(ch: char) -> Option<Self> {
        match ch {
            '/' => Some(Self::Slash),
            '@' => Some(Self::At),
            '#' => Some(Self::Hash),
            '$' => Some(Self::Dollar),
            _ => None,
        }
    }

    pub fn as_char(self) -> char {
        match self {
            Self::Slash => '/',
            Self::At => '@',
            Self::Hash => '#',
            Self::Dollar => '$',
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PromptMentionCategory {
    Agent,
    Workflow,
    Skill,
    File,
    Script,
}

impl PromptMentionCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::Agent => "Agents",
            Self::Workflow => "Workflows",
            Self::Skill => "Skills",
            Self::File => "Files",
            Self::Script => "Scripts",
        }
    }

    pub fn empty_noun(self) -> &'static str {
        match self {
            Self::Agent => "agents",
            Self::Workflow => "workflows",
            Self::Skill => "skills",
            Self::File => "files",
            Self::Script => "scripts",
        }
    }

    fn order_index(self) -> usize {
        match self {
            Self::Agent => 0,
            Self::Workflow => 1,
            Self::Skill => 2,
            Self::File => 3,
            Self::Script => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PromptMentionFilterTab {
    #[default]
    All,
    Category(PromptMentionCategory),
}

impl PromptMentionFilterTab {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Category(cat) => cat.label(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivePromptMentionQuery {
    pub trigger: PromptMentionTrigger,
    pub start_byte: usize,
    pub end_byte: usize,
    pub query: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionAgentItem {
    pub id: String,
    pub agent_type: AgentType,
    pub handle: String,
    pub display_name: String,
    pub is_subagent: bool,
    pub subagent_description: Option<String>,
    pub read_only: bool,
    pub model_badge: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionWorkflowItem {
    pub id: String,
    pub template_id: String,
    pub name: String,
    pub step_count: usize,
    pub step_summary: String,
    pub project_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionSkillItem {
    pub id: String,
    pub name: String,
    pub formatted_token: String,
    pub source: String,
    pub description: String,
    pub binding_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionScriptItem {
    pub id: String,
    pub name: String,
    pub command: String,
    pub is_global: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptMentionItem {
    Agent(MentionAgentItem),
    Workflow(MentionWorkflowItem),
    Skill(MentionSkillItem),
    File(WorkspaceFileEntry),
    Script(MentionScriptItem),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptMentionSection {
    pub category: PromptMentionCategory,
    pub label: &'static str,
    pub items: Vec<PromptMentionItem>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MentionCategoryCounts {
    pub agent: usize,
    pub workflow: usize,
    pub skill: usize,
    pub file: usize,
    pub script: usize,
}

impl MentionCategoryCounts {
    pub fn total(&self) -> usize {
        self.agent
            .saturating_add(self.workflow)
            .saturating_add(self.skill)
            .saturating_add(self.file)
            .saturating_add(self.script)
    }

    pub fn for_category(&self, cat: PromptMentionCategory) -> usize {
        match cat {
            PromptMentionCategory::Agent => self.agent,
            PromptMentionCategory::Workflow => self.workflow,
            PromptMentionCategory::Skill => self.skill,
            PromptMentionCategory::File => self.file,
            PromptMentionCategory::Script => self.script,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptMentionSectionsResult {
    pub sections: Vec<PromptMentionSection>,
    pub flat_items: Vec<PromptMentionItem>,
    pub available_categories: Vec<PromptMentionCategory>,
    pub counts: MentionCategoryCounts,
}

/// Persistent UI state for the unified prompt mention popup inside `AgentDeskState`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptMentionPopupState {
    pub query: Option<ActivePromptMentionQuery>,
    pub filter_tab: PromptMentionFilterTab,
    pub selected_index: usize,
    pub dismissed_token: Option<(usize, PromptMentionTrigger, String)>,
}

impl PromptMentionPopupState {
    pub fn is_open(&self) -> bool {
        self.query.is_some()
    }

    /// Syncs popup state from the live composer text and cursor byte offset.
    pub fn sync_from_composer(&mut self, text: &str, cursor_byte: usize) {
        let Some(next) = extract_active_prompt_mention_query(text, cursor_byte) else {
            self.query = None;
            self.selected_index = 0;
            self.filter_tab = PromptMentionFilterTab::All;
            self.dismissed_token = None;
            return;
        };

        if let Some((d_start, d_trig, ref d_query)) = self.dismissed_token {
            if d_start == next.start_byte && d_trig == next.trigger && d_query == &next.query {
                self.query = None;
                self.selected_index = 0;
                return;
            }
            self.dismissed_token = None;
        }

        let trigger_changed = self
            .query
            .as_ref()
            .is_some_and(|prev| prev.trigger != next.trigger);
        let same_token = self.query.as_ref().is_some_and(|prev| {
            prev.start_byte == next.start_byte
                && prev.trigger == next.trigger
                && prev.query == next.query
        });
        if trigger_changed || self.query.is_none() {
            self.filter_tab = PromptMentionFilterTab::All;
        }
        if !same_token {
            self.selected_index = 0;
        }
        self.query = Some(next);
    }

    pub fn set_filter_tab(&mut self, tab: PromptMentionFilterTab) {
        self.filter_tab = tab;
        self.selected_index = 0;
    }

    pub fn move_selection(&mut self, delta: i32, item_count: usize) {
        if item_count == 0 {
            self.selected_index = 0;
            return;
        }
        let len = item_count as i32;
        let cur = (self.selected_index.min(item_count.saturating_sub(1))) as i32;
        self.selected_index = (cur + delta).rem_euclid(len) as usize;
    }

    pub fn dismiss(&mut self) {
        if let Some(q) = self.query.take() {
            self.dismissed_token = Some((q.start_byte, q.trigger, q.query));
        }
        self.selected_index = 0;
        self.filter_tab = PromptMentionFilterTab::All;
    }

    pub fn reset(&mut self) {
        self.query = None;
        self.selected_index = 0;
        self.filter_tab = PromptMentionFilterTab::All;
        self.dismissed_token = None;
    }
}

// ---------------------------------------------------------------------------
// Query extraction (port of `extractActivePromptMentionQuery`)
// ---------------------------------------------------------------------------

fn clamp_char_boundary(text: &str, offset: usize) -> usize {
    let mut idx = offset.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx = idx.saturating_sub(1);
    }
    idx
}

fn is_ident_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn is_at_query_char(ch: char) -> bool {
    is_base_query_char(ch) || ch == '.' || ch == '/'
}

fn is_in_ranges(byte_idx: usize, ranges: &[std::ops::Range<usize>]) -> bool {
    ranges.iter().any(|r| r.contains(&byte_idx))
}

/// Extracts an active `/`, `@`, `#`, or `$` mention query ending at `cursor_byte`.
pub fn extract_active_prompt_mention_query(
    text: &str,
    cursor_byte: usize,
) -> Option<ActivePromptMentionQuery> {
    if text.is_empty() {
        return None;
    }
    let pos = clamp_char_boundary(text, cursor_byte);
    if pos == 0 {
        return None;
    }

    // Do not open while editing mid-token.
    if let Some(next_ch) = text[pos..].chars().next() {
        if is_base_query_char(next_ch) {
            return None;
        }
        let after_next = text[pos + next_ch.len_utf8()..].chars().next();
        if (next_ch == '.' || next_ch == '-') && after_next.is_some_and(is_ident_char) {
            return None;
        }
    }

    let mut trigger_idx: Option<usize> = None;
    let mut trigger: Option<PromptMentionTrigger> = None;

    // 1. Scan backwards over base query chars (`[\p{L}\p{N}_:-]`).
    let mut base_start = pos;
    for (idx, ch) in text[..pos].char_indices().rev() {
        if is_base_query_char(ch) {
            base_start = idx;
        } else {
            break;
        }
    }
    if base_start > 0
        && let Some((prev_idx, prev_ch)) = text[..base_start].char_indices().next_back()
        && let Some(trig) = PromptMentionTrigger::from_char(prev_ch)
        && is_valid_preceding_boundary(text, prev_idx)
    {
        trigger_idx = Some(prev_idx);
        trigger = Some(trig);
    } else if !text[..pos].ends_with('.') {
        // 2. Fallback for `@` path-like queries allowing `.` and `/`.
        let mut at_start = pos;
        for (idx, ch) in text[..pos].char_indices().rev() {
            if is_at_query_char(ch) {
                at_start = idx;
            } else {
                break;
            }
        }
        if at_start > 0
            && let Some((prev_idx, '@')) = text[..at_start].char_indices().next_back()
        {
            trigger_idx = Some(prev_idx);
            trigger = Some(PromptMentionTrigger::At);
        }
    }

    let (trigger_idx, trigger) = (trigger_idx?, trigger?);

    // Reject mid-path `@` edits before `.` or `/` followed by path characters.
    if trigger == PromptMentionTrigger::At
        && let Some(next_ch) = text[pos..].chars().next()
    {
        let after_next = text[pos + next_ch.len_utf8()..].chars().next();
        if next_ch == '.' && after_next.is_some_and(is_base_query_char) {
            return None;
        }
        if next_ch == '/' && after_next.is_some_and(|c| is_base_query_char(c) || c == '.') {
            return None;
        }
    }

    let query = &text[trigger_idx + trigger.as_char().len_utf8()..pos];

    // Reject repeated syntax (`//`, `##`, `$$`).
    if trigger_idx > 0
        && matches!(
            trigger,
            PromptMentionTrigger::Slash | PromptMentionTrigger::Hash | PromptMentionTrigger::Dollar
        )
        && text[..trigger_idx].ends_with(trigger.as_char())
    {
        return None;
    }

    // Reject `$100` / `$1` and pure numeric `#123`.
    if trigger == PromptMentionTrigger::Dollar
        && query.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        return None;
    }
    if trigger == PromptMentionTrigger::Hash
        && !query.is_empty()
        && query.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }

    if !is_valid_preceding_boundary(text, trigger_idx) {
        return None;
    }

    let excluded = find_excluded_code_ranges(text);
    let last_char_idx = text[..pos]
        .char_indices()
        .next_back()
        .map_or(0, |(idx, _)| idx);
    if is_in_ranges(trigger_idx, &excluded) || is_in_ranges(last_char_idx, &excluded) {
        return None;
    }

    Some(ActivePromptMentionQuery {
        trigger,
        start_byte: trigger_idx,
        end_byte: pos,
        query: query.to_string(),
    })
}

/// Resolves the target coding agent for a skill mention at `before_byte`:
/// uses the nearest valid `@agent` / `@subagent` strictly before `before_byte`,
/// falling back to `fallback_agent`.
pub fn resolve_mention_skill_target_agent(
    text: &str,
    before_byte: usize,
    fallback_agent: &AgentType,
    custom_subagents: &[&CustomSubagent],
) -> AgentType {
    if text.is_empty() || before_byte == 0 || !text.contains('@') {
        return fallback_agent.clone();
    }
    let spans = parse_agent_mention_prompt_spans(text, custom_subagents, fallback_agent);
    let mut nearest: Option<AgentType> = None;
    for span in spans {
        if span.end_byte <= before_byte {
            nearest = Some(span.agent_type);
        } else {
            break;
        }
    }
    nearest.unwrap_or_else(|| fallback_agent.clone())
}

// ---------------------------------------------------------------------------
// Scoring & Section Building
// ---------------------------------------------------------------------------

fn normalize_search(text: &str) -> String {
    text.trim().to_lowercase()
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let mut needle_chars = needle.chars();
    let Some(mut cur) = needle_chars.next() else {
        return true;
    };
    for h in haystack.chars() {
        if h == cur {
            if let Some(next) = needle_chars.next() {
                cur = next;
            } else {
                return true;
            }
        }
    }
    false
}

fn skill_initials(name: &str) -> String {
    name.to_lowercase()
        .split(['-', '_', ':', ' '])
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.chars().next())
        .collect()
}

fn format_workflow_step_summary(tpl: &WorkflowTemplate) -> String {
    tpl.steps
        .iter()
        .take(4)
        .map(|s| {
            let title = s.title.trim();
            if !title.is_empty() {
                title.to_string()
            } else {
                s.agent_type
                    .as_ref()
                    .map(|a| a.display_name().to_string())
                    .unwrap_or_else(|| "Step".to_string())
            }
        })
        .collect::<Vec<_>>()
        .join(" → ")
}

fn format_subagent_model_badge(sub: &CustomSubagent, active_agent: &AgentType) -> Option<String> {
    match sub.model_binding.mode {
        ExtensionModelMode::Inherit => None,
        ExtensionModelMode::Pinned => {
            let cli = sub
                .model_binding
                .pinned_agent
                .as_ref()
                .map(|a| a.display_name().to_string())?;
            let model = sub.model_binding.pinned_model.trim();
            if model.is_empty() {
                Some(cli)
            } else {
                Some(format!("{cli} · {model}"))
            }
        }
        ExtensionModelMode::PerAgent => {
            if let Some(model) = sub
                .model_binding
                .models_by_agent
                .get(active_agent)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                Some(format!("{} · {model}", active_agent.display_name()))
            } else if sub
                .model_binding
                .models_by_agent
                .values()
                .any(|v| !v.trim().is_empty())
            {
                Some("Per-CLI".to_string())
            } else {
                None
            }
        }
    }
}

pub struct BuildPromptMentionSectionsParams<'a> {
    pub trigger: PromptMentionTrigger,
    pub query: &'a str,
    pub filter_tab: PromptMentionFilterTab,
    pub enabled_agents: &'a [AgentType],
    pub active_agent: &'a AgentType,
    pub skill_target_agent: &'a AgentType,
    pub custom_subagents: &'a [&'a CustomSubagent],
    pub workflow_templates: &'a [WorkflowTemplate],
    pub project_name: &'a str,
    pub available_skills: &'a [&'a SkillInfo],
    pub workspace_files: &'a [WorkspaceFileEntry],
    pub scripts: &'a [&'a ScriptDefinition],
    pub allow_workflows: bool,
    pub allow_files: bool,
}

pub fn build_prompt_mention_sections(
    params: &BuildPromptMentionSectionsParams<'_>,
) -> PromptMentionSectionsResult {
    let trimmed = params.query.trim();
    let norm_query = normalize_search(trimmed);
    let query_tokens: Vec<&str> = norm_query.split_whitespace().collect();

    let agent_eligible = !params.enabled_agents.is_empty();
    let workflow_eligible = params.allow_workflows && !params.workflow_templates.is_empty();
    let skill_eligible = !params.available_skills.is_empty();
    let file_eligible = params.allow_files && !params.workspace_files.is_empty();

    let mut available_categories = Vec::new();
    match params.trigger {
        PromptMentionTrigger::At => {
            if agent_eligible {
                available_categories.push(PromptMentionCategory::Agent);
            }
            if file_eligible {
                available_categories.push(PromptMentionCategory::File);
            }
        }
        PromptMentionTrigger::Hash => {
            if workflow_eligible {
                available_categories.push(PromptMentionCategory::Workflow);
            }
        }
        PromptMentionTrigger::Dollar => {
            if skill_eligible {
                available_categories.push(PromptMentionCategory::Skill);
            }
        }
        PromptMentionTrigger::Slash => {
            if agent_eligible {
                available_categories.push(PromptMentionCategory::Agent);
            }
            if workflow_eligible {
                available_categories.push(PromptMentionCategory::Workflow);
            }
            if skill_eligible {
                available_categories.push(PromptMentionCategory::Skill);
            }
            if !params.scripts.is_empty() {
                available_categories.push(PromptMentionCategory::Script);
            }
        }
    }

    let mut counts = MentionCategoryCounts::default();
    let mut scored_sections: Vec<(PromptMentionCategory, u32, Vec<PromptMentionItem>)> = Vec::new();

    // 1. Agents (built-in coding agents + workspace-scoped custom subagents)
    if available_categories.contains(&PromptMentionCategory::Agent) {
        let cleaned_agent_q = trimmed.trim_start_matches('@').to_lowercase();
        let mut ranked: Vec<(u32, usize, MentionAgentItem)> = Vec::new();
        let mut builtin_aliases = HashSet::new();
        let mut idx_counter = 0usize;

        for spec in BUILTIN_MENTION_SPECS {
            for a in spec.aliases {
                builtin_aliases.insert(a.to_ascii_lowercase());
            }
            if !params.enabled_agents.contains(&spec.agent_type) {
                continue;
            }
            let handle_bare = spec.handle.trim_start_matches('@').to_lowercase();
            let display_name = spec.agent_type.display_name().to_string();
            let display_lower = display_name.to_lowercase();
            let score = if cleaned_agent_q.is_empty() {
                Some(0)
            } else {
                let mut best: Option<u32> = None;
                let mut check = |cand: &str, prefix_score: u32| {
                    if cand == cleaned_agent_q {
                        best = Some(0);
                    } else if cand.starts_with(&cleaned_agent_q) {
                        best = Some(best.map_or(prefix_score, |b| b.min(prefix_score)));
                    }
                };
                check(&handle_bare, 10);
                for alias in spec.aliases {
                    check(&alias.to_ascii_lowercase(), 10);
                }
                check(&display_lower, 20);
                best
            };
            if let Some(sc) = score {
                ranked.push((
                    sc,
                    idx_counter,
                    MentionAgentItem {
                        id: format!("agent:{}", spec.agent_type.as_str()),
                        agent_type: spec.agent_type.clone(),
                        handle: spec.handle.to_string(),
                        display_name,
                        is_subagent: false,
                        subagent_description: None,
                        read_only: false,
                        model_badge: None,
                    },
                ));
            }
            idx_counter = idx_counter.saturating_add(1);
        }

        for sub in params.custom_subagents {
            let clean_h = sub.handle.trim().trim_start_matches('@').to_lowercase();
            if clean_h.is_empty() || builtin_aliases.contains(&clean_h) {
                continue;
            }
            let target_agent = if sub.model_binding.mode == ExtensionModelMode::Pinned {
                if let Some(pinned) = sub.model_binding.pinned_agent.as_ref() {
                    if !params.enabled_agents.contains(pinned) {
                        continue;
                    }
                    pinned.clone()
                } else {
                    params.active_agent.clone()
                }
            } else {
                params.active_agent.clone()
            };
            let display_name = if sub.name.trim().is_empty() {
                clean_h.clone()
            } else {
                sub.name.trim().to_string()
            };
            let display_lower = display_name.to_lowercase();
            let desc_lower = sub.description.to_lowercase();
            let score = if cleaned_agent_q.is_empty()
                || clean_h == cleaned_agent_q
                || display_lower == cleaned_agent_q
            {
                Some(0)
            } else if clean_h.starts_with(&cleaned_agent_q) {
                Some(10)
            } else if display_lower.starts_with(&cleaned_agent_q) {
                Some(20)
            } else if clean_h.contains(&cleaned_agent_q)
                || display_lower.contains(&cleaned_agent_q)
                || desc_lower.contains(&cleaned_agent_q)
            {
                Some(30)
            } else {
                None
            };
            if let Some(sc) = score {
                ranked.push((
                    sc,
                    idx_counter,
                    MentionAgentItem {
                        id: format!("subagent:{}", sub.id),
                        agent_type: target_agent,
                        handle: format!("@{clean_h}"),
                        display_name,
                        is_subagent: true,
                        subagent_description: (!sub.description.trim().is_empty())
                            .then(|| sub.description.trim().to_string()),
                        read_only: sub.permission_mode.eq_ignore_ascii_case("read_only"),
                        model_badge: format_subagent_model_badge(sub, params.active_agent),
                    },
                ));
            }
            idx_counter = idx_counter.saturating_add(1);
        }

        if !cleaned_agent_q.is_empty() {
            ranked.sort_by_key(|(sc, idx, _)| (*sc, *idx));
        }
        counts.agent = ranked.len();
        if let Some((best_score, _, _)) = ranked.first().cloned() {
            scored_sections.push((
                PromptMentionCategory::Agent,
                best_score,
                ranked
                    .into_iter()
                    .map(|(_, _, item)| PromptMentionItem::Agent(item))
                    .collect(),
            ));
        }
    }

    // 2. Workflows (project-matching templates first)
    if available_categories.contains(&PromptMentionCategory::Workflow) {
        let target_proj = params.project_name.trim().to_lowercase();
        let mut ordered_tpls: Vec<&WorkflowTemplate> = params.workflow_templates.iter().collect();
        if !target_proj.is_empty() {
            ordered_tpls.sort_by_key(|tpl| {
                if tpl.default_project_name.trim().to_lowercase() == target_proj {
                    0u8
                } else {
                    1u8
                }
            });
        }

        let mut ranked: Vec<(u32, usize, MentionWorkflowItem)> = Vec::new();
        for (idx, tpl) in ordered_tpls.into_iter().enumerate() {
            let summary = format_workflow_step_summary(tpl);
            let norm_name = tpl.name.to_lowercase();
            let norm_proj = tpl.default_project_name.to_lowercase();
            let norm_sum = summary.to_lowercase();
            let combined = format!("{norm_name} {norm_proj} {norm_sum}");
            let score = if norm_query.is_empty() {
                Some(0)
            } else if !query_tokens.iter().all(|tok| combined.contains(tok)) {
                None
            } else if norm_name == norm_query {
                Some(0)
            } else if norm_name.starts_with(&norm_query) {
                Some(10)
            } else if norm_name.contains(&norm_query) {
                Some(20)
            } else if query_tokens.iter().all(|tok| norm_name.contains(tok)) {
                Some(30)
            } else if norm_proj.contains(&norm_query) {
                Some(40)
            } else {
                Some(50)
            };
            if let Some(sc) = score {
                ranked.push((
                    sc,
                    idx,
                    MentionWorkflowItem {
                        id: format!("tpl:{}", tpl.id),
                        template_id: tpl.id.clone(),
                        name: tpl.name.clone(),
                        step_count: tpl.steps.len(),
                        step_summary: summary,
                        project_name: (!tpl.default_project_name.trim().is_empty())
                            .then(|| tpl.default_project_name.trim().to_string()),
                    },
                ));
            }
        }
        if !norm_query.is_empty() {
            ranked.sort_by_key(|(sc, idx, _)| (*sc, *idx));
        }
        counts.workflow = ranked.len();
        if let Some((best_score, _, _)) = ranked.first().cloned() {
            scored_sections.push((
                PromptMentionCategory::Workflow,
                best_score,
                ranked
                    .into_iter()
                    .map(|(_, _, item)| PromptMentionItem::Workflow(item))
                    .collect(),
            ));
        }
    }

    // 3. Skills (exact, prefix, substring, initials acronym like `tdd`, source, desc)
    if available_categories.contains(&PromptMentionCategory::Skill) {
        let mut ranked: Vec<(u32, usize, MentionSkillItem)> = Vec::new();
        for (idx, skill) in params.available_skills.iter().copied().enumerate() {
            let norm_name = skill.name.to_lowercase();
            let norm_source = skill.source.to_lowercase();
            let norm_desc = skill.description.to_lowercase();
            let initials = skill_initials(&skill.name);
            let combined = format!("{norm_name} {norm_source} {norm_desc}");

            let score = if norm_query.is_empty() || norm_name == norm_query {
                Some(0)
            } else if norm_name.starts_with(&norm_query) {
                Some(10)
            } else if norm_name.contains(&norm_query)
                || (!initials.is_empty() && initials == norm_query)
            {
                Some(20)
            } else if (!initials.is_empty() && initials.starts_with(&norm_query))
                || query_tokens.iter().all(|tok| norm_name.contains(tok))
            {
                Some(30)
            } else if norm_source.contains(&norm_query) {
                Some(40)
            } else if query_tokens.iter().all(|tok| combined.contains(tok)) {
                Some(50)
            } else {
                None
            };

            if let Some(sc) = score {
                let formatted_token = if params.trigger == PromptMentionTrigger::Dollar {
                    format!("${}", skill.name.trim().trim_start_matches(['/', '$']))
                } else {
                    format_skill_token(&skill.name, params.skill_target_agent)
                };
                let binding_label = skill
                    .model_binding
                    .as_ref()
                    .filter(|b| b.mode != ExtensionModelMode::Inherit)
                    .map(crate::extensions_state::format_model_binding_label);
                ranked.push((
                    sc,
                    idx,
                    MentionSkillItem {
                        id: format!("skill:{}", skill.name),
                        name: skill.name.clone(),
                        formatted_token,
                        source: skill.source.trim().to_string(),
                        description: skill.description.trim().to_string(),
                        binding_label,
                    },
                ));
            }
        }
        if !norm_query.is_empty() {
            ranked.sort_by_key(|(sc, idx, _)| (*sc, *idx));
        }
        counts.skill = ranked.len();
        if let Some((best_score, _, _)) = ranked.first().cloned() {
            scored_sections.push((
                PromptMentionCategory::Skill,
                best_score,
                ranked
                    .into_iter()
                    .map(|(_, _, item)| PromptMentionItem::Skill(item))
                    .collect(),
            ));
        }
    }

    // 4. Workspace files (`@`)
    if available_categories.contains(&PromptMentionCategory::File) {
        let cleaned_file_q = trimmed
            .trim_start_matches('@')
            .replace('\\', "/")
            .to_lowercase();
        let mut seen = HashSet::new();
        let mut ranked: Vec<(u32, usize, WorkspaceFileEntry)> = Vec::new();
        for (idx, file) in params.workspace_files.iter().enumerate() {
            let rel_trimmed = file.rel_path.trim();
            if rel_trimmed.is_empty() || !seen.insert(rel_trimmed.to_string()) {
                continue;
            }
            let rel = rel_trimmed.replace('\\', "/").to_lowercase();
            let name = file.name.trim().to_lowercase();
            let stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s);
            let score =
                if cleaned_file_q.is_empty() || rel == cleaned_file_q || name == cleaned_file_q {
                    Some(0)
                } else if rel.ends_with(&format!("/{cleaned_file_q}")) {
                    Some(3)
                } else if stem == cleaned_file_q {
                    Some(5)
                } else if name.starts_with(&cleaned_file_q) {
                    Some(15)
                } else if name.contains(&cleaned_file_q) {
                    Some(25)
                } else if rel.contains(&cleaned_file_q) {
                    Some(35)
                } else if is_subsequence(&cleaned_file_q, &name) {
                    Some(45)
                } else if is_subsequence(&cleaned_file_q, &rel) {
                    Some(55)
                } else {
                    None
                };
            if let Some(sc) = score {
                ranked.push((sc, idx, file.clone()));
            }
        }
        if !cleaned_file_q.is_empty() {
            ranked.sort_by_key(|(sc, idx, _)| (*sc, *idx));
        }
        counts.file = ranked.len();
        if let Some((best_score, _, _)) = ranked.first().cloned() {
            scored_sections.push((
                PromptMentionCategory::File,
                best_score,
                ranked
                    .into_iter()
                    .map(|(_, _, f)| PromptMentionItem::File(f))
                    .collect(),
            ));
        }
    }

    // 5. Scripts (0-token shell scripts triggered via `/`)
    if available_categories.contains(&PromptMentionCategory::Script) {
        let mut ranked: Vec<(u32, usize, MentionScriptItem)> = Vec::new();
        for (idx, script) in params.scripts.iter().copied().enumerate() {
            let norm_name = script.name.to_lowercase();
            let norm_cmd = script.command.to_lowercase();
            let norm_desc = script.description.to_lowercase();
            let score = if norm_query.is_empty() {
                Some(20)
            } else if norm_name == norm_query {
                Some(0)
            } else if norm_name.starts_with(&norm_query) {
                Some(5)
            } else if norm_name.contains(&norm_query) {
                Some(12)
            } else if norm_cmd.contains(&norm_query) || norm_desc.contains(&norm_query) {
                Some(24)
            } else if query_tokens.len() > 1
                && query_tokens
                    .iter()
                    .all(|t| norm_name.contains(t) || norm_cmd.contains(t) || norm_desc.contains(t))
            {
                Some(30)
            } else {
                None
            };
            if let Some(sc) = score {
                ranked.push((
                    sc,
                    idx,
                    MentionScriptItem {
                        id: script.id.clone(),
                        name: script.name.clone(),
                        command: script.command.clone(),
                        is_global: script.is_global(),
                    },
                ));
            }
        }
        if !norm_query.is_empty() {
            ranked.sort_by_key(|(sc, idx, _)| (*sc, *idx));
        }
        counts.script = ranked.len();
        if let Some((best_score, _, _)) = ranked.first().cloned() {
            scored_sections.push((
                PromptMentionCategory::Script,
                best_score,
                ranked
                    .into_iter()
                    .map(|(_, _, item)| PromptMentionItem::Script(item))
                    .collect(),
            ));
        }
    }

    // Dynamic section ordering when querying under `/` or `@` with `All` tab.
    if matches!(
        params.trigger,
        PromptMentionTrigger::Slash | PromptMentionTrigger::At
    ) && !norm_query.is_empty()
        && params.filter_tab == PromptMentionFilterTab::All
    {
        scored_sections.sort_by_key(|(cat, best, _)| (*best, cat.order_index()));
    } else {
        scored_sections.sort_by_key(|(cat, _, _)| cat.order_index());
    }

    let effective_tab = if params.trigger == PromptMentionTrigger::Slash {
        params.filter_tab
    } else {
        PromptMentionFilterTab::All
    };

    let sections: Vec<PromptMentionSection> = scored_sections
        .into_iter()
        .filter(|(cat, _, _)| match effective_tab {
            PromptMentionFilterTab::All => true,
            PromptMentionFilterTab::Category(wanted) => *cat == wanted,
        })
        .map(|(cat, _, items)| PromptMentionSection {
            category: cat,
            label: cat.label(),
            items,
        })
        .collect();

    let mut flat_items = Vec::new();
    for sec in &sections {
        flat_items.extend(sec.items.iter().cloned());
    }

    PromptMentionSectionsResult {
        sections,
        flat_items,
        available_categories,
        counts,
    }
}

// ---------------------------------------------------------------------------
// Selection Application
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptMentionSelectionEffect {
    None,
    ApplySkillBinding(String),
    AttachWorkflowTemplate(String),
    AttachWorkspaceFile(WorkspaceFileEntry),
    RunScript(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedPromptMention {
    pub new_text: String,
    pub new_cursor_byte: usize,
    pub effect: PromptMentionSelectionEffect,
}

/// Applies a selected `PromptMentionItem` to `text`, returning the new text, cursor byte,
/// and any side-effect (apply skill model binding, attach workflow template, or attach file).
pub fn apply_prompt_mention_selection(
    text: &str,
    query: &ActivePromptMentionQuery,
    item: &PromptMentionItem,
) -> AppliedPromptMention {
    let start = clamp_char_boundary(text, query.start_byte.min(text.len()));
    let end = clamp_char_boundary(text, query.end_byte.max(start).min(text.len()));
    let before = &text[..start];
    let after = &text[end..];
    let has_hspace = after.starts_with(' ') || after.starts_with('\t');

    match item {
        PromptMentionItem::Agent(agent) => {
            let token = agent.handle.as_str();
            let (insertion, cursor) = if has_hspace {
                (
                    token.to_string(),
                    start.saturating_add(token.len()).saturating_add(1),
                )
            } else {
                let ins = format!("{token} ");
                let cur = start.saturating_add(ins.len());
                (ins, cur)
            };
            AppliedPromptMention {
                new_text: format!("{before}{insertion}{after}"),
                new_cursor_byte: cursor,
                effect: PromptMentionSelectionEffect::None,
            }
        }
        PromptMentionItem::Skill(skill) => {
            let token = skill.formatted_token.as_str();
            let (insertion, cursor) = if has_hspace {
                (
                    token.to_string(),
                    start.saturating_add(token.len()).saturating_add(1),
                )
            } else {
                let ins = format!("{token} ");
                let cur = start.saturating_add(ins.len());
                (ins, cur)
            };
            AppliedPromptMention {
                new_text: format!("{before}{insertion}{after}"),
                new_cursor_byte: cursor,
                effect: PromptMentionSelectionEffect::ApplySkillBinding(skill.name.clone()),
            }
        }
        PromptMentionItem::File(file) => {
            let token = format!("@{}", file.rel_path);
            let (insertion, cursor) = if has_hspace {
                (
                    token.clone(),
                    start.saturating_add(token.len()).saturating_add(1),
                )
            } else {
                let ins = format!("{token} ");
                let cur = start.saturating_add(ins.len());
                (ins, cur)
            };
            AppliedPromptMention {
                new_text: format!("{before}{insertion}{after}"),
                new_cursor_byte: cursor,
                effect: PromptMentionSelectionEffect::AttachWorkspaceFile(file.clone()),
            }
        }
        PromptMentionItem::Workflow(wf) => {
            let before_ends_hspace = before.ends_with(' ') || before.ends_with('\t');
            let before_is_line_start = before.is_empty() || before.ends_with('\n');
            let cleaned_after = if before_ends_hspace || before_is_line_start {
                after.trim_start_matches([' ', '\t'])
            } else {
                after
            };
            AppliedPromptMention {
                new_text: format!("{before}{cleaned_after}"),
                new_cursor_byte: before.len(),
                effect: PromptMentionSelectionEffect::AttachWorkflowTemplate(
                    wf.template_id.clone(),
                ),
            }
        }
        PromptMentionItem::Script(script) => {
            let before_ends_hspace = before.ends_with(' ') || before.ends_with('\t');
            let before_is_line_start = before.is_empty() || before.ends_with('\n');
            let cleaned_after = if before_ends_hspace || before_is_line_start {
                after.trim_start_matches([' ', '\t'])
            } else {
                after
            };
            AppliedPromptMention {
                new_text: format!("{before}{cleaned_after}"),
                new_cursor_byte: before.len(),
                effect: PromptMentionSelectionEffect::RunScript(script.id.clone()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::extensions::{ExtensionModelBinding, ExtensionScope};
    use agent_desk_core::workflow::{WorkflowStepKind, WorkflowStepSpec};

    fn make_skill(name: &str, source: &str) -> SkillInfo {
        SkillInfo {
            name: name.to_string(),
            description: format!("Desc for {name}"),
            source: source.to_string(),
            path: String::new(),
            workspace_path: String::new(),
            model_binding: None,
        }
    }

    fn make_template(id: &str, name: &str, project: &str) -> WorkflowTemplate {
        WorkflowTemplate {
            id: id.to_string(),
            name: name.to_string(),
            description: String::new(),
            default_project_name: project.to_string(),
            default_agent: None,
            auto_approve: false,
            steps: vec![WorkflowStepSpec {
                id: "s1".to_string(),
                kind: WorkflowStepKind::AgentPrompt,
                title: "Plan".to_string(),
                agent_type: Some(AgentType::Antigravity),
                ..WorkflowStepSpec::default()
            }],
            created_at_ms: 0,
            updated_at_ms: 0,
            ..Default::default()
        }
    }

    #[test]
    fn extracts_slash_at_hash_dollar_and_blocks_false_positives() {
        assert_eq!(
            extract_active_prompt_mention_query("/bra", 4),
            Some(ActivePromptMentionQuery {
                trigger: PromptMentionTrigger::Slash,
                start_byte: 0,
                end_byte: 4,
                query: "bra".to_string(),
            })
        );
        assert_eq!(
            extract_active_prompt_mention_query("nhờ @cod", "nhờ @cod".len()),
            Some(ActivePromptMentionQuery {
                trigger: PromptMentionTrigger::At,
                start_byte: "nhờ ".len(),
                end_byte: "nhờ @cod".len(),
                query: "cod".to_string(),
            })
        );
        assert_eq!(
            extract_active_prompt_mention_query("#deploy", 7),
            Some(ActivePromptMentionQuery {
                trigger: PromptMentionTrigger::Hash,
                start_byte: 0,
                end_byte: 7,
                query: "deploy".to_string(),
            })
        );
        assert_eq!(
            extract_active_prompt_mention_query("$tdd", 4),
            Some(ActivePromptMentionQuery {
                trigger: PromptMentionTrigger::Dollar,
                start_byte: 0,
                end_byte: 4,
                query: "tdd".to_string(),
            })
        );

        // False-positive guards:
        assert_eq!(
            extract_active_prompt_mention_query("https://a.com", 13),
            None
        );
        assert_eq!(extract_active_prompt_mention_query("// comment", 2), None);
        assert_eq!(extract_active_prompt_mention_query("## Heading", 2), None);
        assert_eq!(extract_active_prompt_mention_query("$100", 4), None);
        assert_eq!(extract_active_prompt_mention_query("#123", 4), None);
        assert_eq!(
            extract_active_prompt_mention_query("dev@opencode.ai", 15),
            None
        );
        assert_eq!(extract_active_prompt_mention_query("`@codex`", 7), None);
    }

    #[test]
    fn builds_unified_sections_and_applies_agent_skill_workflow_file() {
        let enabled = [
            AgentType::Antigravity,
            AgentType::Codex,
            AgentType::OpenCode,
        ];
        let tdd = make_skill("test-driven-development", "superpowers");
        let skills = [&tdd];
        let sub = CustomSubagent {
            id: "sub-1".to_string(),
            handle: "reviewer".to_string(),
            name: "Code Reviewer".to_string(),
            permission_mode: "read_only".to_string(),
            scope: ExtensionScope::Global,
            model_binding: ExtensionModelBinding::default(),
            ..CustomSubagent::default()
        };
        let subs = [&sub];
        let tpls = [make_template("tpl-1", "Release Flow", "my-app")];
        let files = [WorkspaceFileEntry {
            rel_path: "src/codex.rs".to_string(),
            name: "codex.rs".to_string(),
            is_image: false,
            size_bytes: 120,
            mime_type: "text/plain".to_string(),
        }];

        // `@cod` surfaces both Agents (`@codex`) and Files (`src/codex.rs`)
        let at_res = build_prompt_mention_sections(&BuildPromptMentionSectionsParams {
            trigger: PromptMentionTrigger::At,
            query: "cod",
            filter_tab: PromptMentionFilterTab::All,
            enabled_agents: &enabled,
            active_agent: &AgentType::Antigravity,
            skill_target_agent: &AgentType::Antigravity,
            custom_subagents: &subs,
            workflow_templates: &tpls,
            project_name: "my-app",
            available_skills: &skills,
            workspace_files: &files,
            scripts: &[],
            allow_workflows: true,
            allow_files: true,
        });
        // `@cod` surfaces both Agents (`@codex` first, then `Code Reviewer` subagent) and Files (`src/codex.rs`)
        assert_eq!(at_res.counts.agent, 2);
        assert_eq!(at_res.counts.file, 1);
        assert_eq!(at_res.sections.len(), 2);
        assert!(matches!(
            &at_res.sections[0].items[0],
            PromptMentionItem::Agent(a) if a.handle == "@codex"
        ));
        assert!(matches!(
            &at_res.sections[0].items[1],
            PromptMentionItem::Agent(a) if a.handle == "@reviewer"
        ));

        // `/tdd` matches acronym initials and uses `$` when preceded by `@codex`
        let target =
            resolve_mention_skill_target_agent("@codex /tdd", 7, &AgentType::Antigravity, &subs);
        assert_eq!(target, AgentType::Codex);
        let slash_res = build_prompt_mention_sections(&BuildPromptMentionSectionsParams {
            trigger: PromptMentionTrigger::Slash,
            query: "tdd",
            filter_tab: PromptMentionFilterTab::All,
            enabled_agents: &enabled,
            active_agent: &AgentType::Antigravity,
            skill_target_agent: &target,
            custom_subagents: &subs,
            workflow_templates: &tpls,
            project_name: "my-app",
            available_skills: &skills,
            workspace_files: &files,
            scripts: &[],
            allow_workflows: true,
            allow_files: true,
        });
        assert_eq!(slash_res.counts.skill, 1);
        let PromptMentionItem::Skill(sk) = &slash_res.flat_items[0] else {
            panic!("expected skill item");
        };
        assert_eq!(sk.formatted_token, "$test-driven-development");

        // Applying workflow removes `#rel` cleanly and returns AttachWorkflowTemplate
        let wf_q = extract_active_prompt_mention_query("run #rel now", 8).unwrap();
        let wf_res = build_prompt_mention_sections(&BuildPromptMentionSectionsParams {
            trigger: PromptMentionTrigger::Hash,
            query: "rel",
            filter_tab: PromptMentionFilterTab::All,
            enabled_agents: &enabled,
            active_agent: &AgentType::Antigravity,
            skill_target_agent: &AgentType::Antigravity,
            custom_subagents: &subs,
            workflow_templates: &tpls,
            project_name: "my-app",
            available_skills: &skills,
            workspace_files: &files,
            scripts: &[],
            allow_workflows: true,
            allow_files: true,
        });
        let applied_wf =
            apply_prompt_mention_selection("run #rel now", &wf_q, &wf_res.flat_items[0]);
        assert_eq!(applied_wf.new_text, "run now");
        assert_eq!(
            applied_wf.effect,
            PromptMentionSelectionEffect::AttachWorkflowTemplate("tpl-1".to_string())
        );

        // `/push` finds a saved script and returns RunScript without keeping the token in composer
        let push_script = ScriptDefinition {
            id: "scr-push".to_string(),
            name: "Check & Push".to_string(),
            command: "git status && git push".to_string(),
            ..Default::default()
        };
        let script_refs = [&push_script];
        let scr_q = extract_active_prompt_mention_query("/push", 5).unwrap();
        let scr_res = build_prompt_mention_sections(&BuildPromptMentionSectionsParams {
            trigger: PromptMentionTrigger::Slash,
            query: "push",
            filter_tab: PromptMentionFilterTab::All,
            enabled_agents: &enabled,
            active_agent: &AgentType::Antigravity,
            skill_target_agent: &AgentType::Antigravity,
            custom_subagents: &subs,
            workflow_templates: &tpls,
            project_name: "my-app",
            available_skills: &skills,
            workspace_files: &files,
            scripts: &script_refs,
            allow_workflows: true,
            allow_files: true,
        });
        assert_eq!(scr_res.counts.script, 1);
        let applied_scr = apply_prompt_mention_selection("/push", &scr_q, &scr_res.flat_items[0]);
        assert_eq!(applied_scr.new_text, "");
        assert_eq!(
            applied_scr.effect,
            PromptMentionSelectionEffect::RunScript("scr-push".to_string())
        );
    }
}
