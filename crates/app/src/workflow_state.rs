use std::collections::HashSet;

use agent_desk_core::attachments::{ATTACHMENT_KIND_WORKSPACE, MAX_PROMPT_ATTACHMENTS};
use agent_desk_core::models::{AgentType, PromptAttachment, Session, WorkspaceSnapshot};
use agent_desk_core::workflow::{
    MAX_WORKFLOW_NAME_CHARS, StartRunInput, TemplateInput, WorkflowEngine,
    WorkflowRetrySessionMode, WorkflowRun, WorkflowRunStatus, WorkflowSessionMode,
    WorkflowStepKind, WorkflowStepSpec, WorkflowStepStatus, WorkflowTemplate, truncate_chars,
    validate_workflow_step_specs,
};

use crate::attachment_state::{
    AtMentionPopupState, AttachmentStateError, has_prompt_attachment, merge_queued_attachments,
};
use crate::state::{
    ComposerEligibility, WorkspaceState, normalize_project_key, project_name_from_path,
};

/// Supported template interpolation tokens offered as quick-insert chips in workflow editors.
pub const WORKFLOW_TEMPLATE_VARIABLES: [&str; 4] = [
    "{{title}}",
    "{{description}}",
    "{{prev_output}}",
    "{{checkpoint_note}}",
];

/// Active sub-tab inside the Desktop Workflows view (`ChatViewMode::Workflows`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkflowTab {
    #[default]
    Runs,
    Templates,
    Schedules,
}

/// Filter applied to the workflow runs list on the Runs tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkflowRunFilter {
    #[default]
    Active,
    All,
}

/// Source mode when launching a new workflow run from the Run Launcher modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkflowRunLauncherMode {
    #[default]
    FromTemplate,
    Custom,
}

/// Origin of the steps held by a Composer [`WorkflowAttachDraft`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkflowAttachSource {
    #[default]
    Template,
    Custom,
}

/// Which workflow step editor surface is active (pure state moved out of `workflow_view`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowStepEditorTarget {
    /// Reusable template editor (`WorkflowTemplateEditor` modal).
    Template,
    /// Custom-steps mode of the Run Launcher modal.
    CustomRun,
    /// Composer `＋ Chain steps` attach editor.
    Attach,
    /// Inline run-detail tail editor.
    RunEditor,
    /// Automation follow-up step editor (`attachmentMode = "none"`).
    AutomationFollowUp,
}

/// Attachment capability level for a workflow step editor (Stage 2E-2).
///
/// Consumed by the step-editor attachment UI in `workflow_view.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowStepAttachmentMode {
    /// No `@` mention, paste/drop, or upload controls (Automation stays `none`).
    None,
    /// `@` workspace picker only; uploads are rejected with a notice (templates).
    WorkspaceOnly,
    /// Full upload + `@` workspace attachment support.
    Full,
}

impl WorkflowStepEditorTarget {
    /// Resolves the step attachment capability for this editor surface.
    pub fn attachment_mode(self) -> WorkflowStepAttachmentMode {
        match self {
            Self::AutomationFollowUp => WorkflowStepAttachmentMode::None,
            Self::Template => WorkflowStepAttachmentMode::WorkspaceOnly,
            Self::CustomRun | Self::Attach | Self::RunEditor => WorkflowStepAttachmentMode::Full,
        }
    }
}

/// Transient per-editor attachment UI state for workflow step editors.
///
/// `created_draft_upload_ids` tracks `Draft` upload IDs created inside the
/// active editor scope so closing/cancelling can best-effort delete only
/// unreferenced drafts (see spec §4.1.3).
#[derive(Debug, Clone, Default)]
pub struct WorkflowStepAttachmentUiState {
    /// Live `@` mention popup state for the active step prompt input.
    pub mention_popup: AtMentionPopupState,
    /// Number of uploads currently in flight for the active step editor.
    pub uploading_count: usize,
    /// Blocking error surfaced inside the step editor.
    pub error: Option<String>,
    /// Non-blocking notice (e.g. uploads stripped when converting to a template).
    pub notice: Option<String>,
    /// Upload IDs created as `Draft` within the active editor scope.
    pub created_draft_upload_ids: HashSet<String>,
}

impl WorkflowStepAttachmentUiState {
    /// Clears transient UI (mention popup, upload progress, error/notice)
    /// while retaining `created_draft_upload_ids` for draft-cleanup decisions.
    pub fn clear_transient(&mut self) {
        if self.uploading_count > 0
            || self.error.is_some()
            || self.notice.is_some()
            || self.mention_popup.should_capture_keys()
        {
            self.uploading_count = 0;
            self.error = None;
            self.notice = None;
            self.mention_popup.dismiss();
        }
    }
}

/// How the typed Composer prompt combines with the attached workflow steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkflowAttachCombineMode {
    /// Runs the prompt as the first step, then the attached steps.
    #[default]
    Append,
    /// Keeps the attached steps untouched and passes the prompt as `{{title}}`/`{{description}}`.
    TemplateVars,
}

/// Pure draft state for chaining workflow steps onto an outgoing Composer prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowAttachDraft {
    pub source: WorkflowAttachSource,
    pub template_id: Option<String>,
    pub template_name: Option<String>,
    pub combine_mode: WorkflowAttachCombineMode,
    pub steps: Vec<WorkflowStepDraft>,
    pub active_step_index: usize,
    pub error: Option<String>,
}

/// Run context handed to [`WorkflowAttachDraft::build_start_run_input`].
///
/// Context stays in parameters so the builder never reads workspace state and stays testable
/// without GPUI.
#[derive(Debug)]
pub struct AttachRunTarget<'a> {
    pub workspace_path: &'a str,
    pub project_name: &'a str,
    pub node_id: &'a str,
    pub attach_session_id: &'a str,
    pub parent_session_id: &'a str,
    pub group_id: &'a str,
    pub session_title: &'a str,
    pub default_agent: Option<AgentType>,
    /// Set to `Some(New)` when the Composer is drafting a brand-new session.
    pub first_step_session_mode: Option<WorkflowSessionMode>,
}

/// Editable draft representation of a single workflow step in Template Editor or custom Run Launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowStepDraft {
    pub id: String,
    pub title: String,
    pub kind: WorkflowStepKind,
    pub prompt: String,
    pub attachments: Vec<PromptAttachment>,
    pub session_mode: WorkflowSessionMode,
    pub target_session_id: String,
    pub subagent_id: String,
    pub agent_type: Option<AgentType>,
    pub model: String,
    pub hidden_context: String,
    pub target_status: String,
    pub script_id: String,
    pub script_command: String,
    pub script_timeout_secs: Option<u64>,
}

impl Default for WorkflowStepDraft {
    fn default() -> Self {
        Self::agent_prompt(WorkflowSessionMode::Continue)
    }
}

impl WorkflowStepDraft {
    /// Creates an empty `agent_prompt` step draft with the given session targeting mode.
    pub fn agent_prompt(session_mode: WorkflowSessionMode) -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            kind: WorkflowStepKind::AgentPrompt,
            prompt: String::new(),
            attachments: Vec::new(),
            session_mode,
            target_session_id: String::new(),
            subagent_id: String::new(),
            agent_type: None,
            model: String::new(),
            hidden_context: String::new(),
            target_status: String::new(),
            script_id: String::new(),
            script_command: String::new(),
            script_timeout_secs: None,
        }
    }

    /// Creates a `checkpoint` step draft with a default approval title.
    pub fn checkpoint() -> Self {
        Self {
            id: String::new(),
            title: "Checkpoint".to_string(),
            kind: WorkflowStepKind::Checkpoint,
            prompt: String::new(),
            attachments: Vec::new(),
            session_mode: WorkflowSessionMode::Continue,
            target_session_id: String::new(),
            subagent_id: String::new(),
            agent_type: None,
            model: String::new(),
            hidden_context: String::new(),
            target_status: String::new(),
            script_id: String::new(),
            script_command: String::new(),
            script_timeout_secs: None,
        }
    }

    /// Creates a draft from a persisted [`WorkflowStepSpec`].
    pub fn from_spec(spec: &WorkflowStepSpec) -> Self {
        Self {
            id: spec.id.clone(),
            title: spec.title.clone(),
            kind: spec.kind,
            prompt: spec.prompt.clone(),
            attachments: spec.attachments.clone(),
            session_mode: spec.session_mode.unwrap_or(WorkflowSessionMode::Continue),
            target_session_id: spec.target_session_id.clone(),
            subagent_id: spec.subagent_id.clone(),
            agent_type: spec.agent_type.clone(),
            model: spec.model.clone(),
            hidden_context: spec.hidden_context.clone(),
            target_status: spec.target_status.clone(),
            script_id: spec.script_id.clone(),
            script_command: spec.script_command.clone(),
            script_timeout_secs: spec.script_timeout_secs,
        }
    }

    /// Converts this draft back into a [`WorkflowStepSpec`] suitable for validation or submission.
    pub fn to_spec(&self) -> WorkflowStepSpec {
        match self.kind {
            WorkflowStepKind::AgentPrompt => {
                let is_existing = self.session_mode == WorkflowSessionMode::Existing;
                WorkflowStepSpec {
                    id: self.id.trim().to_string(),
                    title: self.title.trim().to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: self.prompt.clone(),
                    attachments: self.attachments.clone(),
                    session_mode: Some(self.session_mode),
                    target_session_id: if is_existing {
                        self.target_session_id.trim().to_string()
                    } else {
                        String::new()
                    },
                    subagent_id: self.subagent_id.trim().to_string(),
                    agent_type: if is_existing {
                        None
                    } else {
                        self.agent_type.clone()
                    },
                    model: if is_existing {
                        String::new()
                    } else {
                        self.model.trim().to_string()
                    },
                    hidden_context: self.hidden_context.trim().to_string(),
                    target_status: String::new(),
                    ..Default::default()
                }
            }
            WorkflowStepKind::Checkpoint => WorkflowStepSpec {
                id: self.id.trim().to_string(),
                title: self.title.trim().to_string(),
                kind: WorkflowStepKind::Checkpoint,
                ..Default::default()
            },
            WorkflowStepKind::UpdateTaskStatus => WorkflowStepSpec {
                id: self.id.trim().to_string(),
                title: self.title.trim().to_string(),
                kind: WorkflowStepKind::UpdateTaskStatus,
                target_status: self.target_status.trim().to_string(),
                ..Default::default()
            },
            WorkflowStepKind::EvaluateResult => WorkflowStepSpec {
                id: self.id.trim().to_string(),
                title: self.title.trim().to_string(),
                kind: WorkflowStepKind::EvaluateResult,
                ..Default::default()
            },
            WorkflowStepKind::RunScript => WorkflowStepSpec {
                id: self.id.trim().to_string(),
                title: self.title.trim().to_string(),
                kind: WorkflowStepKind::RunScript,
                script_id: self.script_id.trim().to_string(),
                script_command: self.script_command.trim().to_string(),
                script_timeout_secs: self.script_timeout_secs,
                ..Default::default()
            },
        }
    }

    /// Appends a template variable chip such as `{{title}}` to an `agent_prompt` step.
    pub fn insert_variable(&mut self, token: &str) -> bool {
        if self.kind != WorkflowStepKind::AgentPrompt {
            return false;
        }
        let clean = token.trim();
        if clean.is_empty() {
            return false;
        }
        self.prompt = append_variable_token(&self.prompt, clean);
        true
    }

    /// Adds `att` to this step's attachments, deduplicated by upload id /
    /// workspace rel_path. Returns `Ok(true)` when appended, `Ok(false)` when
    /// an equivalent attachment was already present, and
    /// [`AttachmentStateError::TooManyAttachments`] at [`MAX_PROMPT_ATTACHMENTS`].
    pub fn add_attachment(&mut self, att: PromptAttachment) -> Result<bool, AttachmentStateError> {
        if self.attachments.len() >= MAX_PROMPT_ATTACHMENTS {
            return Err(AttachmentStateError::TooManyAttachments);
        }
        if has_prompt_attachment(&self.attachments, &att) {
            return Ok(false);
        }
        self.attachments.push(att);
        Ok(true)
    }

    /// Removes the attachment at `index`, returning it when present.
    pub fn remove_attachment(&mut self, index: usize) -> Option<PromptAttachment> {
        (index < self.attachments.len()).then(|| self.attachments.remove(index))
    }
}

/// Appends `token` onto `existing`, inserting a single space separator when `existing`
/// is non-empty and does not already end with whitespace.
pub fn append_variable_token(existing: &str, token: &str) -> String {
    let clean = token.trim();
    if clean.is_empty() {
        return existing.to_string();
    }
    if existing.is_empty() {
        return clean.to_string();
    }
    let needs_space = !existing.chars().last().is_some_and(char::is_whitespace);
    if needs_space {
        format!("{existing} {clean}")
    } else {
        format!("{existing}{clean}")
    }
}

/// Advances the chained dispatch workspace across one step, mirroring
/// `resolve_step_workspace_and_chain` in `agent_desk_core::workflow`:
/// `Existing` resolves the target session's workspace (falling back to
/// `base_workspace`), `New`/`NewSub` reset the chain to `base_workspace`,
/// `Continue` inherits the current chain, and non-`agent_prompt` steps leave
/// the chain untouched.
fn advance_step_workspace_chain(
    step: &WorkflowStepDraft,
    base_workspace: &str,
    chain_workspace: &str,
    session_workspace: &dyn Fn(&str) -> Option<String>,
) -> String {
    if step.kind != WorkflowStepKind::AgentPrompt {
        return chain_workspace.to_string();
    }
    match step.session_mode {
        WorkflowSessionMode::Existing => {
            let target = step.target_session_id.trim();
            if !target.is_empty()
                && let Some(ws) = session_workspace(target)
                && !ws.trim().is_empty()
            {
                return ws;
            }
            base_workspace.to_string()
        }
        WorkflowSessionMode::New | WorkflowSessionMode::NewSub => base_workspace.to_string(),
        WorkflowSessionMode::Continue => chain_workspace.to_string(),
    }
}

/// Resolves the effective workspace used to validate `@` workspace mentions and
/// step attachments for the `agent_prompt` step at `step_index`.
///
/// `prior_steps` are already-locked/executed steps preceding the editable
/// `steps` list (empty for Template / Run Launcher / Attach editors; the
/// `locked_steps` prefix for the Run Detail tail editor). `base_workspace` is
/// the run/modal workspace that `New`/`NewSub` steps dispatch into and the
/// initial chain value. `session_workspace` maps a session id to its
/// `workspace_path` (`None` entries fall back like the core engine).
pub fn resolve_step_effective_workspace(
    prior_steps: &[WorkflowStepDraft],
    steps: &[WorkflowStepDraft],
    step_index: usize,
    base_workspace: &str,
    session_workspace: impl Fn(&str) -> Option<String>,
) -> String {
    let lookup = &session_workspace;
    let mut chain = base_workspace.to_string();
    for step in prior_steps
        .iter()
        .chain(steps.iter().take(step_index.min(steps.len())))
    {
        chain = advance_step_workspace_chain(step, base_workspace, &chain, lookup);
    }
    match steps.get(step_index) {
        Some(step) => advance_step_workspace_chain(step, base_workspace, &chain, lookup),
        None => chain,
    }
}

/// Pure draft state for creating or editing a reusable [`WorkflowTemplate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowTemplateEditorDraft {
    pub editing_template_id: Option<String>,
    pub name: String,
    pub description: String,
    pub default_project_name: String,
    pub default_agent: Option<AgentType>,
    pub auto_approve: bool,
    pub steps: Vec<WorkflowStepDraft>,
    pub active_step_index: usize,
    pub error: Option<String>,
    pub submitting: bool,
    /// Count of `upload` attachments stripped when converting run steps into
    /// this template draft (templates only persist `workspace` `@` files).
    pub stripped_upload_count: usize,
    /// Non-blocking notice shown when uploads were stripped during conversion.
    pub notice: Option<String>,
}

impl Default for WorkflowTemplateEditorDraft {
    fn default() -> Self {
        Self::new_blank()
    }
}

impl WorkflowTemplateEditorDraft {
    /// Creates a blank template editor draft with one default `agent_prompt` step.
    pub fn new_blank() -> Self {
        Self {
            editing_template_id: None,
            name: String::new(),
            description: String::new(),
            default_project_name: String::new(),
            default_agent: None,
            auto_approve: false,
            steps: vec![WorkflowStepDraft::default()],
            active_step_index: 0,
            error: None,
            submitting: false,
            stripped_upload_count: 0,
            notice: None,
        }
    }

    /// Populates a template editor draft from an existing [`WorkflowTemplate`].
    pub fn from_template(template: &WorkflowTemplate) -> Self {
        let mut steps: Vec<WorkflowStepDraft> = template
            .steps
            .iter()
            .map(|spec| {
                let mut draft = WorkflowStepDraft::from_spec(spec);
                if draft.kind == WorkflowStepKind::AgentPrompt
                    && draft.session_mode == WorkflowSessionMode::Existing
                {
                    draft.session_mode = WorkflowSessionMode::Continue;
                    draft.target_session_id.clear();
                }
                draft
            })
            .collect();
        if steps.is_empty() {
            steps.push(WorkflowStepDraft::default());
        }
        Self {
            editing_template_id: Some(template.id.clone()),
            name: template.name.clone(),
            description: template.description.clone(),
            default_project_name: template.default_project_name.clone(),
            default_agent: template.default_agent.clone(),
            auto_approve: template.auto_approve,
            steps,
            active_step_index: 0,
            error: None,
            submitting: false,
            stripped_upload_count: 0,
            notice: None,
        }
    }

    /// Prefills a blank template editor draft from existing step drafts, downgrading `Existing`
    /// steps to `Continue`, clearing run-specific IDs and target sessions, and stripping
    /// `upload` attachments (templates only persist `workspace` `@` files). Stripped uploads
    /// are counted in `stripped_upload_count` and surfaced via a non-blocking `notice`.
    pub fn from_steps(name: &str, steps: &[WorkflowStepDraft]) -> Self {
        let mut draft = Self::new_blank();
        draft.name = name.trim().to_string();
        let mut stripped_upload_count = 0usize;
        let sanitized: Vec<WorkflowStepDraft> = steps
            .iter()
            .cloned()
            .map(|mut step| {
                step.id.clear();
                if step.kind == WorkflowStepKind::AgentPrompt
                    && step.session_mode == WorkflowSessionMode::Existing
                {
                    step.session_mode = WorkflowSessionMode::Continue;
                }
                step.target_session_id.clear();
                let before = step.attachments.len();
                step.attachments
                    .retain(|att| att.kind == ATTACHMENT_KIND_WORKSPACE);
                stripped_upload_count = stripped_upload_count
                    .saturating_add(before.saturating_sub(step.attachments.len()));
                step
            })
            .collect();
        if !sanitized.is_empty() {
            draft.steps = sanitized;
        }
        draft.stripped_upload_count = stripped_upload_count;
        if stripped_upload_count > 0 {
            draft.notice = Some(format!(
                "Removed {stripped_upload_count} uploaded file(s) — templates only support @ workspace attachments."
            ));
        }
        draft.active_step_index = 0;
        draft
    }

    /// Appends a new step of `kind` and focuses `active_step_index` on it.
    #[cfg(test)]
    pub fn add_step(&mut self, kind: WorkflowStepKind) {
        self.add_step_with_mode(kind, WorkflowSessionMode::Continue);
    }

    /// Appends a new step of `kind` with the specified `session_mode` and focuses it.
    pub fn add_step_with_mode(
        &mut self,
        kind: WorkflowStepKind,
        session_mode: WorkflowSessionMode,
    ) {
        add_step_to_list_with_mode(
            &mut self.steps,
            &mut self.active_step_index,
            kind,
            session_mode,
        );
        self.error = None;
    }

    /// Removes the step at `index` when more than one step remains.
    pub fn remove_step(&mut self, index: usize) -> bool {
        let removed = remove_step_from_list(&mut self.steps, &mut self.active_step_index, index);
        if removed {
            self.error = None;
        }
        removed
    }

    /// Moves the step at `index` one position earlier in the list.
    pub fn move_step_up(&mut self, index: usize) -> bool {
        if index == 0 {
            return false;
        }
        move_step_in_list(
            &mut self.steps,
            &mut self.active_step_index,
            index,
            index.saturating_sub(1),
        )
    }

    /// Moves the step at `index` one position later in the list.
    pub fn move_step_down(&mut self, index: usize) -> bool {
        move_step_in_list(
            &mut self.steps,
            &mut self.active_step_index,
            index,
            index.saturating_add(1),
        )
    }

    /// Inserts a variable token chip into `steps[step_index]` when it is an `agent_prompt`.
    pub fn insert_variable(&mut self, step_index: usize, token: &str) -> bool {
        insert_variable_in_step_list(&mut self.steps, step_index, token)
    }

    /// Validates draft fields and constructs a [`TemplateInput`] payload for `WorkflowEngine`.
    pub fn build_template_input(&self) -> Result<TemplateInput, String> {
        let clean_name = self.name.trim();
        if clean_name.is_empty() {
            return Err("Tên template không được để trống.".to_string());
        }
        if clean_name.contains('\0')
            || self.description.contains('\0')
            || self.default_project_name.contains('\0')
        {
            return Err("Nội dung template không được chứa ký tự rỗng (NUL).".to_string());
        }
        if clean_name.chars().count() > MAX_WORKFLOW_NAME_CHARS {
            return Err(format!(
                "Tên template tối đa {MAX_WORKFLOW_NAME_CHARS} ký tự."
            ));
        }

        let specs: Vec<WorkflowStepSpec> =
            self.steps.iter().map(WorkflowStepDraft::to_spec).collect();
        let validated_steps = validate_workflow_step_specs(&specs, false, true, true)
            .map_err(|err| err.to_string())?;

        Ok(TemplateInput {
            name: clean_name.to_string(),
            description: self.description.trim().to_string(),
            default_project_name: self.default_project_name.trim().to_string(),
            default_agent: self.default_agent.clone(),
            auto_approve: self.auto_approve,
            steps: validated_steps,
        })
    }
}

impl WorkflowAttachDraft {
    /// Builds an attach draft from a saved template, dropping the step ids and session targets
    /// that belong to runs the template was originally captured from.
    pub fn from_template(template: &WorkflowTemplate) -> Self {
        let steps: Vec<WorkflowStepDraft> = template
            .steps
            .iter()
            .map(WorkflowStepDraft::from_spec)
            .map(|mut step| {
                step.id.clear();
                step.target_session_id.clear();
                step
            })
            .collect();
        let mut draft = Self {
            source: WorkflowAttachSource::Template,
            template_id: Some(template.id.clone()),
            template_name: Some(template.name.clone()),
            combine_mode: WorkflowAttachCombineMode::Append,
            steps,
            active_step_index: 0,
            error: None,
        };
        if draft.uses_template_variables() {
            draft.combine_mode = WorkflowAttachCombineMode::TemplateVars;
        }
        draft
    }

    /// Builds an attach draft from one of the built-in Go starter presets.
    pub fn from_starter_preset(preset: &WorkflowStarterPreset) -> Self {
        let steps: Vec<WorkflowStepDraft> = preset
            .steps
            .iter()
            .map(WorkflowStepDraft::from_spec)
            .collect();
        let mut draft = Self {
            source: WorkflowAttachSource::Template,
            template_id: None,
            template_name: Some(preset.name.to_string()),
            combine_mode: WorkflowAttachCombineMode::Append,
            steps,
            active_step_index: 0,
            error: None,
        };
        if draft.uses_template_variables() {
            draft.combine_mode = WorkflowAttachCombineMode::TemplateVars;
        }
        draft
    }

    /// Builds an empty attach draft with one `agent_prompt(Continue)` step.
    pub fn from_custom() -> Self {
        Self {
            source: WorkflowAttachSource::Custom,
            template_id: None,
            template_name: None,
            combine_mode: WorkflowAttachCombineMode::Append,
            steps: vec![WorkflowStepDraft::agent_prompt(
                WorkflowSessionMode::Continue,
            )],
            active_step_index: 0,
            error: None,
        }
    }

    /// Builds a single-step `Handoff: <session>` draft that continues an existing session.
    pub fn from_existing_session(session: &Session) -> Self {
        let mut step = WorkflowStepDraft::agent_prompt(WorkflowSessionMode::Existing);
        step.target_session_id = session.id.trim().to_string();
        let title = session.title.trim();
        let label = if title.is_empty() {
            format!("Handoff: {}", session.id.trim())
        } else {
            format!("Handoff: {title}")
        };
        step.title = truncate_chars(&label, 60);
        Self {
            source: WorkflowAttachSource::Custom,
            template_id: None,
            template_name: None,
            combine_mode: WorkflowAttachCombineMode::Append,
            steps: vec![step],
            active_step_index: 0,
            error: None,
        }
    }

    /// Returns `true` when any `agent_prompt` step references `{{title}}`/`{{description}}`.
    pub fn uses_template_variables(&self) -> bool {
        step_drafts_use_template_variables(&self.steps)
    }

    /// Returns the chip label: the template name, or a generic custom-chain label.
    pub fn title_label(&self) -> String {
        self.template_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or("Chuỗi tuỳ chỉnh")
            .to_string()
    }

    /// Returns the display labels of the steps in execution order, for chip tooltips.
    ///
    /// `has_composer_attachments` lets an attachment-only `Append` composition
    /// (empty prompt + composer attachments) still preview its Step 0.
    pub fn preview_steps(&self, prompt: &str, has_composer_attachments: bool) -> Vec<String> {
        let mut labels = Vec::with_capacity(self.steps.len().saturating_add(1));
        if self.combine_mode == WorkflowAttachCombineMode::Append
            && (!prompt.trim().is_empty() || has_composer_attachments)
        {
            labels.push("Yêu cầu của bạn".to_string());
        }
        labels.extend(
            self.steps
                .iter()
                .enumerate()
                .map(|(index, step)| step_display_title(&step.to_spec(), index)),
        );
        labels
    }

    /// Returns `true` when the combine-mode toggle (`Append` vs `TemplateVars`) should be shown.
    ///
    /// Matches Go `WorkflowAttachControl`: only shown for template/preset drafts when the
    /// composer prompt is non-empty.
    pub fn should_show_combine_toggle(&self, prompt: &str) -> bool {
        self.source == WorkflowAttachSource::Template && !prompt.trim().is_empty()
    }

    /// Returns the Go-style numbered execution order preview line (`1. Step A → 2. Step B`).
    pub fn numbered_preview_line(&self, prompt: &str, has_composer_attachments: bool) -> String {
        let mut labels = Vec::with_capacity(self.steps.len().saturating_add(1));
        if self.combine_mode == WorkflowAttachCombineMode::Append
            && (!prompt.trim().is_empty() || has_composer_attachments)
        {
            labels.push("Yêu cầu của bạn".to_string());
        }
        labels.extend(
            self.steps
                .iter()
                .map(|step| format_single_workflow_step(&step.to_spec())),
        );
        labels
            .into_iter()
            .enumerate()
            .map(|(idx, label)| format!("{}. {label}", idx.saturating_add(1)))
            .collect::<Vec<_>>()
            .join(" → ")
    }

    /// Appends a step of `kind` and focuses `active_step_index` on it.
    #[cfg(test)]
    pub fn add_step(&mut self, kind: WorkflowStepKind) -> bool {
        self.add_step_with_mode(kind, WorkflowSessionMode::Continue)
    }

    /// Appends a step of `kind` with the given `session_mode` and focuses `active_step_index` on it.
    pub fn add_step_with_mode(
        &mut self,
        kind: WorkflowStepKind,
        session_mode: WorkflowSessionMode,
    ) -> bool {
        add_step_to_list_with_mode(
            &mut self.steps,
            &mut self.active_step_index,
            kind,
            session_mode,
        );
        self.error = None;
        true
    }

    /// Removes the step at `index` when more than one step remains.
    pub fn remove_step(&mut self, index: usize) -> bool {
        let removed = remove_step_from_list(&mut self.steps, &mut self.active_step_index, index);
        if removed {
            self.error = None;
        }
        removed
    }

    /// Moves the step at `index` one position earlier.
    pub fn move_step_up(&mut self, index: usize) -> bool {
        if index == 0 {
            return false;
        }
        move_step_in_list(
            &mut self.steps,
            &mut self.active_step_index,
            index,
            index.saturating_sub(1),
        )
    }

    /// Moves the step at `index` one position later.
    pub fn move_step_down(&mut self, index: usize) -> bool {
        move_step_in_list(
            &mut self.steps,
            &mut self.active_step_index,
            index,
            index.saturating_add(1),
        )
    }

    /// Sets the session mode of the `agent_prompt` step at `index`.
    pub fn set_step_mode(&mut self, index: usize, mode: WorkflowSessionMode) -> bool {
        let updated = set_step_mode_in_list(&mut self.steps, index, mode);
        if updated {
            self.error = None;
        }
        updated
    }

    /// Points the `agent_prompt` step at `index` at an existing session, clearing the mode back to
    /// `Continue` when the target is cleared.
    pub fn set_target_session(&mut self, index: usize, session_id: &str) -> bool {
        let updated = set_target_session_in_list(&mut self.steps, index, session_id);
        if updated {
            self.error = None;
        }
        updated
    }

    /// Inserts a variable token chip into `steps[step_index]` when it is an `agent_prompt`.
    pub fn insert_variable(&mut self, index: usize, token: &str) -> bool {
        insert_variable_in_step_list(&mut self.steps, index, token)
    }

    /// Validates the draft's own steps with the core workflow rules.
    pub fn validate(&self) -> Result<(), String> {
        let specs: Vec<WorkflowStepSpec> =
            self.steps.iter().map(WorkflowStepDraft::to_spec).collect();
        validate_workflow_step_specs(&specs, false, false, true)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    /// Combines the Composer prompt and `composer_attachments` with the attached
    /// steps and builds a [`StartRunInput`].
    ///
    /// * `Append`: the Composer prompt + attachments form Step 0 (an
    ///   attachment-only Step 0 is allowed when `prompt` is empty).
    /// * `TemplateVars`: `composer_attachments` merge into the first
    ///   `agent_prompt` step (existing attachments first, deduplicated, capped
    ///   at [`MAX_PROMPT_ATTACHMENTS`]); a clear error is returned when no
    ///   `agent_prompt` step exists to receive them.
    pub fn build_start_run_input(
        &self,
        prompt: &str,
        target: &AttachRunTarget<'_>,
        composer_attachments: &[PromptAttachment],
    ) -> Result<StartRunInput, String> {
        let workspace_path = target.workspace_path.trim();
        if workspace_path.is_empty() {
            return Err("Vui lòng chọn dự án (workspace) để chạy workflow.".to_string());
        }

        let prompt_text = prompt.trim();
        let has_composer_attachments = !composer_attachments.is_empty();
        let mut specs: Vec<WorkflowStepSpec> =
            self.steps.iter().map(WorkflowStepDraft::to_spec).collect();
        match self.combine_mode {
            WorkflowAttachCombineMode::Append => {
                if !prompt_text.is_empty() || has_composer_attachments {
                    specs.insert(
                        0,
                        WorkflowStepSpec {
                            title: first_non_empty_line(prompt_text, 60),
                            kind: WorkflowStepKind::AgentPrompt,
                            prompt: prompt_text.to_string(),
                            attachments: composer_attachments.to_vec(),
                            session_mode: Some(
                                target
                                    .first_step_session_mode
                                    .unwrap_or(WorkflowSessionMode::Continue),
                            ),
                            ..Default::default()
                        },
                    );
                }
            }
            WorkflowAttachCombineMode::TemplateVars => {
                if has_composer_attachments {
                    let Some(first_agent_step) = specs
                        .iter_mut()
                        .find(|spec| spec.kind == WorkflowStepKind::AgentPrompt)
                    else {
                        return Err(
                            "Không có bước agent_prompt nào để gộp tệp đính kèm từ Composer."
                                .to_string(),
                        );
                    };
                    first_agent_step.attachments = merge_queued_attachments(
                        &first_agent_step.attachments,
                        composer_attachments,
                    )
                    .map_err(|_| {
                        format!(
                            "Mỗi bước workflow chỉ hỗ trợ tối đa {MAX_PROMPT_ATTACHMENTS} tệp đính kèm."
                        )
                    })?;
                }
            }
        }
        force_first_step_session_mode(&mut specs, target.first_step_session_mode);

        let steps = validate_workflow_step_specs(&specs, false, false, true)
            .map_err(|err| err.to_string())?;

        let input_title = if prompt_text.is_empty() {
            String::new()
        } else {
            first_non_empty_line(prompt_text, 80)
        };
        let input_description = prompt_text.to_string();

        let prompt_short_title = first_non_empty_line(prompt_text, 60);
        let template_name = self
            .template_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty());
        // Only fall back to the first step title when there is no template name to lead with.
        let short_title = if template_name.is_none() && prompt_short_title.is_empty() {
            steps
                .first()
                .map(|spec| truncate_chars(spec.title.trim(), 60))
                .unwrap_or_default()
        } else {
            prompt_short_title
        };
        let name = match template_name {
            Some(name) if !short_title.is_empty() => format!("{name} · {short_title}"),
            Some(name) => name.to_string(),
            None => short_title,
        };
        let name = truncate_chars(&name, 80);

        if name.contains('\0')
            || input_title.contains('\0')
            || input_description.contains('\0')
            || target.session_title.contains('\0')
        {
            return Err("Dữ liệu đầu vào workflow không được chứa ký tự rỗng (NUL).".to_string());
        }

        let project_name = {
            let trimmed = target.project_name.trim();
            if trimmed.is_empty() {
                project_name_from_path(workspace_path)
            } else {
                trimmed.to_string()
            }
        };

        Ok(StartRunInput {
            name,
            template_id: match self.source {
                WorkflowAttachSource::Template => self
                    .template_id
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string(),
                WorkflowAttachSource::Custom => String::new(),
            },
            node_id: target.node_id.trim().to_string(),
            workspace_path: workspace_path.to_string(),
            project_name,
            task_id: String::new(),
            attach_session_id: target.attach_session_id.trim().to_string(),
            parent_session_id: target.parent_session_id.trim().to_string(),
            group_id: target.group_id.trim().to_string(),
            session_title: target.session_title.trim().to_string(),
            default_agent: target.default_agent.clone(),
            auto_approve: None,
            input_title,
            input_description,
            steps,
            ..Default::default()
        })
    }
}

/// Pure draft state for live-editing the editable tail steps and workspace of an active or
/// failed [`WorkflowRun`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRunStepsEditorDraft {
    pub run_id: String,
    pub locked_steps: Vec<WorkflowStepDraft>,
    pub steps: Vec<WorkflowStepDraft>,
    pub active_step_index: usize,
    pub workspace_path: String,
    pub project_name: String,
    pub error: Option<String>,
    pub submitting: bool,
}

/// Ordered operations executed when saving the Run Detail tail/project editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEditorSaveOp {
    Steps,
    Project,
}

/// Returns the execution plan for saving `run_editor`, placing `Steps` before `Project` so
/// project-change auto-dispatch cannot advance `editable_start_index` underneath tail edits.
pub fn run_editor_save_plan(workspace_changed: bool) -> Vec<RunEditorSaveOp> {
    if workspace_changed {
        vec![RunEditorSaveOp::Steps, RunEditorSaveOp::Project]
    } else {
        vec![RunEditorSaveOp::Steps]
    }
}

impl WorkflowRunStepsEditorDraft {
    /// Builds a live tail editor from `run`, returning `None` for terminal (`Completed` /
    /// `Cancelled`) runs.
    pub fn from_run(run: &WorkflowRun) -> Option<Self> {
        if !is_run_editable_status(run.status) {
            return None;
        }
        let start = WorkflowEngine::find_editable_step_start_index(run).min(run.steps.len());
        let locked_steps = run.steps[..start]
            .iter()
            .map(|step| WorkflowStepDraft::from_spec(&step.spec))
            .collect();
        let steps = run.steps[start..]
            .iter()
            .map(|step| WorkflowStepDraft::from_spec(&step.spec))
            .collect();
        Some(Self {
            run_id: run.id.clone(),
            locked_steps,
            steps,
            active_step_index: 0,
            workspace_path: run.workspace_path.clone(),
            project_name: run.project_name.clone(),
            error: None,
            submitting: false,
        })
    }

    /// Returns `true` when the edited workspace path differs from `run.workspace_path`.
    pub fn is_workspace_dirty(&self, run: &WorkflowRun) -> bool {
        normalize_workspace_path_for_compare(&self.workspace_path)
            != normalize_workspace_path_for_compare(&run.workspace_path)
    }

    /// Updates the draft workspace path and project name, clearing any validation error.
    pub fn set_workspace(&mut self, workspace_path: String, project_name: String) {
        if let Some((resolved_name, resolved_ws)) = named_workspace(&project_name, &workspace_path)
        {
            self.project_name = resolved_name;
            self.workspace_path = resolved_ws;
        } else {
            self.project_name = project_name.trim().to_string();
            self.workspace_path.clear();
        }
        self.error = None;
    }

    /// Appends a new step of `kind` to the editable tail and focuses `active_step_index` on it.
    #[cfg(test)]
    pub fn add_step(&mut self, kind: WorkflowStepKind) {
        self.add_step_with_mode(kind, WorkflowSessionMode::Continue);
    }

    /// Appends a new step of `kind` with `session_mode` to the editable tail and focuses it.
    pub fn add_step_with_mode(
        &mut self,
        kind: WorkflowStepKind,
        session_mode: WorkflowSessionMode,
    ) {
        add_step_to_list_with_mode(
            &mut self.steps,
            &mut self.active_step_index,
            kind,
            session_mode,
        );
        self.error = None;
    }

    /// Removes the step at `index` when at least one step remains overall (so a non-empty
    /// `locked_steps` prefix permits clearing the editable tail down to empty).
    pub fn remove_step(&mut self, index: usize) -> bool {
        let min_len = usize::from(self.locked_steps.is_empty());
        let removed = remove_step_from_list_with_min(
            &mut self.steps,
            &mut self.active_step_index,
            index,
            min_len,
        );
        if removed {
            self.error = None;
        }
        removed
    }

    /// Moves the editable step at `index` one position earlier.
    pub fn move_step_up(&mut self, index: usize) -> bool {
        if index == 0 {
            return false;
        }
        move_step_in_list(
            &mut self.steps,
            &mut self.active_step_index,
            index,
            index.saturating_sub(1),
        )
    }

    /// Moves the editable step at `index` one position later.
    pub fn move_step_down(&mut self, index: usize) -> bool {
        move_step_in_list(
            &mut self.steps,
            &mut self.active_step_index,
            index,
            index.saturating_add(1),
        )
    }

    /// Inserts a variable token chip into `steps[step_index]` when it is an `agent_prompt`.
    pub fn insert_variable(&mut self, step_index: usize, token: &str) -> bool {
        insert_variable_in_step_list(&mut self.steps, step_index, token)
    }

    /// Sets the session mode of the `agent_prompt` step at `index`.
    pub fn set_step_mode(&mut self, index: usize, mode: WorkflowSessionMode) -> bool {
        let updated = set_step_mode_in_list(&mut self.steps, index, mode);
        if updated {
            self.error = None;
        }
        updated
    }

    /// Points the `agent_prompt` step at `index` at an existing session, clearing the mode back to
    /// `Continue` when the target is cleared.
    pub fn set_target_session(&mut self, index: usize, session_id: &str) -> bool {
        let updated = set_target_session_in_list(&mut self.steps, index, session_id);
        if updated {
            self.error = None;
        }
        updated
    }

    /// Validates and builds the editable tail [`WorkflowStepSpec`] list for `update_run_steps`.
    pub fn build_steps(&self) -> Result<Vec<WorkflowStepSpec>, String> {
        let specs: Vec<WorkflowStepSpec> =
            self.steps.iter().map(WorkflowStepDraft::to_spec).collect();
        let allow_empty = !self.locked_steps.is_empty();
        validate_workflow_step_specs(&specs, allow_empty, false, true)
            .map_err(|err| err.to_string())
    }

    /// Refreshes `locked_steps` and `steps` from a persisted `WorkflowRun` while preserving the
    /// user's edited workspace/project selection for retrying a failed project update.
    pub fn sync_steps_from_saved_run(&mut self, run: &WorkflowRun) {
        let Some(fresh) = Self::from_run(run) else {
            return;
        };
        self.locked_steps = fresh.locked_steps;
        self.steps = fresh.steps;
        if self.steps.is_empty() {
            self.active_step_index = 0;
        } else if self.active_step_index >= self.steps.len() {
            self.active_step_index = self.steps.len().saturating_sub(1);
        }
    }

    /// Prunes tail steps whose step IDs are now locked in `run`, prepends any previously-locked
    /// steps that became editable again (e.g. `Running -> Failed`), and keeps `locked_steps` in sync.
    ///
    /// Returns `true` when `self.steps` was modified (pruned or prepended).
    pub fn prune_locked_prefix(&mut self, run: &WorkflowRun) -> bool {
        let start = WorkflowEngine::find_editable_step_start_index(run).min(run.steps.len());
        let prev_locked_ids: HashSet<String> = self
            .locked_steps
            .iter()
            .map(|step| step.id.trim().to_string())
            .filter(|id| !id.is_empty())
            .collect();
        let locked_differs = start != self.locked_steps.len()
            || run.steps[..start]
                .iter()
                .zip(self.locked_steps.iter())
                .any(|(run_step, draft_step)| run_step.spec.id.trim() != draft_step.id.trim());
        if locked_differs {
            self.locked_steps = run.steps[..start]
                .iter()
                .map(|step| WorkflowStepDraft::from_spec(&step.spec))
                .collect();
        }
        let locked_ids: HashSet<&str> = run.steps[..start]
            .iter()
            .map(|step| step.spec.id.trim())
            .filter(|id| !id.is_empty())
            .collect();
        let before = self.steps.len();
        if !locked_ids.is_empty() {
            self.steps.retain(|step| {
                let id = step.id.trim();
                id.is_empty() || !locked_ids.contains(id)
            });
        }
        let pruned = self.steps.len() < before;

        let unlocked: Vec<WorkflowStepDraft> = if prev_locked_ids.is_empty() {
            Vec::new()
        } else {
            let existing_tail_ids: HashSet<&str> = self
                .steps
                .iter()
                .map(|step| step.id.trim())
                .filter(|id| !id.is_empty())
                .collect();
            run.steps[start..]
                .iter()
                .filter(|step| {
                    let id = step.spec.id.trim();
                    !id.is_empty()
                        && prev_locked_ids.contains(id)
                        && !locked_ids.contains(id)
                        && !existing_tail_ids.contains(id)
                })
                .map(|step| WorkflowStepDraft::from_spec(&step.spec))
                .collect()
        };
        let prepended_count = unlocked.len();
        if prepended_count > 0 {
            let mut next_steps = unlocked;
            next_steps.append(&mut self.steps);
            self.steps = next_steps;
        }

        if self.steps.is_empty() {
            self.active_step_index = 0;
        } else {
            self.active_step_index = self
                .active_step_index
                .saturating_add(prepended_count)
                .min(self.steps.len().saturating_sub(1));
        }

        pruned || prepended_count > 0
    }
}

/// Returns `true` when the Composer can submit a prompt with an attached workflow.
pub fn can_send_with_attach(eligibility: ComposerEligibility) -> bool {
    eligibility.is_editable()
}

impl WorkspaceState {
    /// Extracts the [`AttachRunTarget`] for starting an attached workflow run from either the
    /// active `new_session_draft` or the currently selected session.
    pub fn attach_run_target(&self) -> Option<AttachRunTarget<'_>> {
        if let Some(draft) = self.new_session_draft.as_ref() {
            let workspace_path = draft.workspace_path.trim();
            if workspace_path.is_empty() {
                return None;
            }
            return Some(AttachRunTarget {
                workspace_path,
                project_name: draft.project_name.trim(),
                node_id: "",
                attach_session_id: "",
                parent_session_id: draft
                    .parent_session_id
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or(""),
                group_id: draft.group_id.as_deref().map(str::trim).unwrap_or(""),
                session_title: "",
                default_agent: Some(AgentType::Antigravity),
                first_step_session_mode: Some(WorkflowSessionMode::New),
            });
        }

        let session = self.active_session().or_else(|| {
            self.selected_session_id
                .as_deref()
                .and_then(|sid| self.synthetic_sessions.get(sid))
        })?;
        let workspace_path = session.workspace_path.trim();
        let attach_session_id = session.id.trim();
        if workspace_path.is_empty() || attach_session_id.is_empty() {
            return None;
        }

        Some(AttachRunTarget {
            workspace_path,
            project_name: session.project_name.trim(),
            node_id: session.node_id.trim(),
            attach_session_id,
            parent_session_id: "",
            group_id: "",
            session_title: "",
            default_agent: Some(session.agent_type.clone()),
            first_step_session_mode: None,
        })
    }
}

/// Pure draft state for launching a new [`WorkflowRun`] from a template or custom steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRunLauncherDraft {
    pub mode: WorkflowRunLauncherMode,
    pub template_id: Option<String>,
    pub name: String,
    pub project_name: String,
    pub workspace_path: String,
    pub attach_session_id: Option<String>,
    pub parent_session_id: Option<String>,
    pub group_id: Option<String>,
    pub session_title: String,
    pub auto_approve: bool,
    pub input_title: String,
    pub input_description: String,
    pub custom_steps: Vec<WorkflowStepDraft>,
    pub active_custom_step_index: usize,
    pub error: Option<String>,
    pub submitting: bool,
}

impl Default for WorkflowRunLauncherDraft {
    fn default() -> Self {
        Self {
            mode: WorkflowRunLauncherMode::FromTemplate,
            template_id: None,
            name: String::new(),
            project_name: String::new(),
            workspace_path: String::new(),
            attach_session_id: None,
            parent_session_id: None,
            group_id: None,
            session_title: String::new(),
            auto_approve: false,
            input_title: String::new(),
            input_description: String::new(),
            custom_steps: vec![WorkflowStepDraft::default()],
            active_custom_step_index: 0,
            error: None,
            submitting: false,
        }
    }
}

impl WorkflowRunLauncherDraft {
    /// Initializes a Run Launcher draft pre-populated from an optional template, session to attach,
    /// and currently selected sidebar project in `snapshot`.
    pub fn from_context(
        templates: &[WorkflowTemplate],
        snapshot: &WorkspaceSnapshot,
        template_id: Option<&str>,
        attach_session_id: Option<&str>,
        selected_project: Option<&str>,
    ) -> Self {
        let mut draft = Self::default();

        let matched_attach = attach_session_id
            .map(str::trim)
            .filter(|sid| !sid.is_empty())
            .and_then(|sid| snapshot.sessions.iter().find(|sess| sess.id == sid));
        if let Some(sess) = matched_attach {
            draft.set_attach_session(Some(sess));
        }

        let explicit_tpl = template_id
            .map(str::trim)
            .filter(|tid| !tid.is_empty())
            .and_then(|tid| templates.iter().find(|tpl| tpl.id == tid));

        if let Some(tpl) = explicit_tpl {
            draft.select_template(Some(tpl));
        } else if let Some(first_tpl) = templates.first() {
            draft.select_template(Some(first_tpl));
        } else {
            draft.mode = WorkflowRunLauncherMode::Custom;
        }

        if draft.workspace_path.trim().is_empty() {
            let preferred_project = explicit_tpl
                .map(|tpl| tpl.default_project_name.as_str())
                .filter(|name| !name.trim().is_empty())
                .or_else(|| selected_project.filter(|name| !name.trim().is_empty()))
                .or_else(|| {
                    templates
                        .first()
                        .map(|tpl| tpl.default_project_name.as_str())
                        .filter(|name| !name.trim().is_empty())
                });
            if let Some((proj, ws)) = resolve_launcher_workspace(snapshot, preferred_project) {
                draft.project_name = proj;
                draft.workspace_path = ws;
            }
        }

        draft
    }

    /// Switches to `FromTemplate` mode for `Some(template)`, or `Custom` mode for `None`.
    pub fn select_template(&mut self, template: Option<&WorkflowTemplate>) {
        match template {
            Some(tpl) => {
                self.mode = WorkflowRunLauncherMode::FromTemplate;
                self.template_id = Some(tpl.id.clone());
                self.auto_approve = tpl.auto_approve;
            }
            None => {
                self.mode = WorkflowRunLauncherMode::Custom;
                self.template_id = None;
                if self.custom_steps.is_empty() {
                    self.custom_steps.push(WorkflowStepDraft::default());
                    self.active_custom_step_index = 0;
                }
            }
        }
        self.error = None;
    }

    /// Sets the target project name and workspace path for the new run.
    pub fn select_workspace(
        &mut self,
        project_name: impl Into<String>,
        workspace_path: impl Into<String>,
    ) {
        let proj = project_name.into();
        let ws = workspace_path.into();
        if let Some((resolved_name, resolved_ws)) = named_workspace(&proj, &ws) {
            self.project_name = resolved_name;
            self.workspace_path = resolved_ws;
        } else {
            self.project_name = proj.trim().to_string();
            self.workspace_path.clear();
        }
        self.error = None;
    }

    /// Attaches or detaches an existing session to wait on / continue from.
    pub fn set_attach_session(&mut self, session: Option<&Session>) {
        match session {
            Some(sess) => {
                self.attach_session_id = Some(sess.id.clone());
                if let Some((proj, ws)) = named_workspace(&sess.project_name, &sess.workspace_path)
                {
                    self.project_name = proj;
                    self.workspace_path = ws;
                }
            }
            None => {
                self.attach_session_id = None;
            }
        }
        self.error = None;
    }

    /// Appends a custom step of `kind` and focuses `active_custom_step_index` on it.
    #[cfg(test)]
    pub fn add_custom_step(&mut self, kind: WorkflowStepKind) {
        self.add_custom_step_with_mode(kind, WorkflowSessionMode::Continue);
    }

    /// Appends a custom step of `kind` with `session_mode` and focuses `active_custom_step_index`.
    pub fn add_custom_step_with_mode(
        &mut self,
        kind: WorkflowStepKind,
        session_mode: WorkflowSessionMode,
    ) {
        add_step_to_list_with_mode(
            &mut self.custom_steps,
            &mut self.active_custom_step_index,
            kind,
            session_mode,
        );
        self.error = None;
    }

    /// Removes the custom step at `index` when more than one step remains.
    pub fn remove_custom_step(&mut self, index: usize) -> bool {
        let removed = remove_step_from_list(
            &mut self.custom_steps,
            &mut self.active_custom_step_index,
            index,
        );
        if removed {
            self.error = None;
        }
        removed
    }

    /// Moves the custom step at `index` one position earlier.
    pub fn move_custom_step_up(&mut self, index: usize) -> bool {
        if index == 0 {
            return false;
        }
        move_step_in_list(
            &mut self.custom_steps,
            &mut self.active_custom_step_index,
            index,
            index.saturating_sub(1),
        )
    }

    /// Moves the custom step at `index` one position later.
    pub fn move_custom_step_down(&mut self, index: usize) -> bool {
        move_step_in_list(
            &mut self.custom_steps,
            &mut self.active_custom_step_index,
            index,
            index.saturating_add(1),
        )
    }

    /// Inserts a template variable token into `custom_steps[step_index]`.
    pub fn insert_custom_variable(&mut self, step_index: usize, token: &str) -> bool {
        insert_variable_in_step_list(&mut self.custom_steps, step_index, token)
    }

    /// Returns `true` when any selected step prompt references `{{title}}` or `{{description}}`.
    pub fn uses_template_variables(&self, templates: &[WorkflowTemplate]) -> bool {
        match self.mode {
            WorkflowRunLauncherMode::FromTemplate => self
                .template_id
                .as_deref()
                .and_then(|tid| templates.iter().find(|tpl| tpl.id == tid))
                .is_some_and(|tpl| {
                    tpl.steps.iter().any(|step| {
                        step.kind == WorkflowStepKind::AgentPrompt
                            && (step.prompt.contains("{{title}}")
                                || step.prompt.contains("{{description}}"))
                    })
                }),
            WorkflowRunLauncherMode::Custom => self.custom_steps.iter().any(|step| {
                step.kind == WorkflowStepKind::AgentPrompt
                    && (step.prompt.contains("{{title}}")
                        || step.prompt.contains("{{description}}"))
            }),
        }
    }

    /// Validates draft fields and constructs a [`StartRunInput`] payload for `WorkflowEngine`.
    pub fn build_start_run_input(
        &self,
        templates: &[WorkflowTemplate],
    ) -> Result<StartRunInput, String> {
        let workspace_path = self.workspace_path.trim();
        if workspace_path.is_empty() {
            return Err("Vui lòng chọn dự án (workspace) để chạy workflow.".to_string());
        }
        let name = self.name.trim();
        if name.contains('\0')
            || self.session_title.contains('\0')
            || self.input_title.contains('\0')
            || self.input_description.contains('\0')
        {
            return Err("Dữ liệu đầu vào workflow không được chứa ký tự rỗng (NUL).".to_string());
        }
        if name.chars().count() > MAX_WORKFLOW_NAME_CHARS {
            return Err(format!("Tên run tối đa {MAX_WORKFLOW_NAME_CHARS} ký tự."));
        }

        let (template_id, steps) = match self.mode {
            WorkflowRunLauncherMode::FromTemplate => {
                let tid = self
                    .template_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Vui lòng chọn template workflow.".to_string())?;
                if !templates.iter().any(|tpl| tpl.id == tid) {
                    return Err("Template workflow đã chọn không còn tồn tại.".to_string());
                }
                (tid.to_string(), Vec::new())
            }
            WorkflowRunLauncherMode::Custom => {
                let specs: Vec<WorkflowStepSpec> = self
                    .custom_steps
                    .iter()
                    .map(WorkflowStepDraft::to_spec)
                    .collect();
                let validated = validate_workflow_step_specs(&specs, false, false, true)
                    .map_err(|err| err.to_string())?;
                (String::new(), validated)
            }
        };

        let project_name = {
            let trimmed = self.project_name.trim();
            if trimmed.is_empty() {
                project_name_from_path(workspace_path)
            } else {
                trimmed.to_string()
            }
        };

        Ok(StartRunInput {
            name: name.to_string(),
            template_id,
            node_id: String::new(),
            workspace_path: workspace_path.to_string(),
            project_name,
            task_id: String::new(),
            attach_session_id: self
                .attach_session_id
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .to_string(),
            parent_session_id: self
                .parent_session_id
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .to_string(),
            group_id: self
                .group_id
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .to_string(),
            session_title: self.session_title.trim().to_string(),
            default_agent: None,
            auto_approve: Some(self.auto_approve),
            input_title: self.input_title.trim().to_string(),
            input_description: self.input_description.trim().to_string(),
            steps,
            ..Default::default()
        })
    }
}

/// Pure, GPU-free Desktop UI state for Workflows (Templates, Runs, Filters, and Form Drafts).
#[derive(Debug, Clone, Default)]
pub struct WorkflowUiState {
    pub templates: Vec<WorkflowTemplate>,
    pub runs: Vec<WorkflowRun>,
    pub tab: WorkflowTab,
    pub filter: WorkflowRunFilter,
    pub selected_run_id: Option<String>,
    pub selected_template_id: Option<String>,
    pub expanded_rendered_steps: HashSet<String>,
    pub expanded_output_steps: HashSet<String>,
    pub offline_unavailable: bool,
    pub template_editor: WorkflowTemplateEditorDraft,
    pub run_launcher: WorkflowRunLauncherDraft,
    pub attach: Option<WorkflowAttachDraft>,
    pub attach_editor_backup: Option<Option<WorkflowAttachDraft>>,
    pub attach_popover_open: bool,
    pub attach_popover_search_query: String,
    pub step_editor_collapsed: bool,
    pub run_editor: Option<WorkflowRunStepsEditorDraft>,
    /// Transient attachment UI state for the active workflow step editor
    /// (`@` mention popup, upload progress, notices, per-scope draft upload ids).
    pub step_attachment_ui: WorkflowStepAttachmentUiState,
    /// Upload attachment IDs submitted with an in-flight `start_run` /
    /// `update_run_steps` call; kept protected from the orphan sweeper until
    /// the blocking engine call returns.
    pub in_flight_upload_ids: HashSet<String>,
    pub pending_delete_template_id: Option<String>,
    pub pending_delete_run_id: Option<String>,
    pub detail_menu_open: bool,
    pub checkpoint_retry_target_index: Option<usize>,
    pub checkpoint_retry_mode: WorkflowRetrySessionMode,
    pub cancel_stop_active_session: bool,
    pub action_pending: bool,
    pub action_error: Option<String>,
    pub sidebar_collapsed: bool,
}

impl WorkflowUiState {
    pub fn toggle_sidebar(&mut self) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
    }

    /// Replaces cached templates and runs, normalizes ordering, and reconciles active selections.
    pub fn replace_workflows(
        &mut self,
        mut templates: Vec<WorkflowTemplate>,
        mut runs: Vec<WorkflowRun>,
    ) {
        templates.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        runs.sort_by(|a, b| {
            b.status
                .is_active()
                .cmp(&a.status.is_active())
                .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
                .then_with(|| a.id.cmp(&b.id))
        });
        self.templates = templates;
        self.runs = runs;
        if let Some(editor) = self.run_editor.as_mut() {
            if let Some(updated_run) = self.runs.iter().find(|run| run.id == editor.run_id) {
                if !is_run_editable_status(updated_run.status) {
                    self.run_editor = None;
                } else {
                    let had_steps = !editor.steps.is_empty();
                    let pruned = editor.prune_locked_prefix(updated_run);
                    if had_steps && pruned && editor.steps.is_empty() {
                        self.run_editor = None;
                    }
                }
            } else {
                self.run_editor = None;
            }
        }
        self.reconcile_selection();
    }

    /// Sets or clears the Composer workflow attach draft and closes the attach popover.
    pub fn set_attach(&mut self, draft: Option<WorkflowAttachDraft>) {
        self.attach = draft;
        self.attach_editor_backup = None;
        self.attach_popover_open = false;
        self.attach_popover_search_query.clear();
        self.step_editor_collapsed = false;
        self.step_attachment_ui.clear_transient();
    }

    /// Clears transient step-attachment UI (mention popup, upload progress,
    /// error/notice) while retaining `created_draft_upload_ids`.
    pub fn clear_step_attachment_ui_transient(&mut self) {
        self.step_attachment_ui.clear_transient();
    }

    /// Snapshots the prior `attach` draft before opening `WorkflowAttachEditor`, optionally
    /// installing `replacement` (`Custom follow-up steps` / `Hand off`) as the editable draft.
    pub fn begin_attach_editor(&mut self, replacement: Option<WorkflowAttachDraft>) -> bool {
        if let Some(next_draft) = replacement {
            let prev = self.attach.clone();
            self.set_attach(Some(next_draft));
            self.attach_editor_backup = Some(prev);
            true
        } else if self.attach.is_some() {
            self.attach_editor_backup = Some(self.attach.clone());
            self.attach_popover_open = false;
            self.attach_popover_search_query.clear();
            self.step_editor_collapsed = false;
            true
        } else {
            false
        }
    }

    /// Validates the active attach draft and clears the cancel backup so edits persist.
    pub fn commit_attach_editor(&mut self) -> Result<(), String> {
        let Some(attach) = self.attach.as_mut() else {
            self.attach_editor_backup = None;
            return Ok(());
        };
        if let Err(err_msg) = attach.validate() {
            attach.error = Some(err_msg.clone());
            return Err(err_msg);
        }
        attach.error = None;
        self.attach_editor_backup = None;
        Ok(())
    }

    /// Restores the pre-edit attach snapshot when `WorkflowAttachEditor` is cancelled/dismissed.
    pub fn cancel_attach_editor(&mut self) {
        if let Some(prev) = self.attach_editor_backup.take() {
            self.attach = prev;
        }
    }

    /// Toggles the Composer workflow attach popover and clears any stale attach/action error.
    pub fn toggle_attach_popover(&mut self) {
        self.attach_popover_open = !self.attach_popover_open;
        self.attach_popover_search_query.clear();
        if let Some(attach) = &mut self.attach {
            attach.error = None;
        }
        self.action_error = None;
    }

    /// Opens the live tail editor for `run`, returning `false` when `run` is already terminal.
    pub fn open_run_editor(&mut self, run: &WorkflowRun) -> bool {
        let Some(draft) = WorkflowRunStepsEditorDraft::from_run(run) else {
            return false;
        };
        self.run_editor = Some(draft);
        self.step_editor_collapsed = false;
        true
    }

    /// Closes any open live run tail editor.
    pub fn close_run_editor(&mut self) {
        self.run_editor = None;
        self.step_attachment_ui.clear_transient();
    }

    /// Updates whether the embedded server / workflow engine is unavailable.
    pub fn set_offline_unavailable(&mut self, offline: bool) {
        self.offline_unavailable = offline;
    }

    /// Switches the Workflows sub-tab and optionally selects a specific run (expanding filter to
    /// `All` if that run is already terminal).
    pub fn open(&mut self, tab: WorkflowTab, run_id: Option<String>) {
        self.tab = tab;
        self.action_error = None;
        self.pending_delete_run_id = None;
        self.pending_delete_template_id = None;
        self.detail_menu_open = false;
        if let Some(raw_id) = run_id {
            let trimmed = raw_id.trim();
            if !trimmed.is_empty() {
                if let Some(target_run) = self.runs.iter().find(|run| run.id == trimmed)
                    && !target_run.status.is_active()
                {
                    self.filter = WorkflowRunFilter::All;
                }
                self.selected_run_id = Some(trimmed.to_string());
            }
        }
        self.reconcile_selection();
    }

    /// Selects a workflow run ID for the Runs detail pane.
    pub fn select_run(&mut self, run_id: Option<String>) {
        self.selected_run_id = run_id;
        self.checkpoint_retry_target_index = None;
        self.pending_delete_run_id = None;
        self.detail_menu_open = false;
        self.reconcile_selection();
        if self
            .run_editor
            .as_ref()
            .is_some_and(|ed| self.selected_run_id.as_deref() != Some(ed.run_id.as_str()))
        {
            self.run_editor = None;
        }
    }

    /// Selects a workflow template ID on the Templates tab.
    pub fn select_template(&mut self, template_id: Option<String>) {
        self.selected_template_id = template_id;
        self.pending_delete_template_id = None;
        self.reconcile_selection();
    }

    /// Switches between Runs and Templates tabs.
    pub fn set_tab(&mut self, tab: WorkflowTab) {
        self.tab = tab;
        self.detail_menu_open = false;
    }

    /// Updates the run list filter (`Active` vs `All`) and reconciles selection.
    pub fn set_filter(&mut self, filter: WorkflowRunFilter) {
        self.filter = filter;
        self.pending_delete_run_id = None;
        self.detail_menu_open = false;
        self.reconcile_selection();
    }

    /// Toggles visibility of a step's `rendered_prompt` block.
    pub fn toggle_rendered_step(&mut self, step_key: &str) {
        toggle_hashset_key(&mut self.expanded_rendered_steps, step_key);
    }

    /// Toggles visibility of a step's `output_summary` block.
    pub fn toggle_output_step(&mut self, step_key: &str) {
        toggle_hashset_key(&mut self.expanded_output_steps, step_key);
    }

    /// Returns the count of currently active (`Running | WaitingCheckpoint | Paused`) runs.
    pub fn active_runs_count(&self) -> usize {
        self.runs
            .iter()
            .filter(|run| run.status.is_active())
            .count()
    }

    /// Returns workflow runs matching `self.filter`, preserving sorted order.
    pub fn filtered_runs(&self) -> Vec<&WorkflowRun> {
        match self.filter {
            WorkflowRunFilter::Active => self
                .runs
                .iter()
                .filter(|run| run.status.is_active())
                .collect(),
            WorkflowRunFilter::All => self.runs.iter().collect(),
        }
    }

    /// Returns the currently selected run, if present in `self.runs`.
    pub fn selected_run(&self) -> Option<&WorkflowRun> {
        let id = self.selected_run_id.as_deref()?;
        self.runs.iter().find(|run| run.id == id)
    }

    /// Returns the currently selected template, if present in `self.templates`.
    pub fn selected_template(&self) -> Option<&WorkflowTemplate> {
        let id = self.selected_template_id.as_deref()?;
        self.templates.iter().find(|tpl| tpl.id == id)
    }

    /// Returns the active workflow run associated with `session_id`, prioritizing runs where
    /// `current_session_id == session_id`.
    pub fn active_for_session(&self, session_id: &str) -> Option<&WorkflowRun> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return None;
        }
        let mut fallback: Option<&WorkflowRun> = None;
        for run in &self.runs {
            if !run.status.is_active() {
                continue;
            }
            if run.current_session_id.trim() == sid {
                return Some(run);
            }
            if fallback.is_none() && workflow_run_references_session(run, sid) {
                fallback = Some(run);
            }
        }
        fallback
    }

    /// Returns `true` when any active workflow run references `session_id`.
    pub fn has_active_for_session(&self, session_id: &str) -> bool {
        self.active_for_session(session_id).is_some()
    }

    /// Returns `true` when `session_id` is currently executing an active `agent_prompt` step.
    pub fn is_session_locked(&self, session_id: &str) -> bool {
        let sid = session_id.trim();
        if sid.is_empty() {
            return false;
        }
        self.runs.iter().any(|run| is_run_locking_session(run, sid))
    }

    fn reconcile_selection(&mut self) {
        if let Some(ref sel_tpl) = self.selected_template_id
            && !self.templates.iter().any(|tpl| tpl.id == *sel_tpl)
        {
            self.selected_template_id = None;
        }
        if self.selected_template_id.is_none() {
            self.selected_template_id = self.templates.first().map(|tpl| tpl.id.clone());
        }

        if let Some(ref del_tpl) = self.pending_delete_template_id
            && !self.templates.iter().any(|tpl| tpl.id == *del_tpl)
        {
            self.pending_delete_template_id = None;
        }

        let prev_selected_run = self.selected_run_id.clone();
        if let Some(ref sel_run) = self.selected_run_id
            && !self.filtered_runs().iter().any(|run| run.id == *sel_run)
        {
            self.selected_run_id = None;
        }
        if self.selected_run_id.is_none() {
            self.selected_run_id = self.filtered_runs().first().map(|run| run.id.clone());
        }
        if self.selected_run_id != prev_selected_run {
            self.checkpoint_retry_target_index = None;
        }

        if let Some(ref del_run) = self.pending_delete_run_id
            && !self.filtered_runs().iter().any(|run| run.id == *del_run)
        {
            self.pending_delete_run_id = None;
        }

        if let Some(retry_idx) = self.checkpoint_retry_target_index {
            let still_valid = self.selected_run().is_some_and(|run| {
                checkpoint_retry_targets(run)
                    .iter()
                    .any(|(idx, _)| *idx == retry_idx)
            });
            if !still_valid {
                self.checkpoint_retry_target_index = None;
            }
        }
    }
}

/// Returns `true` when `run` references `session_id` via current, attached, parent, target,
/// history, or step bindings. Matches `crates/core::workflow::workflow_run_references_session`.
pub fn workflow_run_references_session(run: &WorkflowRun, session_id: &str) -> bool {
    let sid = session_id.trim();
    if sid.is_empty() {
        return false;
    }
    if run.current_session_id.trim() == sid
        || run.waiting_target_session_id.trim() == sid
        || run.attached_session_id.trim() == sid
        || run.parent_session_id.trim() == sid
    {
        return true;
    }
    if run.session_ids.iter().any(|id| id.trim() == sid) {
        return true;
    }
    run.steps
        .iter()
        .any(|st| st.session_id.trim() == sid || st.spec.target_session_id.trim() == sid)
}

/// Returns `true` when `run` is actively executing an `agent_prompt` step on `session_id`,
/// locking manual prompt submission (while `WaitingCheckpoint`, `Paused`, and
/// `waiting_current_turn` leave manual chat unlocked).
pub fn is_run_locking_session(run: &WorkflowRun, session_id: &str) -> bool {
    let sid = session_id.trim();
    if sid.is_empty()
        || run.status != WorkflowRunStatus::Running
        || run.waiting_current_turn
        || !run.waiting_target_session_id.trim().is_empty()
        || run.current_session_id.trim() != sid
    {
        return false;
    }
    let Some(step_idx) = usize::try_from(run.current_step_index).ok() else {
        return false;
    };
    run.steps.get(step_idx).is_some_and(|step| {
        step.spec.kind == WorkflowStepKind::AgentPrompt
            && step.status == WorkflowStepStatus::Running
            && step.session_id.trim() == sid
    })
}

/// Lists valid `(step_index, label)` retry targets strictly preceding the current checkpoint
/// when `run` is in `WaitingCheckpoint`.
pub fn checkpoint_retry_targets(run: &WorkflowRun) -> Vec<(usize, String)> {
    if run.status != WorkflowRunStatus::WaitingCheckpoint {
        return Vec::new();
    }
    let Some(cp_idx) = usize::try_from(run.current_step_index).ok() else {
        return Vec::new();
    };
    let Some(cp_step) = run.steps.get(cp_idx) else {
        return Vec::new();
    };
    if cp_step.spec.kind != WorkflowStepKind::Checkpoint {
        return Vec::new();
    }
    run.steps[..cp_idx]
        .iter()
        .enumerate()
        .filter(|(_, step)| step.spec.kind == WorkflowStepKind::AgentPrompt)
        .map(|(idx, step)| (idx, step_display_title(&step.spec, idx)))
        .collect()
}

/// Formats a concise Vietnamese display label for a workflow step.
pub fn step_display_title(spec: &WorkflowStepSpec, index: usize) -> String {
    let step_num = index.saturating_add(1);
    let raw_title = spec.title.trim();
    let base = if !raw_title.is_empty() {
        raw_title.to_string()
    } else {
        match spec.kind {
            WorkflowStepKind::Checkpoint => "Chờ duyệt".to_string(),
            WorkflowStepKind::UpdateTaskStatus => "Cập nhật Task".to_string(),
            WorkflowStepKind::EvaluateResult => "Đánh giá kết quả".to_string(),
            WorkflowStepKind::RunScript => "Chạy script".to_string(),
            WorkflowStepKind::AgentPrompt => workflow_session_mode_label(
                spec.session_mode.unwrap_or(WorkflowSessionMode::Continue),
            )
            .to_string(),
        }
    };
    format!("Bước {step_num}: {base}")
}

/// Returns the localized Vietnamese label for a [`WorkflowRunStatus`].
pub fn workflow_run_status_label(status: WorkflowRunStatus) -> &'static str {
    match status {
        WorkflowRunStatus::Running => "Đang chạy",
        WorkflowRunStatus::WaitingCheckpoint => "Chờ duyệt",
        WorkflowRunStatus::Paused => "Tạm dừng",
        WorkflowRunStatus::Completed => "Hoàn tất",
        WorkflowRunStatus::Failed => "Lỗi",
        WorkflowRunStatus::Cancelled => "Đã hủy",
    }
}

/// Returns the localized Vietnamese label for a [`WorkflowStepStatus`].
pub fn workflow_step_status_label(status: WorkflowStepStatus) -> &'static str {
    match status {
        WorkflowStepStatus::Pending => "Chờ chạy",
        WorkflowStepStatus::Running => "Đang chạy",
        WorkflowStepStatus::Waiting => "Đang chờ",
        WorkflowStepStatus::Completed => "Hoàn tất",
        WorkflowStepStatus::Failed => "Lỗi",
        WorkflowStepStatus::Skipped => "Bỏ qua",
    }
}

/// Returns the localized Vietnamese label for a [`WorkflowStepStatus`] in the context of its run.
///
/// When the run is not actively running (`Failed`, `Cancelled`, `Completed`, or `Paused`),
/// a `Pending` step is not queued to execute and displays `"Chưa chạy"` instead of `"Chờ chạy"`.
pub fn workflow_step_status_label_for_run(
    status: WorkflowStepStatus,
    run_status: WorkflowRunStatus,
) -> &'static str {
    if status == WorkflowStepStatus::Pending
        && !matches!(
            run_status,
            WorkflowRunStatus::Running | WorkflowRunStatus::WaitingCheckpoint
        )
    {
        return "Chưa chạy";
    }
    workflow_step_status_label(status)
}

/// Returns the localized Vietnamese label for a [`WorkflowSessionMode`].
pub fn workflow_session_mode_label(mode: WorkflowSessionMode) -> &'static str {
    match mode {
        WorkflowSessionMode::Continue => "Tiếp tục phiên",
        WorkflowSessionMode::New => "Phiên mới",
        WorkflowSessionMode::NewSub => "Phiên con",
        WorkflowSessionMode::Existing => "Phiên chỉ định",
    }
}

/// Minimum number of project-filtered saved templates before showing the picker search box.
pub const WORKFLOW_ATTACH_SEARCH_MIN_TEMPLATES: usize = 5;

/// Built-in starter workflow preset matching Go's `WORKFLOW_STARTER_PRESETS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowStarterPreset {
    pub key: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub steps: Vec<WorkflowStepSpec>,
}

/// Returns the 2 built-in Go starter presets shown when no saved templates match the project.
pub fn workflow_starter_presets() -> Vec<WorkflowStarterPreset> {
    vec![
        WorkflowStarterPreset {
            key: "code-review-push",
            name: "Code → Review (new session) → Approval → Push & Review Task",
            description: "Implement the request, open a new session for independent review, pause for approval, then commit/push and move the Task to Review.",
            steps: vec![
                WorkflowStepSpec {
                    title: "Implement".to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    session_mode: Some(WorkflowSessionMode::Continue),
                    prompt: "Implement {{title}}:\n{{description}}\n\nRun relevant tests and summarize the main changes.".to_string(),
                    ..WorkflowStepSpec::default()
                },
                WorkflowStepSpec {
                    title: "Review in new session".to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    session_mode: Some(WorkflowSessionMode::New),
                    prompt: "Independently review the current git changes for {{title}}. Check for bugs, edge cases, and code quality.\n\nPrevious step summary:\n{{prev_output}}".to_string(),
                    ..WorkflowStepSpec::default()
                },
                WorkflowStepSpec {
                    title: "Wait for approval before push".to_string(),
                    kind: WorkflowStepKind::Checkpoint,
                    ..WorkflowStepSpec::default()
                },
                WorkflowStepSpec {
                    title: "Commit & Push".to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    session_mode: Some(WorkflowSessionMode::Continue),
                    prompt: "Address any review feedback (if applicable), re-run tests, commit, and push the current branch.".to_string(),
                    ..WorkflowStepSpec::default()
                },
                WorkflowStepSpec {
                    title: "Move Task to Review".to_string(),
                    kind: WorkflowStepKind::UpdateTaskStatus,
                    target_status: "review".to_string(),
                    ..WorkflowStepSpec::default()
                },
            ],
        },
        WorkflowStarterPreset {
            key: "plan-implement-test",
            name: "Plan → Implement → Test → Complete",
            description: "Draft an implementation plan first, approve the plan at the checkpoint, implement with full tests, and update the Task status.",
            steps: vec![
                WorkflowStepSpec {
                    title: "Plan".to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    session_mode: Some(WorkflowSessionMode::Continue),
                    prompt: "Analyze {{title}}:\n{{description}}\n\nProvide a concise step-by-step implementation plan listing files to modify and potential risks.".to_string(),
                    ..WorkflowStepSpec::default()
                },
                WorkflowStepSpec {
                    title: "Approve plan".to_string(),
                    kind: WorkflowStepKind::Checkpoint,
                    ..WorkflowStepSpec::default()
                },
                WorkflowStepSpec {
                    title: "Implement & Test".to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    session_mode: Some(WorkflowSessionMode::Continue),
                    prompt: "Implement according to the agreed plan and run all unit tests / build checks to verify.\n\nPlan:\n{{prev_output}}".to_string(),
                    ..WorkflowStepSpec::default()
                },
                WorkflowStepSpec {
                    title: "Move Task to Review".to_string(),
                    kind: WorkflowStepKind::UpdateTaskStatus,
                    target_status: "review".to_string(),
                    ..WorkflowStepSpec::default()
                },
            ],
        },
    ]
}

fn path_basename_lower(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase()
}

/// Filters workflow templates applicable to a project context, matching Go's
/// `filterWorkflowTemplatesForProject`:
/// - Global templates (`default_project_name` empty) are always included.
/// - Project-scoped templates are included ONLY when they match `project_name` (or basename of
///   `workspace_path`) case-insensitively, and are sorted ahead of global templates.
pub fn filter_workflow_templates_for_project(
    templates: &[WorkflowTemplate],
    project_name: Option<&str>,
    workspace_path: Option<&str>,
) -> Vec<WorkflowTemplate> {
    let target_project = project_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .or_else(|| {
            workspace_path
                .map(path_basename_lower)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default();

    let mut visible: Vec<WorkflowTemplate> = templates
        .iter()
        .filter(|tpl| {
            let scope = tpl.default_project_name.trim().to_lowercase();
            if scope.is_empty() {
                true
            } else {
                !target_project.is_empty() && scope == target_project
            }
        })
        .cloned()
        .collect();

    if !target_project.is_empty() {
        visible.sort_by_key(|tpl| {
            let scope = tpl.default_project_name.trim().to_lowercase();
            if scope == target_project { 0u8 } else { 1u8 }
        });
    }
    visible
}

/// Formats a single step into a compact label (without `Bước N:` prefix) for flow summaries.
pub fn format_single_workflow_step(step: &WorkflowStepSpec) -> String {
    let title = step.title.trim();
    if !title.is_empty() {
        return title.to_string();
    }
    match step.kind {
        WorkflowStepKind::Checkpoint => "Cần duyệt".to_string(),
        WorkflowStepKind::EvaluateResult => "Đánh giá kết quả".to_string(),
        WorkflowStepKind::RunScript => "Chạy script".to_string(),
        WorkflowStepKind::UpdateTaskStatus => {
            let st = step.target_status.trim();
            if st.is_empty() {
                "Cập nhật Task".to_string()
            } else {
                format!("Task → {st}")
            }
        }
        WorkflowStepKind::AgentPrompt => {
            match step.session_mode.unwrap_or(WorkflowSessionMode::Continue) {
                WorkflowSessionMode::New => "Phiên mới".to_string(),
                WorkflowSessionMode::NewSub => "Phiên con".to_string(),
                WorkflowSessionMode::Existing => "Phiên chỉ định".to_string(),
                WorkflowSessionMode::Continue => "Agent".to_string(),
            }
        }
    }
}

/// Formats a workflow's steps into a compact `A → B → C` summary string.
pub fn format_workflow_step_summary(steps: &[WorkflowStepSpec]) -> String {
    steps
        .iter()
        .map(format_single_workflow_step)
        .collect::<Vec<_>>()
        .join(" → ")
}

/// Filters templates by case-insensitive substring match over name, project name, and step summary.
pub fn filter_workflow_templates_by_query(
    templates: &[WorkflowTemplate],
    query: &str,
) -> Vec<WorkflowTemplate> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return templates.to_vec();
    }
    templates
        .iter()
        .filter(|tpl| {
            let hay = format!(
                "{} {} {}",
                tpl.name,
                tpl.default_project_name,
                format_workflow_step_summary(&tpl.steps)
            )
            .to_lowercase();
            hay.contains(&q)
        })
        .cloned()
        .collect()
}

/// Returns `(primary, secondary, is_incomplete)` preview text for an accordion step card header.
pub fn step_card_preview_texts(step: &WorkflowStepDraft) -> (String, Option<String>, bool) {
    let title = step.title.trim();
    match step.kind {
        WorkflowStepKind::Checkpoint => {
            let primary = if !title.is_empty() {
                title.to_string()
            } else {
                "Chờ duyệt (Checkpoint)".to_string()
            };
            (primary, None, false)
        }
        WorkflowStepKind::UpdateTaskStatus => {
            let primary = if !title.is_empty() {
                title.to_string()
            } else {
                let st = step.target_status.trim();
                if st.is_empty() {
                    "Cập nhật trạng thái Task".to_string()
                } else {
                    format!("Task → {st}")
                }
            };
            (primary, None, false)
        }
        WorkflowStepKind::EvaluateResult => {
            let primary = if !title.is_empty() {
                title.to_string()
            } else {
                "Đánh giá kết quả (Evaluate)".to_string()
            };
            (primary, None, false)
        }
        WorkflowStepKind::RunScript => {
            let cmd = step.script_command.trim();
            let id = step.script_id.trim();
            let missing = cmd.is_empty() && id.is_empty();
            let detail = if !cmd.is_empty() {
                Some(truncate_chars(cmd, 72))
            } else if !id.is_empty() {
                Some(format!("script: {id}"))
            } else {
                None
            };
            let primary = if !title.is_empty() {
                title.to_string()
            } else {
                "Chạy script".to_string()
            };
            (primary, detail, missing)
        }
        WorkflowStepKind::AgentPrompt => {
            let first_line = step
                .prompt
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(|l| truncate_chars(l, 72));
            let att_label = if !step.attachments.is_empty() {
                Some(format!("{} tệp đính kèm", step.attachments.len()))
            } else {
                None
            };
            let content_preview = first_line.or(att_label);
            let missing_content = step.prompt.trim().is_empty() && step.attachments.is_empty();
            let missing_target = step.session_mode == WorkflowSessionMode::Existing
                && step.target_session_id.trim().is_empty();
            let incomplete = missing_content || missing_target;

            if !title.is_empty() {
                (title.to_string(), content_preview, incomplete)
            } else if let Some(preview) = content_preview {
                (preview, None, incomplete)
            } else {
                ("Chưa nhập prompt...".to_string(), None, true)
            }
        }
    }
}

fn add_step_to_list_with_mode(
    steps: &mut Vec<WorkflowStepDraft>,
    active_index: &mut usize,
    kind: WorkflowStepKind,
    session_mode: WorkflowSessionMode,
) {
    let new_step = match kind {
        WorkflowStepKind::Checkpoint => WorkflowStepDraft::checkpoint(),
        WorkflowStepKind::AgentPrompt => WorkflowStepDraft::agent_prompt(session_mode),
        WorkflowStepKind::UpdateTaskStatus => WorkflowStepDraft {
            kind: WorkflowStepKind::UpdateTaskStatus,
            target_status: "review".to_string(),
            ..WorkflowStepDraft::default()
        },
        WorkflowStepKind::EvaluateResult => WorkflowStepDraft {
            kind: WorkflowStepKind::EvaluateResult,
            ..WorkflowStepDraft::default()
        },
        WorkflowStepKind::RunScript => WorkflowStepDraft {
            kind: WorkflowStepKind::RunScript,
            ..WorkflowStepDraft::default()
        },
    };
    steps.push(new_step);
    *active_index = steps.len().saturating_sub(1);
}

fn remove_step_from_list(
    steps: &mut Vec<WorkflowStepDraft>,
    active_index: &mut usize,
    index: usize,
) -> bool {
    remove_step_from_list_with_min(steps, active_index, index, 1)
}

pub(crate) fn remove_step_from_list_with_min(
    steps: &mut Vec<WorkflowStepDraft>,
    active_index: &mut usize,
    index: usize,
    min_len: usize,
) -> bool {
    if steps.len() <= min_len || index >= steps.len() {
        return false;
    }
    steps.remove(index);
    if steps.is_empty() {
        *active_index = 0;
    } else if *active_index >= steps.len() {
        *active_index = steps.len().saturating_sub(1);
    } else if *active_index > index {
        *active_index = active_index.saturating_sub(1);
    }
    true
}

pub(crate) fn move_step_in_list(
    steps: &mut [WorkflowStepDraft],
    active_index: &mut usize,
    from: usize,
    to: usize,
) -> bool {
    if from == to || from >= steps.len() || to >= steps.len() {
        return false;
    }
    steps.swap(from, to);
    if *active_index == from {
        *active_index = to;
    } else if *active_index == to {
        *active_index = from;
    }
    true
}

pub(crate) fn insert_variable_in_step_list(
    steps: &mut [WorkflowStepDraft],
    step_index: usize,
    token: &str,
) -> bool {
    let Some(step) = steps.get_mut(step_index) else {
        return false;
    };
    step.insert_variable(token)
}

pub(crate) fn set_step_mode_in_list(
    steps: &mut [WorkflowStepDraft],
    index: usize,
    mode: WorkflowSessionMode,
) -> bool {
    let Some(step) = steps.get_mut(index) else {
        return false;
    };
    if step.kind != WorkflowStepKind::AgentPrompt {
        return false;
    }
    step.session_mode = mode;
    true
}

pub(crate) fn set_target_session_in_list(
    steps: &mut [WorkflowStepDraft],
    index: usize,
    session_id: &str,
) -> bool {
    let clean = session_id.trim();
    let Some(step) = steps.get_mut(index) else {
        return false;
    };
    if step.kind != WorkflowStepKind::AgentPrompt {
        return false;
    }
    step.target_session_id = clean.to_string();
    if clean.is_empty() {
        if step.session_mode == WorkflowSessionMode::Existing {
            step.session_mode = WorkflowSessionMode::Continue;
        }
    } else {
        step.session_mode = WorkflowSessionMode::Existing;
    }
    true
}

fn is_run_editable_status(status: WorkflowRunStatus) -> bool {
    matches!(
        status,
        WorkflowRunStatus::Running
            | WorkflowRunStatus::WaitingCheckpoint
            | WorkflowRunStatus::Paused
            | WorkflowRunStatus::Failed
    )
}

fn normalize_workspace_path_for_compare(path: &str) -> &str {
    let trimmed = path.trim();
    if !trimmed.is_empty() && trimmed.chars().all(|c| c == '/') {
        "/"
    } else {
        trimmed.trim_end_matches('/')
    }
}

/// Returns the first non-empty trimmed line of `text`, truncated to `max_chars`.
fn first_non_empty_line(text: &str, max_chars: usize) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| truncate_chars(line, max_chars))
        .unwrap_or_default()
}

fn step_drafts_use_template_variables(steps: &[WorkflowStepDraft]) -> bool {
    steps.iter().any(|step| {
        step.kind == WorkflowStepKind::AgentPrompt
            && (step.prompt.contains("{{title}}") || step.prompt.contains("{{description}}"))
    })
}

/// Forces the first `agent_prompt` step of a run into `mode`, except when it already targets an
/// existing session or is a `NewSub` step that a `New` request must not downgrade.
fn force_first_step_session_mode(
    specs: &mut [WorkflowStepSpec],
    mode: Option<WorkflowSessionMode>,
) {
    let Some(mode) = mode else {
        return;
    };
    let Some(first) = specs.first_mut() else {
        return;
    };
    if first.kind != WorkflowStepKind::AgentPrompt
        || first.session_mode == Some(WorkflowSessionMode::Existing)
        || (first.session_mode == Some(WorkflowSessionMode::NewSub)
            && mode == WorkflowSessionMode::New)
    {
        return;
    }
    first.session_mode = Some(mode);
}

fn toggle_hashset_key(set: &mut HashSet<String>, key: &str) {
    if !set.remove(key) {
        set.insert(key.to_string());
    }
}

fn named_workspace(project_name: &str, workspace_path: &str) -> Option<(String, String)> {
    let ws = workspace_path.trim();
    if ws.is_empty() {
        return None;
    }
    let proj = project_name.trim();
    let display = if proj.is_empty() {
        project_name_from_path(ws)
    } else {
        proj.to_string()
    };
    Some((display, ws.to_string()))
}

fn resolve_launcher_workspace(
    snapshot: &WorkspaceSnapshot,
    preferred_project: Option<&str>,
) -> Option<(String, String)> {
    if let Some(proj_raw) = preferred_project {
        let key = normalize_project_key(proj_raw);
        if !key.is_empty() {
            if let Some(found) = snapshot
                .projects
                .iter()
                .filter(|project| normalize_project_key(&project.name) == key)
                .find_map(|project| named_workspace(&project.name, &project.path))
            {
                return Some(found);
            }
            if let Some(found) = snapshot
                .sessions
                .iter()
                .filter(|session| normalize_project_key(&session.project_name) == key)
                .find_map(|session| named_workspace(&session.project_name, &session.workspace_path))
            {
                return Some(found);
            }
        }
    }

    snapshot
        .projects
        .iter()
        .find_map(|project| named_workspace(&project.name, &project.path))
        .or_else(|| {
            snapshot
                .sessions
                .iter()
                .find_map(|session| named_workspace(&session.project_name, &session.workspace_path))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::NewSessionDraft;
    use agent_desk_core::models::{Project, Session};
    use agent_desk_core::workflow::{WorkflowStepRun, WorkflowTemplate};

    const BASE_TS: i64 = 1_700_000_000_000;

    fn make_step_run(
        id: &str,
        title: &str,
        kind: WorkflowStepKind,
        status: WorkflowStepStatus,
    ) -> WorkflowStepRun {
        WorkflowStepRun {
            spec: WorkflowStepSpec {
                id: id.into(),
                title: title.into(),
                kind,
                prompt: if kind == WorkflowStepKind::AgentPrompt {
                    format!("Do {title}")
                } else {
                    String::new()
                },
                session_mode: (kind == WorkflowStepKind::AgentPrompt)
                    .then_some(WorkflowSessionMode::Continue),
                ..Default::default()
            },
            status,
            ..Default::default()
        }
    }

    fn attach_target<'a>(
        first_step_session_mode: Option<WorkflowSessionMode>,
    ) -> AttachRunTarget<'a> {
        AttachRunTarget {
            workspace_path: "/tmp/proj-a",
            project_name: "proj-a",
            node_id: "node-1",
            attach_session_id: "sess-attach",
            parent_session_id: "",
            group_id: "",
            session_title: "Login bug",
            default_agent: Some(AgentType::Antigravity),
            first_step_session_mode,
        }
    }

    fn make_attach_template(id: &str, name: &str, prompts: &[(&str, &str)]) -> WorkflowTemplate {
        WorkflowTemplate {
            id: id.into(),
            name: name.into(),
            steps: prompts
                .iter()
                .enumerate()
                .map(|(idx, (title, prompt))| WorkflowStepSpec {
                    id: format!("wfs-{idx}"),
                    title: (*title).into(),
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: (*prompt).into(),
                    session_mode: Some(WorkflowSessionMode::Continue),
                    ..Default::default()
                })
                .collect(),
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        }
    }

    #[test]
    fn workflow_ui_state_counts_active_filters_runs_and_lists_checkpoint_retry_targets() {
        let mut ui = WorkflowUiState::default();

        let tpl_older = WorkflowTemplate {
            id: "wft-old".into(),
            name: "Older".into(),
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS + 100,
            ..Default::default()
        };
        let tpl_newer = WorkflowTemplate {
            id: "wft-new".into(),
            name: "Newer".into(),
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS + 500,
            ..Default::default()
        };

        let run_cp = WorkflowRun {
            id: "wfr-cp".into(),
            name: "Checkpoint Run".into(),
            status: WorkflowRunStatus::WaitingCheckpoint,
            current_step_index: 3,
            current_session_id: "s-main".into(),
            session_ids: vec!["s-main".into()],
            steps: vec![
                make_step_run(
                    "wfs-0",
                    "Plan",
                    WorkflowStepKind::AgentPrompt,
                    WorkflowStepStatus::Completed,
                ),
                make_step_run(
                    "wfs-1",
                    "Legacy Status",
                    WorkflowStepKind::UpdateTaskStatus,
                    WorkflowStepStatus::Skipped,
                ),
                make_step_run(
                    "wfs-2",
                    "Implement",
                    WorkflowStepKind::AgentPrompt,
                    WorkflowStepStatus::Completed,
                ),
                make_step_run(
                    "wfs-3",
                    "Approve",
                    WorkflowStepKind::Checkpoint,
                    WorkflowStepStatus::Waiting,
                ),
                make_step_run(
                    "wfs-4",
                    "Push",
                    WorkflowStepKind::AgentPrompt,
                    WorkflowStepStatus::Pending,
                ),
            ],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS + 300,
            ..Default::default()
        };

        let run_paused = WorkflowRun {
            id: "wfr-paused".into(),
            name: "Paused Run".into(),
            status: WorkflowRunStatus::Paused,
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS + 400,
            ..Default::default()
        };

        let run_done = WorkflowRun {
            id: "wfr-done".into(),
            name: "Done Run".into(),
            status: WorkflowRunStatus::Completed,
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS + 900,
            finished_at_ms: Some(BASE_TS + 900),
            ..Default::default()
        };

        ui.replace_workflows(
            vec![tpl_older, tpl_newer],
            vec![run_done.clone(), run_cp.clone(), run_paused.clone()],
        );

        assert_eq!(ui.templates[0].id, "wft-new");
        assert_eq!(ui.selected_template_id.as_deref(), Some("wft-new"));
        assert_eq!(ui.active_runs_count(), 2);

        // Active filter shows only active runs sorted active-first, updated_at_ms DESC.
        let active_ids: Vec<&str> = ui
            .filtered_runs()
            .into_iter()
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(active_ids, vec!["wfr-paused", "wfr-cp"]);
        assert_eq!(ui.selected_run_id.as_deref(), Some("wfr-paused"));

        // All filter includes terminal runs after active ones.
        ui.set_filter(WorkflowRunFilter::All);
        let all_ids: Vec<&str> = ui
            .filtered_runs()
            .into_iter()
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(all_ids, vec!["wfr-paused", "wfr-cp", "wfr-done"]);

        // Checkpoint retry targets include only agent_prompt steps strictly before current checkpoint.
        let targets = checkpoint_retry_targets(&run_cp);
        assert_eq!(
            targets,
            vec![
                (0, "Bước 1: Plan".to_string()),
                (2, "Bước 3: Implement".to_string()),
            ]
        );
        // Non-checkpoint runs return no checkpoint retry targets.
        assert!(checkpoint_retry_targets(&run_paused).is_empty());
        assert!(checkpoint_retry_targets(&run_done).is_empty());

        // Rendered / output step toggles work symmetrically.
        ui.toggle_rendered_step("wfr-cp:wfs-0");
        assert!(ui.expanded_rendered_steps.contains("wfr-cp:wfs-0"));
        ui.toggle_rendered_step("wfr-cp:wfs-0");
        assert!(!ui.expanded_rendered_steps.contains("wfr-cp:wfs-0"));
        ui.toggle_output_step("wfr-cp:wfs-2");
        assert!(ui.expanded_output_steps.contains("wfr-cp:wfs-2"));
        ui.toggle_output_step("wfr-cp:wfs-2");
        assert!(!ui.expanded_output_steps.contains("wfr-cp:wfs-2"));

        ui.set_tab(WorkflowTab::Templates);
        assert_eq!(ui.tab, WorkflowTab::Templates);
        ui.select_template(Some("wft-old".into()));
        assert_eq!(
            ui.selected_template().map(|t| t.id.as_str()),
            Some("wft-old")
        );
        ui.select_run(Some("wfr-cp".into()));
        assert_eq!(ui.selected_run().map(|r| r.id.as_str()), Some("wfr-cp"));

        assert!(!ui.offline_unavailable);
        ui.set_offline_unavailable(true);
        assert!(ui.offline_unavailable);
        assert_eq!(ui.checkpoint_retry_mode, WorkflowRetrySessionMode::Reuse);
        assert!(!ui.cancel_stop_active_session);
        assert!(!ui.action_pending);
        assert!(ui.template_editor.steps.len() == 1);

        assert_eq!(
            workflow_run_status_label(WorkflowRunStatus::WaitingCheckpoint),
            "Chờ duyệt"
        );
        assert_eq!(
            workflow_run_status_label(WorkflowRunStatus::Running),
            "Đang chạy"
        );
        assert_eq!(
            workflow_run_status_label(WorkflowRunStatus::Paused),
            "Tạm dừng"
        );
        assert_eq!(
            workflow_run_status_label(WorkflowRunStatus::Completed),
            "Hoàn tất"
        );
        assert_eq!(workflow_run_status_label(WorkflowRunStatus::Failed), "Lỗi");
        assert_eq!(
            workflow_run_status_label(WorkflowRunStatus::Cancelled),
            "Đã hủy"
        );

        assert_eq!(
            workflow_step_status_label(WorkflowStepStatus::Pending),
            "Chờ chạy"
        );
        assert_eq!(
            workflow_step_status_label(WorkflowStepStatus::Running),
            "Đang chạy"
        );
        assert_eq!(
            workflow_step_status_label(WorkflowStepStatus::Waiting),
            "Đang chờ"
        );
        assert_eq!(
            workflow_step_status_label(WorkflowStepStatus::Completed),
            "Hoàn tất"
        );
        assert_eq!(
            workflow_step_status_label(WorkflowStepStatus::Failed),
            "Lỗi"
        );
        assert_eq!(
            workflow_step_status_label(WorkflowStepStatus::Skipped),
            "Bỏ qua"
        );
    }

    #[test]
    fn workflow_step_status_label_for_run_shows_not_run_for_pending_in_non_running_runs() {
        for status in [
            WorkflowRunStatus::Running,
            WorkflowRunStatus::WaitingCheckpoint,
        ] {
            assert_eq!(
                workflow_step_status_label_for_run(WorkflowStepStatus::Pending, status),
                "Chờ chạy"
            );
        }

        for status in [
            WorkflowRunStatus::Failed,
            WorkflowRunStatus::Cancelled,
            WorkflowRunStatus::Completed,
            WorkflowRunStatus::Paused,
        ] {
            assert_eq!(
                workflow_step_status_label_for_run(WorkflowStepStatus::Pending, status),
                "Chưa chạy"
            );
            assert_eq!(
                workflow_step_status_label_for_run(WorkflowStepStatus::Failed, status),
                "Lỗi"
            );
            assert_eq!(
                workflow_step_status_label_for_run(WorkflowStepStatus::Completed, status),
                "Hoàn tất"
            );
            assert_eq!(
                workflow_step_status_label_for_run(WorkflowStepStatus::Skipped, status),
                "Bỏ qua"
            );
        }
    }

    #[test]
    fn template_editor_draft_supports_step_reordering_variable_chips_and_validation() {
        assert_eq!(WORKFLOW_TEMPLATE_VARIABLES.len(), 4);
        assert!(WORKFLOW_TEMPLATE_VARIABLES.contains(&"{{checkpoint_note}}"));

        let mut draft = WorkflowTemplateEditorDraft::new_blank();
        assert_eq!(draft.steps.len(), 1);
        assert!(
            !draft.remove_step(0),
            "cannot remove the sole remaining step"
        );

        draft.name = "  Code & Review  ".into();
        draft.description = "  Implement then review  ".into();
        draft.default_project_name = "agent-desk".into();
        draft.auto_approve = true;

        draft.steps[0].title = "Implement".into();
        draft.steps[0].prompt = "Build".into();
        assert!(draft.insert_variable(0, "{{title}}"));
        assert_eq!(draft.steps[0].prompt, "Build {{title}}");

        draft.add_step(WorkflowStepKind::Checkpoint);
        assert_eq!(draft.steps.len(), 2);
        assert_eq!(draft.active_step_index, 1);
        assert!(!draft.insert_variable(1, "{{title}}"));

        draft.add_step(WorkflowStepKind::AgentPrompt);
        assert_eq!(draft.steps.len(), 3);
        draft.steps[2].title = "Review".into();
        draft.steps[2].session_mode = WorkflowSessionMode::NewSub;
        draft.steps[2].prompt = "Review:\n".into();
        assert!(draft.insert_variable(2, "{{prev_output}}"));
        assert_eq!(draft.steps[2].prompt, "Review:\n{{prev_output}}");

        // Move step 2 up ahead of checkpoint (becomes index 1), then test move_step_down and back.
        assert!(draft.move_step_up(2));
        assert_eq!(draft.steps[1].title, "Review");
        assert_eq!(draft.active_step_index, 1);
        assert!(draft.move_step_down(1));
        assert_eq!(draft.steps[2].title, "Review");
        assert!(draft.move_step_up(2));
        assert_eq!(draft.steps[1].title, "Review");

        let input = draft
            .build_template_input()
            .expect("valid template draft builds TemplateInput");
        assert_eq!(input.name, "Code & Review");
        assert_eq!(input.description, "Implement then review");
        assert_eq!(input.default_project_name, "agent-desk");
        assert!(input.auto_approve);
        assert_eq!(input.steps.len(), 3);
        assert_eq!(
            input.steps[1].session_mode,
            Some(WorkflowSessionMode::NewSub)
        );
        assert_eq!(input.steps[2].kind, WorkflowStepKind::Checkpoint);

        // Blank template name fails validation.
        draft.name = "   ".into();
        assert!(draft.build_template_input().is_err());

        // Existing session mode loaded from corrupt/legacy template is sanitized to Continue.
        let tpl = WorkflowTemplate {
            id: "wft-1".into(),
            name: "Legacy".into(),
            steps: vec![WorkflowStepSpec {
                id: "s-0".into(),
                kind: WorkflowStepKind::AgentPrompt,
                prompt: "Hi".into(),
                session_mode: Some(WorkflowSessionMode::Existing),
                target_session_id: "sid-old".into(),
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        };
        let loaded = WorkflowTemplateEditorDraft::from_template(&tpl);
        assert_eq!(loaded.steps[0].session_mode, WorkflowSessionMode::Continue);
        assert!(loaded.steps[0].target_session_id.is_empty());
    }

    #[test]
    fn run_launcher_draft_resolves_workspace_attach_session_and_custom_steps() {
        let tpl = WorkflowTemplate {
            id: "wft-vars".into(),
            name: "Templated".into(),
            default_project_name: "proj-b".into(),
            auto_approve: true,
            steps: vec![WorkflowStepSpec {
                id: "s-0".into(),
                kind: WorkflowStepKind::AgentPrompt,
                prompt: "Implement {{title}}:\n{{description}}".into(),
                session_mode: Some(WorkflowSessionMode::Continue),
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        };

        let snapshot = WorkspaceSnapshot {
            projects: vec![
                Project {
                    id: "p-a".into(),
                    name: "proj-a".into(),
                    path: "/tmp/proj-a".into(),
                    ..Default::default()
                },
                Project {
                    id: "p-b".into(),
                    name: "proj-b".into(),
                    path: "/tmp/proj-b".into(),
                    ..Default::default()
                },
            ],
            sessions: vec![Session {
                id: "sess-attach".into(),
                project_name: "proj-a".into(),
                workspace_path: "/tmp/proj-a".into(),
                ..Default::default()
            }],
            ..Default::default()
        };

        let templates = vec![tpl];
        let mut draft = WorkflowRunLauncherDraft::from_context(
            &templates,
            &snapshot,
            Some("wft-vars"),
            Some("sess-attach"),
            None,
        );
        assert_eq!(draft.workspace_path, "/tmp/proj-a");
        assert_eq!(draft.attach_session_id.as_deref(), Some("sess-attach"));
        assert!(draft.auto_approve);
        assert!(draft.uses_template_variables(&templates));

        draft.input_title = "Auth fix".into();
        draft.input_description = "Handle expired tokens".into();
        let template_run = draft
            .build_start_run_input(&templates)
            .expect("template run input valid");
        assert_eq!(template_run.template_id, "wft-vars");
        assert!(template_run.steps.is_empty());
        assert_eq!(template_run.attach_session_id, "sess-attach");
        assert_eq!(template_run.workspace_path, "/tmp/proj-a");

        // Switch to Custom mode and build/reorder custom steps.
        draft.select_template(None);
        assert_eq!(draft.mode, WorkflowRunLauncherMode::Custom);
        assert!(!draft.uses_template_variables(&templates));
        draft.select_workspace("proj-b", "/tmp/proj-b");
        assert_eq!(draft.project_name, "proj-b");
        assert_eq!(draft.workspace_path, "/tmp/proj-b");

        draft.custom_steps[0].prompt = "Run cargo test".into();
        assert!(!draft.uses_template_variables(&templates));
        draft.insert_custom_variable(0, "{{title}}");
        assert!(draft.uses_template_variables(&templates));

        draft.add_custom_step(WorkflowStepKind::Checkpoint);
        assert_eq!(draft.custom_steps.len(), 2);
        assert!(draft.move_custom_step_up(1));
        assert_eq!(draft.custom_steps[0].kind, WorkflowStepKind::Checkpoint);
        assert!(draft.move_custom_step_down(0));
        assert_eq!(draft.custom_steps[1].kind, WorkflowStepKind::Checkpoint);
        assert!(draft.remove_custom_step(1));
        assert_eq!(draft.custom_steps.len(), 1);

        let custom_run = draft
            .build_start_run_input(&templates)
            .expect("custom run input valid");
        assert!(custom_run.template_id.is_empty());
        assert_eq!(custom_run.steps.len(), 1);
    }

    #[test]
    fn workflow_template_editor_draft_validates_and_builds_template_input_with_variable_insertion()
    {
        use agent_desk_core::models::{AgentType, PromptAttachment};

        let mut draft = WorkflowTemplateEditorDraft::new_blank();
        assert!(draft.build_template_input().is_err());

        draft.name = "Review Flow".into();
        draft.steps[0].title = "Analyze".into();
        draft.steps[0].prompt = "Check".into();
        assert!(draft.insert_variable(0, "{{title}}"));
        assert!(draft.insert_variable(0, "{{description}}"));
        assert_eq!(draft.steps[0].prompt, "Check {{title}} {{description}}");

        draft.add_step(WorkflowStepKind::Checkpoint);
        draft.add_step(WorkflowStepKind::AgentPrompt);
        draft.steps[2].prompt = "Apply".into();
        assert!(draft.insert_variable(2, "{{checkpoint_note}}"));

        let built = draft.build_template_input().expect("valid template input");
        assert_eq!(built.steps.len(), 3);
        assert!(built.steps[0].prompt.contains("{{title}}"));
        assert!(built.steps[2].prompt.contains("{{checkpoint_note}}"));

        // Preserves attachments, subagent_id, agent_type, and default_agent across round-trip.
        let legacy_tpl = WorkflowTemplate {
            id: "wft-legacy".into(),
            name: "Legacy With Attachments".into(),
            default_agent: Some(AgentType::Antigravity),
            steps: vec![WorkflowStepSpec {
                id: "wfs-att".into(),
                title: "Inspect".into(),
                kind: WorkflowStepKind::AgentPrompt,
                prompt: "Inspect files".into(),
                attachments: vec![PromptAttachment {
                    id: "att-1".into(),
                    kind: "workspace".into(),
                    name: "spec.md".into(),
                    rel_path: "docs/spec.md".into(),
                    mime_type: "text/markdown".into(),
                    size_bytes: 120,
                    is_image: false,
                }],
                session_mode: Some(WorkflowSessionMode::NewSub),
                subagent_id: "sub-role-1".into(),
                agent_type: Some(AgentType::Antigravity),
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        };

        let round_trip_draft = WorkflowTemplateEditorDraft::from_template(&legacy_tpl);
        let round_trip_input = round_trip_draft
            .build_template_input()
            .expect("round-trip input valid");
        assert_eq!(round_trip_input.default_agent, Some(AgentType::Antigravity));
        assert_eq!(round_trip_input.steps[0].attachments.len(), 1);
        // Workspace attachments carry no upload id; rel_path is the identity.
        assert_eq!(round_trip_input.steps[0].attachments[0].kind, "workspace");
        assert_eq!(
            round_trip_input.steps[0].attachments[0].rel_path,
            "docs/spec.md"
        );
        assert_eq!(round_trip_input.steps[0].subagent_id, "sub-role-1");
        assert_eq!(
            round_trip_input.steps[0].agent_type,
            Some(AgentType::Antigravity)
        );
    }

    #[test]
    fn workflow_run_launcher_draft_selects_workspace_and_attach_session_cleanly() {
        let tpl = WorkflowTemplate {
            id: "wft-first".into(),
            name: "First Template".into(),
            default_project_name: "proj-b".into(),
            auto_approve: false,
            steps: vec![WorkflowStepSpec {
                id: "s-0".into(),
                kind: WorkflowStepKind::AgentPrompt,
                prompt: "Do {{title}}".into(),
                session_mode: Some(WorkflowSessionMode::Continue),
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        };
        let snapshot = WorkspaceSnapshot {
            projects: vec![
                Project {
                    id: "p-a".into(),
                    name: "proj-a".into(),
                    path: "/tmp/proj-a".into(),
                    ..Default::default()
                },
                Project {
                    id: "p-b".into(),
                    name: "proj-b".into(),
                    path: "/tmp/proj-b".into(),
                    ..Default::default()
                },
            ],
            sessions: vec![Session {
                id: "sess-1".into(),
                project_name: "proj-a".into(),
                workspace_path: "/tmp/proj-a".into(),
                ..Default::default()
            }],
            ..Default::default()
        };

        // When template_id is omitted and selected_project is None, falls back to auto-selected
        // templates.first().default_project_name ("proj-b").
        let auto_draft = WorkflowRunLauncherDraft::from_context(
            std::slice::from_ref(&tpl),
            &snapshot,
            None,
            None,
            None,
        );
        assert_eq!(auto_draft.template_id.as_deref(), Some("wft-first"));
        assert_eq!(auto_draft.project_name, "proj-b");
        assert_eq!(auto_draft.workspace_path, "/tmp/proj-b");

        // When template_id is omitted and selected_project is Some, selected_project takes priority.
        let proj_draft =
            WorkflowRunLauncherDraft::from_context(&[tpl], &snapshot, None, None, Some("proj-a"));
        assert_eq!(proj_draft.project_name, "proj-a");
        assert_eq!(proj_draft.workspace_path, "/tmp/proj-a");

        // Attaching session aligns workspace and detaching preserves chosen workspace cleanly.
        let mut attach_draft = proj_draft;
        attach_draft.set_attach_session(Some(&snapshot.sessions[0]));
        assert_eq!(attach_draft.attach_session_id.as_deref(), Some("sess-1"));
        assert_eq!(attach_draft.workspace_path, "/tmp/proj-a");
        attach_draft.set_attach_session(None);
        assert_eq!(attach_draft.attach_session_id, None);
    }

    #[test]
    fn workflow_ui_state_set_filter_and_open_reconcile_selection_and_clear_pending_delete() {
        let mut ui = WorkflowUiState::default();
        let active_run = WorkflowRun {
            id: "wfr-active".into(),
            name: "Active".into(),
            status: WorkflowRunStatus::Running,
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS + 100,
            ..Default::default()
        };
        let done_run = WorkflowRun {
            id: "wfr-done".into(),
            name: "Done".into(),
            status: WorkflowRunStatus::Completed,
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS + 200,
            finished_at_ms: Some(BASE_TS + 200),
            ..Default::default()
        };
        ui.replace_workflows(Vec::new(), vec![done_run, active_run]);

        ui.set_filter(WorkflowRunFilter::All);
        ui.select_run(Some("wfr-done".into()));
        ui.pending_delete_run_id = Some("wfr-done".into());
        assert_eq!(ui.selected_run_id.as_deref(), Some("wfr-done"));

        // Switching back to Active hides terminal run so selection must reconcile to active run.
        ui.set_filter(WorkflowRunFilter::Active);
        assert_eq!(ui.selected_run_id.as_deref(), Some("wfr-active"));
        assert_eq!(ui.pending_delete_run_id, None);

        // open() also clears stale pending delete confirmation.
        ui.pending_delete_run_id = Some("wfr-active".into());
        ui.open(WorkflowTab::Runs, None);
        assert_eq!(ui.pending_delete_run_id, None);
    }

    #[test]
    fn attach_draft_from_template_picks_combine_mode_and_drops_run_specific_fields() {
        let mut vars_tpl = make_attach_template("wft-vars", "Templated", &[]);
        vars_tpl.steps = vec![WorkflowStepSpec {
            id: "wfs-vars".into(),
            title: "Implement".into(),
            kind: WorkflowStepKind::AgentPrompt,
            prompt: "Implement {{title}}:\n{{description}}".into(),
            session_mode: Some(WorkflowSessionMode::Continue),
            target_session_id: "sess-from-another-run".into(),
            subagent_id: "sub-role".into(),
            ..Default::default()
        }];

        let draft = WorkflowAttachDraft::from_template(&vars_tpl);
        assert_eq!(draft.source, WorkflowAttachSource::Template);
        assert_eq!(draft.template_id.as_deref(), Some("wft-vars"));
        assert_eq!(draft.template_name.as_deref(), Some("Templated"));
        assert_eq!(draft.combine_mode, WorkflowAttachCombineMode::TemplateVars);
        assert!(draft.uses_template_variables());
        assert_eq!(draft.title_label(), "Templated");
        assert_eq!(draft.steps.len(), 1);
        assert!(draft.steps[0].id.is_empty());
        assert!(draft.steps[0].target_session_id.is_empty());
        assert_eq!(draft.steps[0].subagent_id, "sub-role");

        let plain_tpl =
            make_attach_template("wft-plain", "Plain", &[("Review", "Review the diff")]);
        let plain = WorkflowAttachDraft::from_template(&plain_tpl);
        assert_eq!(plain.combine_mode, WorkflowAttachCombineMode::Append);
        assert!(!plain.uses_template_variables());

        let mut custom = WorkflowAttachDraft::from_custom();
        assert_eq!(custom.source, WorkflowAttachSource::Custom);
        assert_eq!(custom.template_id, None);
        assert_eq!(custom.template_name, None);
        assert_eq!(custom.combine_mode, WorkflowAttachCombineMode::Append);
        assert_eq!(custom.steps.len(), 1);
        assert_eq!(custom.steps[0].kind, WorkflowStepKind::AgentPrompt);
        assert_eq!(custom.steps[0].session_mode, WorkflowSessionMode::Continue);
        assert_eq!(custom.title_label(), "Chuỗi tuỳ chỉnh");
        assert!(custom.add_step(WorkflowStepKind::Checkpoint));
        assert_eq!(custom.steps.len(), 2);
        assert_eq!(custom.active_step_index, 1);
        assert!(custom.move_step_up(1));
        assert_eq!(custom.steps[0].kind, WorkflowStepKind::Checkpoint);
        assert_eq!(custom.active_step_index, 0);
        assert!(custom.move_step_down(0));
        assert_eq!(custom.steps[1].kind, WorkflowStepKind::Checkpoint);
        assert!(custom.remove_step(1));
        assert_eq!(custom.steps.len(), 1);
        assert!(custom.insert_variable(0, "{{title}}"));
        assert_eq!(custom.steps[0].prompt, "{{title}}");
        assert!(
            !custom.remove_step(0),
            "cannot remove the sole remaining step"
        );
    }

    #[test]
    fn attach_draft_append_prepends_prompt_step_and_truncates_run_name() {
        let tpl = make_attach_template(
            "wft-review",
            "Review",
            &[
                ("Review", "Review the change"),
                ("Report", "Report findings"),
            ],
        );
        let draft = WorkflowAttachDraft::from_template(&tpl);
        let prompt = "Fix login bug\nmore";
        let target = attach_target(None);

        assert_eq!(
            draft.preview_steps(prompt, false),
            vec![
                "Yêu cầu của bạn".to_string(),
                "Bước 1: Review".to_string(),
                "Bước 2: Report".to_string(),
            ]
        );

        let input = draft
            .build_start_run_input(prompt, &target, &[])
            .expect("append attach input valid");
        assert_eq!(input.steps.len(), 3);
        assert_eq!(input.steps[0].prompt, prompt);
        assert_eq!(input.steps[0].title, "Fix login bug");
        assert_eq!(input.input_title, "Fix login bug");
        assert_eq!(input.input_description, prompt);
        assert_eq!(input.name, "Review · Fix login bug");
        assert_eq!(input.template_id, "wft-review");
        assert_eq!(input.workspace_path, "/tmp/proj-a");
        assert_eq!(input.project_name, "proj-a");
        assert_eq!(input.node_id, "node-1");
        assert_eq!(input.attach_session_id, "sess-attach");
        assert_eq!(input.session_title, "Login bug");
        assert_eq!(input.default_agent, Some(AgentType::Antigravity));
        assert_eq!(input.auto_approve, None);
        assert!(input.task_id.is_empty());
        assert_eq!(
            input.steps[0].session_mode,
            Some(WorkflowSessionMode::Continue)
        );
        assert_eq!(input.steps[1].title, "Review");
        assert_eq!(input.steps[2].title, "Report");

        // The run name is capped at 80 chars, and `input_title` at 80 chars of the first line.
        let long_name = "T".repeat(40);
        let long_tpl =
            make_attach_template("wft-long", &long_name, &[("Review", "Review the change")]);
        let long_prompt = format!("{}\nsecond line", "L".repeat(100));
        let long_input = WorkflowAttachDraft::from_template(&long_tpl)
            .build_start_run_input(&long_prompt, &target, &[])
            .expect("long attach input valid");
        assert_eq!(long_input.name.chars().count(), 80);
        assert!(long_input.name.starts_with(&long_name));
        assert_eq!(long_input.input_title.chars().count(), 80);
        assert!(long_input.input_title.chars().all(|c| c == 'L'));
    }

    #[test]
    fn attach_draft_template_vars_keeps_steps_and_uses_prompt_as_input_vars() {
        let tpl = make_attach_template(
            "wft-vars",
            "Templated",
            &[
                ("Implement", "Implement {{title}}:\n{{description}}"),
                ("Review", "Review the diff"),
            ],
        );
        let draft = WorkflowAttachDraft::from_template(&tpl);
        assert_eq!(draft.combine_mode, WorkflowAttachCombineMode::TemplateVars);

        let prompt = "Auth fix\nHandle expired tokens";
        let input = draft
            .build_start_run_input(prompt, &attach_target(None), &[])
            .expect("template-vars attach input valid");
        assert_eq!(input.steps.len(), tpl.steps.len());
        assert_eq!(
            input.steps[0].prompt,
            "Implement {{title}}:\n{{description}}"
        );
        assert_eq!(input.steps[0].title, "Implement");
        assert_eq!(input.input_title, "Auth fix");
        assert_eq!(input.input_description, prompt);
        assert_eq!(input.name, "Templated · Auth fix");
        assert_eq!(input.template_id, "wft-vars");
        // No prompt step is prepended in `TemplateVars` mode.
        assert_eq!(
            draft.preview_steps(prompt, false),
            vec![
                "Bước 1: Implement".to_string(),
                "Bước 2: Review".to_string(),
            ]
        );
    }

    #[test]
    fn attach_draft_allows_empty_prompt_and_falls_back_to_template_name() {
        let tpl = make_attach_template(
            "wft-review",
            "Review",
            &[
                ("Review", "Review the change"),
                ("Report", "Report findings"),
            ],
        );
        let draft = WorkflowAttachDraft::from_template(&tpl);
        let target = attach_target(None);

        let input = draft
            .build_start_run_input("", &target, &[])
            .expect("empty prompt is valid");
        assert_eq!(input.name, "Review");
        assert_eq!(input.steps.len(), 2);
        assert!(input.input_title.is_empty());
        assert!(input.input_description.is_empty());
        assert_eq!(input.steps[0].title, "Review");
        assert_eq!(
            draft.preview_steps("", false),
            vec!["Bước 1: Review".to_string(), "Bước 2: Report".to_string()]
        );

        // Zero steps with an empty prompt leaves nothing to run.
        let mut empty = WorkflowAttachDraft::from_custom();
        empty.steps.clear();
        assert!(empty.build_start_run_input("", &target, &[]).is_err());

        // Zero steps with a prompt is still valid: the prompt becomes step 1.
        let input = empty
            .build_start_run_input("Do it", &target, &[])
            .expect("prompt-only attach valid");
        assert_eq!(input.steps.len(), 1);
        assert_eq!(input.steps[0].title, "Do it");
        assert_eq!(input.name, "Do it");
    }

    #[test]
    fn attach_draft_rejects_invalid_steps_and_sets_template_id_only_for_template_source() {
        let target = attach_target(None);

        // A blank agent_prompt step is rejected by core step validation.
        let mut custom = WorkflowAttachDraft::from_custom();
        let err = custom
            .build_start_run_input("", &target, &[])
            .expect_err("blank step rejected");
        assert!(err.contains("prompt"), "unexpected error: {err}");
        assert!(custom.validate().is_err());

        // `existing` steps must carry a target session.
        custom.steps[0].prompt = "Continue the refactor".into();
        assert!(custom.set_step_mode(0, WorkflowSessionMode::Existing));
        assert!(custom.steps[0].target_session_id.is_empty());
        let err = custom
            .build_start_run_input("", &target, &[])
            .expect_err("existing step without target rejected");
        assert!(err.contains("targetSessionId"), "unexpected error: {err}");

        // NUL bytes in the run name are rejected before reaching the engine.
        let nul_tpl = make_attach_template("wft-nul", "Bad\0Name", &[("Plan", "Plan it")]);
        let err = WorkflowAttachDraft::from_template(&nul_tpl)
            .build_start_run_input("", &target, &[])
            .expect_err("NUL name rejected");
        assert!(err.contains("NUL"), "unexpected error: {err}");

        // The workspace is mandatory.
        let no_ws = AttachRunTarget {
            workspace_path: "   ",
            ..attach_target(None)
        };
        let err = WorkflowAttachDraft::from_custom()
            .build_start_run_input("Do it", &no_ws, &[])
            .expect_err("missing workspace rejected");
        assert!(err.contains("workspace"), "unexpected error: {err}");

        // Custom sources never carry a template id.
        let mut ready = WorkflowAttachDraft::from_custom();
        ready.steps[0].title = "Run tests".into();
        ready.steps[0].prompt = "Run cargo test".into();
        assert_eq!(ready.template_id, None);
        let input = ready
            .build_start_run_input("", &target, &[])
            .expect("custom attach valid");
        assert!(input.template_id.is_empty());
        assert_eq!(input.name, "Run tests");

        // Template sources set the id, and an empty project name falls back to the workspace
        // basename.
        let tpl = make_attach_template("wft-review", "Review", &[("Review", "Review it")]);
        let no_project = AttachRunTarget {
            project_name: " ",
            ..attach_target(None)
        };
        let input = WorkflowAttachDraft::from_template(&tpl)
            .build_start_run_input("", &no_project, &[])
            .expect("template attach valid");
        assert_eq!(input.template_id, "wft-review");
        assert_eq!(input.project_name, "proj-a");
    }

    #[test]
    fn attach_draft_first_step_session_mode_forces_new_for_new_session_draft() {
        let mut draft = WorkflowAttachDraft::from_custom();
        draft.steps[0].title = "Plan".into();
        draft.steps[0].prompt = "Plan the work".into();
        assert!(draft.add_step(WorkflowStepKind::AgentPrompt));
        assert_eq!(draft.active_step_index, 1);
        draft.steps[1].title = "Continue".into();
        draft.steps[1].prompt = "Continue in the target session".into();
        assert!(draft.set_target_session(1, "sess-target"));
        assert_eq!(draft.steps[1].session_mode, WorkflowSessionMode::Existing);
        draft.steps[1].agent_type = Some(AgentType::Antigravity);
        draft.steps[1].model = "opus".into();

        let input = draft
            .build_start_run_input("", &attach_target(Some(WorkflowSessionMode::New)), &[])
            .expect("new-session attach valid");
        assert_eq!(input.steps.len(), 2);
        assert_eq!(input.steps[0].session_mode, Some(WorkflowSessionMode::New));
        // `existing` steps keep their target and still drop agent/model overrides.
        assert_eq!(
            input.steps[1].session_mode,
            Some(WorkflowSessionMode::Existing)
        );
        assert_eq!(input.steps[1].target_session_id, "sess-target");
        assert_eq!(input.steps[1].agent_type, None);
        assert!(input.steps[1].model.is_empty());

        // `NewSub` is preserved when the request only asks for `New`.
        assert!(draft.set_step_mode(0, WorkflowSessionMode::NewSub));
        let input = draft
            .build_start_run_input("", &attach_target(Some(WorkflowSessionMode::New)), &[])
            .expect("new-sub attach valid");
        assert_eq!(
            input.steps[0].session_mode,
            Some(WorkflowSessionMode::NewSub)
        );

        // The forced mode applies to the first step only; later steps keep their own mode.
        let tpl = make_attach_template(
            "wft-two",
            "Two steps",
            &[("Plan", "Plan it"), ("Ship", "Ship it")],
        );
        let mut append_draft = WorkflowAttachDraft::from_template(&tpl);
        append_draft.steps[1].session_mode = WorkflowSessionMode::NewSub;
        let input = append_draft
            .build_start_run_input(
                "Fix it",
                &attach_target(Some(WorkflowSessionMode::New)),
                &[],
            )
            .expect("append attach valid");
        assert_eq!(input.steps[0].session_mode, Some(WorkflowSessionMode::New));
        assert_eq!(
            input.steps[1].session_mode,
            Some(WorkflowSessionMode::Continue)
        );
        assert_eq!(
            input.steps[2].session_mode,
            Some(WorkflowSessionMode::NewSub)
        );

        // Clearing a target session leaves `existing` behind, so it falls back to `Continue`.
        assert!(draft.set_target_session(1, ""));
        assert!(draft.steps[1].target_session_id.is_empty());
        assert_eq!(draft.steps[1].session_mode, WorkflowSessionMode::Continue);
        assert!(!draft.set_target_session(9, "sess-out-of-range"));
        assert!(draft.add_step(WorkflowStepKind::Checkpoint));
        assert!(!draft.set_step_mode(2, WorkflowSessionMode::New));
        assert!(!draft.set_target_session(2, "sess-checkpoint"));
    }

    #[test]
    fn attach_draft_from_existing_session_targets_session_and_labels_handoff() {
        let session = Session {
            id: "sess-handoff".into(),
            title: "Refactor auth".into(),
            ..Default::default()
        };
        let mut draft = WorkflowAttachDraft::from_existing_session(&session);
        assert_eq!(draft.source, WorkflowAttachSource::Custom);
        assert_eq!(draft.template_id, None);
        assert_eq!(draft.template_name, None);
        assert_eq!(draft.combine_mode, WorkflowAttachCombineMode::Append);
        assert_eq!(draft.steps.len(), 1);
        assert_eq!(draft.steps[0].kind, WorkflowStepKind::AgentPrompt);
        assert_eq!(draft.steps[0].session_mode, WorkflowSessionMode::Existing);
        assert_eq!(draft.steps[0].target_session_id, "sess-handoff");
        assert_eq!(draft.steps[0].title, "Handoff: Refactor auth");

        // An unedited handoff step has no prompt of its own, so it cannot run yet.
        let err = draft
            .build_start_run_input("", &attach_target(None), &[])
            .expect_err("handoff step needs its own prompt");
        assert!(err.contains("prompt"), "unexpected error: {err}");

        // Untitled sessions label themselves with the session id.
        let untitled = Session {
            id: "sess-untitled".into(),
            title: "   ".into(),
            ..Default::default()
        };
        assert_eq!(
            WorkflowAttachDraft::from_existing_session(&untitled).steps[0].title,
            "Handoff: sess-untitled"
        );

        // Long labels are truncated to 60 chars.
        let long = Session {
            id: "sess-long".into(),
            title: "T".repeat(80),
            ..Default::default()
        };
        let long_step = WorkflowAttachDraft::from_existing_session(&long).steps[0].clone();
        assert_eq!(long_step.title.chars().count(), 60);
        assert!(long_step.title.starts_with("Handoff: "));

        // With the step prompt filled in, an empty Composer prompt still builds a valid run.
        draft.steps[0].prompt = "Continue the refactor".into();
        let input = draft
            .build_start_run_input("", &attach_target(None), &[])
            .expect("handoff attach valid");
        assert_eq!(input.steps.len(), 1);
        assert_eq!(
            input.steps[0].session_mode,
            Some(WorkflowSessionMode::Existing)
        );
        assert_eq!(input.steps[0].target_session_id, "sess-handoff");
        assert_eq!(input.name, "Handoff: Refactor auth");
        assert_eq!(input.attach_session_id, "sess-attach");
    }

    fn upload_attachment(id: &str) -> PromptAttachment {
        PromptAttachment {
            id: id.into(),
            kind: "upload".into(),
            name: format!("{id}.png"),
            rel_path: String::new(),
            mime_type: "image/png".into(),
            size_bytes: 128,
            is_image: true,
        }
    }

    fn workspace_attachment(rel_path: &str) -> PromptAttachment {
        PromptAttachment {
            id: String::new(),
            kind: "workspace".into(),
            name: rel_path.rsplit('/').next().unwrap_or(rel_path).into(),
            rel_path: rel_path.into(),
            mime_type: "text/plain".into(),
            size_bytes: 64,
            is_image: false,
        }
    }

    #[test]
    fn attach_draft_append_merges_composer_attachments_into_step_zero() {
        let tpl = make_attach_template("wft-review", "Review", &[("Review", "Review it")]);
        let draft = WorkflowAttachDraft::from_template(&tpl);
        let atts = vec![
            upload_attachment("up-1"),
            workspace_attachment("docs/spec.md"),
        ];
        let target = attach_target(None);

        // Prompt + attachments: Step 0 carries both.
        let input = draft
            .build_start_run_input("Fix bug", &target, &atts)
            .expect("append with composer attachments valid");
        assert_eq!(input.steps.len(), 2);
        assert_eq!(input.steps[0].prompt, "Fix bug");
        assert_eq!(input.steps[0].attachments.len(), 2);
        assert_eq!(input.steps[0].attachments[0].id, "up-1");
        assert_eq!(input.steps[0].attachments[1].rel_path, "docs/spec.md");
        assert_eq!(
            input.steps[0].session_mode,
            Some(WorkflowSessionMode::Continue)
        );

        // Empty prompt + attachments still produces an attachment-only Step 0.
        let input = draft
            .build_start_run_input("", &target, &atts)
            .expect("attachment-only append step 0 valid");
        assert_eq!(input.steps.len(), 2);
        assert!(input.steps[0].prompt.is_empty());
        assert_eq!(input.steps[0].attachments.len(), 2);
        assert_eq!(input.input_title, "");

        // `first_step_session_mode` is preserved on the attachment-only step.
        let input = draft
            .build_start_run_input("", &attach_target(Some(WorkflowSessionMode::New)), &atts)
            .expect("attachment-only new-session step valid");
        assert_eq!(input.steps[0].session_mode, Some(WorkflowSessionMode::New));

        // Preview shows Step 0 for attachment-only append, and hides it without attachments.
        assert_eq!(
            draft.preview_steps("", true),
            vec!["Yêu cầu của bạn".to_string(), "Bước 1: Review".to_string(),]
        );
        assert_eq!(
            draft.preview_steps("", false),
            vec!["Bước 1: Review".to_string()]
        );
        assert_eq!(
            draft.preview_steps("Fix bug", false),
            vec!["Yêu cầu của bạn".to_string(), "Bước 1: Review".to_string(),]
        );
    }

    #[test]
    fn attach_draft_template_vars_merges_dedupes_and_caps_composer_attachments() {
        let mut tpl = make_attach_template(
            "wft-vars",
            "Templated",
            &[("Implement", "Implement {{title}}")],
        );
        tpl.steps[0].attachments =
            vec![workspace_attachment("docs/a.md"), upload_attachment("up-1")];
        let draft = WorkflowAttachDraft::from_template(&tpl);
        assert_eq!(draft.combine_mode, WorkflowAttachCombineMode::TemplateVars);

        // Existing step attachments stay first; composer duplicates collapse.
        let atts = vec![
            workspace_attachment("docs/a.md"), // duplicate rel_path -> dropped
            upload_attachment("up-1"),         // duplicate id -> dropped
            upload_attachment("up-2"),
            workspace_attachment("docs/b.md"),
        ];
        let input = draft
            .build_start_run_input("Auth fix", &attach_target(None), &atts)
            .expect("template-vars merge valid");
        assert_eq!(input.steps.len(), 1);
        assert_eq!(input.steps[0].attachments.len(), 4);
        assert_eq!(input.steps[0].attachments[0].rel_path, "docs/a.md");
        assert_eq!(input.steps[0].attachments[1].id, "up-1");
        assert_eq!(input.steps[0].attachments[2].id, "up-2");
        assert_eq!(input.steps[0].attachments[3].rel_path, "docs/b.md");
        // TemplateVars never prepends a composer step.
        assert_eq!(
            draft.preview_steps("Auth fix", true),
            vec!["Bước 1: Implement".to_string()]
        );

        // Merged step attachments beyond MAX_PROMPT_ATTACHMENTS fail pre-submit.
        let mut big_tpl = make_attach_template("wft-big", "Big", &[("Step", "Do {{title}}")]);
        big_tpl.steps[0].attachments = (0..6)
            .map(|i| upload_attachment(&format!("step-{i}")))
            .collect();
        let big_draft = WorkflowAttachDraft::from_template(&big_tpl);
        let composer_atts: Vec<PromptAttachment> = (0..6)
            .map(|i| upload_attachment(&format!("composer-{i}")))
            .collect();
        let err = big_draft
            .build_start_run_input("T", &attach_target(None), &composer_atts)
            .expect_err("over-cap merge rejected");
        assert!(err.contains("tối đa"), "unexpected error: {err}");

        // TemplateVars with attachments but no agent_prompt step errors clearly.
        let mut no_agent = WorkflowAttachDraft::from_custom();
        no_agent.combine_mode = WorkflowAttachCombineMode::TemplateVars;
        no_agent.steps.clear();
        no_agent.add_step(WorkflowStepKind::Checkpoint);
        let err = no_agent
            .build_start_run_input("", &attach_target(None), &atts)
            .expect_err("no agent_prompt step to receive attachments");
        assert!(err.contains("agent_prompt"), "unexpected error: {err}");
    }

    #[test]
    fn template_editor_from_steps_strips_upload_attachments_with_notice() {
        let mut step = WorkflowStepDraft::agent_prompt(WorkflowSessionMode::Continue);
        step.prompt = "Review files".into();
        step.attachments = vec![
            upload_attachment("up-1"),
            workspace_attachment("docs/spec.md"),
            upload_attachment("up-2"),
        ];

        let draft = WorkflowTemplateEditorDraft::from_steps("My flow", &[step]);
        assert_eq!(draft.stripped_upload_count, 2);
        assert!(draft.notice.is_some(), "notice expected");
        assert_eq!(draft.steps[0].attachments.len(), 1);
        assert_eq!(draft.steps[0].attachments[0].kind, "workspace");
        assert_eq!(draft.steps[0].attachments[0].rel_path, "docs/spec.md");

        // The sanitized draft still builds a valid template input.
        let input = draft
            .build_template_input()
            .expect("template input valid after stripping uploads");
        assert_eq!(input.steps[0].attachments.len(), 1);
        assert_eq!(input.steps[0].attachments[0].kind, "workspace");

        // No uploads -> no notice, count stays zero.
        let clean = WorkflowTemplateEditorDraft::from_steps(
            "Clean",
            &[WorkflowStepDraft {
                prompt: "Do it".into(),
                attachments: vec![workspace_attachment("a.md")],
                ..WorkflowStepDraft::default()
            }],
        );
        assert_eq!(clean.stripped_upload_count, 0);
        assert!(clean.notice.is_none());
        assert_eq!(clean.steps[0].attachments.len(), 1);
    }

    #[test]
    fn step_editor_attachment_mode_and_transient_ui_state() {
        use crate::attachment_state::AtMentionPopupState;

        assert_eq!(
            WorkflowStepEditorTarget::AutomationFollowUp.attachment_mode(),
            WorkflowStepAttachmentMode::None
        );
        assert_eq!(
            WorkflowStepEditorTarget::Template.attachment_mode(),
            WorkflowStepAttachmentMode::WorkspaceOnly
        );
        for target in [
            WorkflowStepEditorTarget::CustomRun,
            WorkflowStepEditorTarget::Attach,
            WorkflowStepEditorTarget::RunEditor,
        ] {
            assert_eq!(target.attachment_mode(), WorkflowStepAttachmentMode::Full);
        }

        // Transient clear resets popup/upload/error/notice but keeps draft ids.
        let mut ui = WorkflowStepAttachmentUiState {
            mention_popup: AtMentionPopupState {
                query: Some(crate::attachment_state::ActiveAtMentionQuery {
                    start_byte: 0,
                    end_byte: 1,
                    query: "a".into(),
                }),
                ..Default::default()
            },
            uploading_count: 2,
            error: Some("err".into()),
            notice: Some("note".into()),
            created_draft_upload_ids: HashSet::from(["draft-1".to_string()]),
        };
        ui.clear_transient();
        assert_eq!(ui.uploading_count, 0);
        assert!(ui.error.is_none());
        assert!(ui.notice.is_none());
        assert!(!ui.mention_popup.should_capture_keys());
        assert!(ui.created_draft_upload_ids.contains("draft-1"));

        // WorkflowUiState lifecycle helpers clear transient state.
        let mut wf = WorkflowUiState::default();
        wf.step_attachment_ui.error = Some("boom".into());
        wf.clear_step_attachment_ui_transient();
        assert!(wf.step_attachment_ui.error.is_none());
        wf.step_attachment_ui.notice = Some("n".into());
        wf.close_run_editor();
        assert!(wf.step_attachment_ui.notice.is_none());
    }

    fn make_editable_run(
        id: &str,
        status: WorkflowRunStatus,
        current_step_index: isize,
        step_statuses: &[(&str, &str, WorkflowStepStatus)],
    ) -> WorkflowRun {
        WorkflowRun {
            id: id.into(),
            name: "Editable Run".into(),
            workspace_path: "/tmp/a".into(),
            project_name: "proj-a".into(),
            status,
            current_step_index,
            steps: step_statuses
                .iter()
                .map(|(sid, title, st)| {
                    make_step_run(sid, title, WorkflowStepKind::AgentPrompt, *st)
                })
                .collect(),
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        }
    }

    #[test]
    fn run_steps_editor_from_run_locks_prefix_and_rejects_terminal_runs() {
        let running = make_editable_run(
            "wfr-1",
            WorkflowRunStatus::Running,
            1,
            &[
                ("s0", "Plan", WorkflowStepStatus::Completed),
                ("s1", "Implement", WorkflowStepStatus::Pending),
                ("s2", "Review", WorkflowStepStatus::Pending),
            ],
        );
        let mut editor =
            WorkflowRunStepsEditorDraft::from_run(&running).expect("running run is editable");
        assert_eq!(editor.run_id, "wfr-1");
        assert_eq!(editor.locked_steps.len(), 1);
        assert_eq!(editor.locked_steps[0].id, "s0");
        assert_eq!(editor.steps.len(), 2);
        assert_eq!(editor.steps[0].id, "s1");
        assert_eq!(editor.steps[1].id, "s2");
        assert_eq!(editor.active_step_index, 0);
        assert_eq!(editor.workspace_path, "/tmp/a");
        assert_eq!(editor.project_name, "proj-a");
        assert_eq!(editor.error, None);
        assert!(!editor.submitting);

        // Allowed non-terminal / failed statuses open cleanly.
        for status in [
            WorkflowRunStatus::WaitingCheckpoint,
            WorkflowRunStatus::Paused,
            WorkflowRunStatus::Failed,
        ] {
            let candidate = make_editable_run(
                "wfr-ok",
                status,
                0,
                &[("s0", "Plan", WorkflowStepStatus::Pending)],
            );
            assert!(WorkflowRunStepsEditorDraft::from_run(&candidate).is_some());
        }

        // Terminal runs are rejected.
        for terminal in [WorkflowRunStatus::Completed, WorkflowRunStatus::Cancelled] {
            let run = make_editable_run(
                "wfr-done",
                terminal,
                0,
                &[("s0", "Plan", WorkflowStepStatus::Completed)],
            );
            assert_eq!(WorkflowRunStepsEditorDraft::from_run(&run), None);
        }

        // Tail editing operations & validation.
        assert!(editor.move_step_down(0));
        assert_eq!(editor.steps[0].id, "s2");
        assert_eq!(editor.active_step_index, 1);
        assert!(editor.move_step_up(1));
        assert_eq!(editor.steps[0].id, "s1");
        assert_eq!(editor.active_step_index, 0);

        editor.add_step(WorkflowStepKind::AgentPrompt);
        assert_eq!(editor.steps.len(), 3);
        assert_eq!(editor.active_step_index, 2);
        editor.steps[2].title = "Handoff".into();
        assert!(editor.insert_variable(2, "{{prev_output}}"));
        assert_eq!(editor.steps[2].prompt, "{{prev_output}}");

        assert!(editor.set_step_mode(2, WorkflowSessionMode::Existing));
        let err = editor
            .build_steps()
            .expect_err("existing step without target rejected");
        assert!(err.contains("targetSessionId"), "unexpected error: {err}");

        assert!(editor.set_target_session(2, "sess-target"));
        let built = editor.build_steps().expect("valid tail steps build");
        assert_eq!(built.len(), 3);
        assert_eq!(built[2].session_mode, Some(WorkflowSessionMode::Existing));
        assert_eq!(built[2].target_session_id, "sess-target");

        assert!(editor.remove_step(2));
        assert_eq!(editor.steps.len(), 2);
    }

    #[test]
    fn run_steps_editor_prune_locked_prefix_drops_only_known_ids() {
        let mut run = make_editable_run(
            "wfr-prune",
            WorkflowRunStatus::Running,
            1,
            &[
                ("s0", "Plan", WorkflowStepStatus::Completed),
                ("s1", "Implement", WorkflowStepStatus::Pending),
                ("s2", "Review", WorkflowStepStatus::Pending),
            ],
        );
        let mut editor = WorkflowRunStepsEditorDraft::from_run(&run).expect("open editor");
        editor.add_step(WorkflowStepKind::AgentPrompt);
        editor.steps[2].prompt = "New unsaved step".into();
        assert_eq!(editor.steps.len(), 3);
        assert_eq!(editor.active_step_index, 2);

        // No progress yet -> unchanged.
        assert!(!editor.prune_locked_prefix(&run));
        assert_eq!(editor.steps.len(), 3);

        // Run advances 1 step: s1 is now Running, so editable prefix starts at index 2.
        run.current_step_index = 2;
        run.steps[1].status = WorkflowStepStatus::Running;
        assert!(editor.prune_locked_prefix(&run));
        assert_eq!(editor.locked_steps.len(), 2);
        assert_eq!(editor.locked_steps[1].id, "s1");
        assert_eq!(editor.steps.len(), 2);
        assert_eq!(editor.steps[0].id, "s2");
        assert_eq!(editor.steps[1].id, "");
        assert_eq!(editor.active_step_index, 1);

        // Calling again with no further advance returns false.
        assert!(!editor.prune_locked_prefix(&run));
    }

    #[test]
    fn run_steps_editor_prune_locked_prefix_prepends_unlocked_failed_step_without_duplication() {
        // 1. Running run with s0 Completed, s1 Running, s2 Pending -> locked=[s0, s1], tail=[s2].
        let mut run = make_editable_run(
            "wfr-unlock",
            WorkflowRunStatus::Running,
            1,
            &[
                ("s0", "Plan", WorkflowStepStatus::Completed),
                ("s1", "Implement", WorkflowStepStatus::Running),
                ("s2", "Review", WorkflowStepStatus::Pending),
            ],
        );
        let mut editor = WorkflowRunStepsEditorDraft::from_run(&run).expect("open editor");
        assert_eq!(editor.locked_steps.len(), 2);
        assert_eq!(editor.steps.len(), 1);
        editor.steps[0].title = "Review (edited)".into();
        editor.add_step(WorkflowStepKind::Checkpoint);
        editor.steps[1].title = "New draft".into();
        assert_eq!(editor.active_step_index, 1);

        // s1 transitions Running -> Failed, shrinking editable start index from 2 to 1.
        run.status = WorkflowRunStatus::Failed;
        run.current_step_index = 1;
        run.steps[1].status = WorkflowStepStatus::Failed;

        assert!(editor.prune_locked_prefix(&run));
        assert_eq!(editor.locked_steps.len(), 1);
        assert_eq!(editor.locked_steps[0].id, "s0");
        assert_eq!(editor.steps.len(), 3);
        assert_eq!(editor.steps[0].id, "s1");
        assert_eq!(editor.steps[1].id, "s2");
        assert_eq!(editor.steps[1].title, "Review (edited)");
        assert_eq!(editor.steps[2].id, "");
        assert_eq!(editor.steps[2].title, "New draft");
        assert_eq!(editor.active_step_index, 2);

        // Calling again with same Failed state is a no-op.
        assert!(!editor.prune_locked_prefix(&run));

        // 2. Shrinking all the way down to start == 0 when step 0 was Running -> Failed.
        let mut run_zero = make_editable_run(
            "wfr-zero",
            WorkflowRunStatus::Running,
            0,
            &[
                ("s0", "Plan", WorkflowStepStatus::Running),
                ("s1", "Review", WorkflowStepStatus::Pending),
            ],
        );
        let mut editor_zero =
            WorkflowRunStepsEditorDraft::from_run(&run_zero).expect("open zero editor");
        assert_eq!(editor_zero.locked_steps.len(), 1);
        assert_eq!(editor_zero.steps.len(), 1);

        run_zero.status = WorkflowRunStatus::Failed;
        run_zero.steps[0].status = WorkflowStepStatus::Failed;
        assert!(editor_zero.prune_locked_prefix(&run_zero));
        assert!(editor_zero.locked_steps.is_empty());
        assert_eq!(editor_zero.steps.len(), 2);
        assert_eq!(editor_zero.steps[0].id, "s0");
        assert_eq!(editor_zero.steps[1].id, "s1");

        // 3. Empty tail while s1 is locked recovers cleanly when s1 becomes Failed via replace_workflows.
        let mut empty_tail_run = make_editable_run(
            "wfr-empty-tail",
            WorkflowRunStatus::Running,
            1,
            &[
                ("s0", "Plan", WorkflowStepStatus::Completed),
                ("s1", "Implement", WorkflowStepStatus::Running),
            ],
        );
        let mut ui = WorkflowUiState::default();
        ui.replace_workflows(Vec::new(), vec![empty_tail_run.clone()]);
        assert!(ui.open_run_editor(&empty_tail_run));
        assert!(ui.run_editor.as_ref().is_some_and(|e| e.steps.is_empty()));

        empty_tail_run.status = WorkflowRunStatus::Failed;
        empty_tail_run.steps[1].status = WorkflowStepStatus::Failed;
        ui.replace_workflows(Vec::new(), vec![empty_tail_run]);
        let recovered = ui
            .run_editor
            .as_ref()
            .expect("editor stays open when locked step unlocks");
        assert_eq!(recovered.locked_steps.len(), 1);
        assert_eq!(recovered.steps.len(), 1);
        assert_eq!(recovered.steps[0].id, "s1");
    }

    #[test]
    fn run_steps_editor_workspace_dirty_ignores_trailing_slash_and_whitespace() {
        let run = make_editable_run(
            "wfr-ws",
            WorkflowRunStatus::Running,
            0,
            &[("s0", "Plan", WorkflowStepStatus::Pending)],
        );
        let mut editor = WorkflowRunStepsEditorDraft::from_run(&run).expect("open editor");
        assert!(!editor.is_workspace_dirty(&run));

        editor.set_workspace("  /tmp/a/  ".into(), "proj-a".into());
        assert!(!editor.is_workspace_dirty(&run));

        editor.set_workspace("/tmp/b".into(), "proj-b".into());
        assert!(editor.is_workspace_dirty(&run));
        assert_eq!(editor.project_name, "proj-b");
    }

    #[test]
    fn can_send_with_attach_matches_composer_eligibility_matrix() {
        assert!(can_send_with_attach(ComposerEligibility::Enabled));
        assert!(can_send_with_attach(ComposerEligibility::QueueWhileBusy));
        for disabled in [
            ComposerEligibility::DisabledNonAntigravity,
            ComposerEligibility::DisabledWorkflowLocked,
            ComposerEligibility::DisabledNoWorkspacePath,
            ComposerEligibility::DisabledCreatingSession,
        ] {
            assert!(!can_send_with_attach(disabled));
        }
    }

    #[test]
    fn workflow_ui_state_attach_and_run_editor_lifecycle() {
        let mut ui = WorkflowUiState::default();
        assert!(!ui.attach_popover_open);
        assert_eq!(ui.attach, None);
        assert_eq!(ui.run_editor, None);

        ui.toggle_attach_popover();
        assert!(ui.attach_popover_open);

        let mut draft = WorkflowAttachDraft::from_custom();
        draft.error = Some("stale error".into());
        ui.set_attach(Some(draft));
        assert!(!ui.attach_popover_open);
        assert!(ui.attach.is_some());

        ui.action_error = Some("stale action error".into());
        ui.toggle_attach_popover();
        assert!(ui.attach_popover_open);
        assert_eq!(ui.action_error, None);
        assert_eq!(ui.attach.as_ref().and_then(|a| a.error.as_deref()), None);

        ui.set_attach(None);
        assert_eq!(ui.attach, None);
        assert!(!ui.attach_popover_open);

        let terminal_run = make_editable_run(
            "wfr-term",
            WorkflowRunStatus::Completed,
            0,
            &[("s0", "Plan", WorkflowStepStatus::Completed)],
        );
        assert!(!ui.open_run_editor(&terminal_run));
        assert_eq!(ui.run_editor, None);

        let active_run = make_editable_run(
            "wfr-act",
            WorkflowRunStatus::Running,
            0,
            &[("s0", "Plan", WorkflowStepStatus::Pending)],
        );
        assert!(ui.open_run_editor(&active_run));
        assert_eq!(
            ui.run_editor.as_ref().map(|e| e.run_id.as_str()),
            Some("wfr-act")
        );

        ui.close_run_editor();
        assert_eq!(ui.run_editor, None);
    }

    #[test]
    fn replace_workflows_prunes_run_editor_and_closes_when_tail_is_locked() {
        let mut ui = WorkflowUiState::default();
        let initial_run = make_editable_run(
            "wfr-rep",
            WorkflowRunStatus::Running,
            1,
            &[
                ("s0", "Plan", WorkflowStepStatus::Completed),
                ("s1", "Implement", WorkflowStepStatus::Pending),
                ("s2", "Review", WorkflowStepStatus::Pending),
            ],
        );
        ui.replace_workflows(Vec::new(), vec![initial_run.clone()]);
        assert!(ui.open_run_editor(&initial_run));
        assert_eq!(ui.run_editor.as_ref().map(|e| e.steps.len()), Some(2));

        // Advance one step: s1 becomes Completed and s2 is Pending -> 1 editable step remains.
        let mid_run = make_editable_run(
            "wfr-rep",
            WorkflowRunStatus::Running,
            2,
            &[
                ("s0", "Plan", WorkflowStepStatus::Completed),
                ("s1", "Implement", WorkflowStepStatus::Completed),
                ("s2", "Review", WorkflowStepStatus::Pending),
            ],
        );
        ui.replace_workflows(Vec::new(), vec![mid_run]);
        let editor = ui.run_editor.as_ref().expect("editor stays open");
        assert_eq!(editor.locked_steps.len(), 2);
        assert_eq!(editor.steps.len(), 1);
        assert_eq!(editor.steps[0].id, "s2");

        // Advance through the last step (s2 Running -> start == 3 == steps.len()): tail is empty -> closes.
        let end_run = make_editable_run(
            "wfr-rep",
            WorkflowRunStatus::Running,
            2,
            &[
                ("s0", "Plan", WorkflowStepStatus::Completed),
                ("s1", "Implement", WorkflowStepStatus::Completed),
                ("s2", "Review", WorkflowStepStatus::Running),
            ],
        );
        ui.replace_workflows(Vec::new(), vec![end_run]);
        assert_eq!(ui.run_editor, None);

        // If a run transitions directly to terminal (Completed), an open editor closes too.
        ui.replace_workflows(Vec::new(), vec![initial_run.clone()]);
        assert!(ui.open_run_editor(&initial_run));
        let completed_run = make_editable_run(
            "wfr-rep",
            WorkflowRunStatus::Completed,
            1,
            &[
                ("s0", "Plan", WorkflowStepStatus::Completed),
                ("s1", "Completed", WorkflowStepStatus::Completed),
                ("s2", "Review", WorkflowStepStatus::Completed),
            ],
        );
        ui.replace_workflows(Vec::new(), vec![completed_run]);
        assert_eq!(ui.run_editor, None);
    }

    #[test]
    fn template_editor_from_steps_prefills_name_and_sanitizes_existing_targets() {
        let mut existing_step = WorkflowStepDraft::agent_prompt(WorkflowSessionMode::Existing);
        existing_step.id = "wfs-old".into();
        existing_step.title = "Handoff step".into();
        existing_step.prompt = "Continue reviewing PR".into();
        existing_step.target_session_id = "sess-target-1".into();
        existing_step.model = "gemini-2.5-pro".into();

        let mut checkpoint_step = WorkflowStepDraft::checkpoint();
        checkpoint_step.id = "wfs-cp".into();
        checkpoint_step.title = "Approve merge".into();

        let draft = WorkflowTemplateEditorDraft::from_steps(
            "  Handoff Chain  ",
            &[existing_step, checkpoint_step],
        );

        assert_eq!(draft.editing_template_id, None);
        assert_eq!(draft.name, "Handoff Chain");
        assert_eq!(draft.active_step_index, 0);
        assert_eq!(draft.steps.len(), 2);

        assert_eq!(draft.steps[0].kind, WorkflowStepKind::AgentPrompt);
        assert_eq!(draft.steps[0].session_mode, WorkflowSessionMode::Continue);
        assert_eq!(draft.steps[0].target_session_id, "");
        assert_eq!(draft.steps[0].id, "");
        assert_eq!(draft.steps[0].title, "Handoff step");
        assert_eq!(draft.steps[0].prompt, "Continue reviewing PR");
        assert_eq!(draft.steps[0].model, "gemini-2.5-pro");

        assert_eq!(draft.steps[1].kind, WorkflowStepKind::Checkpoint);
        assert_eq!(draft.steps[1].id, "");
        assert_eq!(draft.steps[1].title, "Approve merge");

        let empty_draft = WorkflowTemplateEditorDraft::from_steps("Empty", &[]);
        assert_eq!(empty_draft.name, "Empty");
        assert_eq!(empty_draft.steps.len(), 1);
        assert_eq!(empty_draft.steps[0].kind, WorkflowStepKind::AgentPrompt);
    }

    #[test]
    fn attach_editor_snapshot_restores_on_cancel_and_commits_on_save() {
        let mut ui = WorkflowUiState::default();
        assert_eq!(ui.attach, None);

        // 1. Opening editor with a fresh custom draft from None, then canceling -> restores None.
        assert!(ui.begin_attach_editor(Some(WorkflowAttachDraft::from_custom())));
        assert!(ui.attach.is_some());
        if let Some(draft) = &mut ui.attach {
            draft.steps[0].title = "Uncommitted".into();
            draft.error = Some("invalid".into());
        }
        ui.cancel_attach_editor();
        assert_eq!(ui.attach, None);

        // 2. Starting from a valid attach draft, editing to invalid, failing save, then canceling
        //    restores the exact original valid draft without mutated steps or residual error.
        let mut original = WorkflowAttachDraft::from_custom();
        original.steps[0].title = "Original".into();
        original.steps[0].prompt = "Run cargo test".into();
        ui.set_attach(Some(original.clone()));

        assert!(ui.begin_attach_editor(None));
        if let Some(draft) = &mut ui.attach {
            draft.steps[0].title = "Broken edit".into();
            draft.steps[0].prompt.clear();
            draft.add_step(WorkflowStepKind::Checkpoint);
        }
        assert!(ui.commit_attach_editor().is_err());
        assert!(
            ui.attach
                .as_ref()
                .and_then(|d| d.error.as_deref())
                .is_some()
        );

        ui.cancel_attach_editor();
        assert_eq!(ui.attach.as_ref(), Some(&original));

        // 3. Valid edit + commit clears backup so subsequent cancel/close_modal is a no-op.
        assert!(ui.begin_attach_editor(Some(WorkflowAttachDraft::from_custom())));
        if let Some(draft) = &mut ui.attach {
            draft.steps[0].title = "Committed".into();
            draft.steps[0].prompt = "Summarize diff".into();
            draft.error = Some("stale".into());
        }
        ui.commit_attach_editor()
            .expect("valid draft commits cleanly");
        assert_eq!(ui.attach.as_ref().and_then(|d| d.error.as_deref()), None);

        ui.cancel_attach_editor();
        let saved = ui.attach.as_ref().expect("committed draft remains");
        assert_eq!(saved.steps[0].title, "Committed");
        assert_eq!(saved.steps[0].prompt, "Summarize diff");
    }

    #[test]
    fn attach_run_target_prefers_new_session_draft_and_marks_first_step_new() {
        let existing_sess = Session {
            id: "s-existing".into(),
            node_id: "node-sess".into(),
            agent_type: AgentType::Antigravity,
            workspace_path: "/tmp/other-proj".into(),
            project_name: "other-proj".into(),
            ..Default::default()
        };
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![existing_sess],
            ..WorkspaceSnapshot::default()
        });
        state.select_session("s-existing".into());
        state.new_session_draft = Some(NewSessionDraft {
            project_name: "  proj-new  ".into(),
            workspace_path: "  /tmp/proj-new  ".into(),
            submitting: false,
            pending_submission: None,
            parent_session_id: Some("  root-parent  ".into()),
            parent_session_title: Some("Parent Title".into()),
            group_id: Some("  grp-1  ".into()),
            group_name: Some("Group 1".into()),
            branch_source: None,
            agent_type: AgentType::Antigravity,
            ..NewSessionDraft::default()
        });

        let target = state
            .attach_run_target()
            .expect("draft with workspace should yield attach target");
        assert_eq!(target.workspace_path, "/tmp/proj-new");
        assert_eq!(target.project_name, "proj-new");
        assert_eq!(target.node_id, "");
        assert_eq!(target.attach_session_id, "");
        assert_eq!(target.parent_session_id, "root-parent");
        assert_eq!(target.group_id, "grp-1");
        assert_eq!(target.session_title, "");
        assert_eq!(target.default_agent, Some(AgentType::Antigravity));
        assert_eq!(
            target.first_step_session_mode,
            Some(WorkflowSessionMode::New)
        );

        // Ensure an empty-prompt template attach builds with `first_step_session_mode = New` and empty `attach_session_id`.
        let tpl = make_attach_template("wft-draft", "Draft Flow", &[("Plan", "Plan work")]);
        let input = WorkflowAttachDraft::from_template(&tpl)
            .build_start_run_input("", &target, &[])
            .expect("draft empty prompt should build StartRunInput");
        assert!(input.attach_session_id.is_empty());
        assert_eq!(input.parent_session_id, "root-parent");
        assert_eq!(input.group_id, "grp-1");
        assert_eq!(input.steps[0].session_mode, Some(WorkflowSessionMode::New));

        // Draft without workspace must return None rather than falling back to the selected session.
        if let Some(draft) = &mut state.new_session_draft {
            draft.workspace_path = "   ".into();
        }
        assert!(state.attach_run_target().is_none());
    }

    #[test]
    fn attach_run_target_uses_selected_session_when_not_drafting() {
        let sess = Session {
            id: "s-sel".into(),
            node_id: "node-mac".into(),
            agent_type: AgentType::Antigravity,
            workspace_path: "/tmp/proj-sel".into(),
            project_name: "proj-sel".into(),
            title: "Selected Session".into(),
            group_id: "grp-ignored".into(),
            parent_session_id: "root-ignored".into(),
            ..Default::default()
        };
        let mut state = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![sess],
            ..WorkspaceSnapshot::default()
        });
        state.select_session("s-sel".into());
        assert!(state.new_session_draft.is_none());

        let target = state
            .attach_run_target()
            .expect("selected session with workspace yields target");
        assert_eq!(target.workspace_path, "/tmp/proj-sel");
        assert_eq!(target.project_name, "proj-sel");
        assert_eq!(target.node_id, "node-mac");
        assert_eq!(target.attach_session_id, "s-sel");
        assert_eq!(target.parent_session_id, "");
        assert_eq!(target.group_id, "");
        assert_eq!(target.session_title, "");
        assert_eq!(target.default_agent, Some(AgentType::Antigravity));
        assert_eq!(target.first_step_session_mode, None);

        // Selected session missing workspace path returns None.
        let mut state_no_ws = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![Session {
                id: "s-no-ws".into(),
                agent_type: AgentType::Antigravity,
                workspace_path: "  ".into(),
                ..Default::default()
            }],
            ..WorkspaceSnapshot::default()
        });
        state_no_ws.select_session("s-no-ws".into());
        assert!(state_no_ws.attach_run_target().is_none());
    }

    #[test]
    fn attach_run_target_returns_none_without_draft_or_selected_session() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        assert!(state.new_session_draft.is_none());
        assert!(state.selected_session_id.is_none());
        assert!(state.attach_run_target().is_none());

        // Dangling selected_session_id also returns None.
        state.selected_session_id = Some("missing-sess".into());
        assert!(state.attach_run_target().is_none());
    }

    #[test]
    fn run_editor_save_plan_writes_steps_before_project() {
        assert_eq!(
            run_editor_save_plan(true),
            vec![RunEditorSaveOp::Steps, RunEditorSaveOp::Project]
        );
        assert_eq!(run_editor_save_plan(false), vec![RunEditorSaveOp::Steps]);
    }

    #[test]
    fn run_steps_editor_empty_tail_at_end_allows_add_remove_and_project_only_build() {
        let running_last = make_editable_run(
            "wfr-end",
            WorkflowRunStatus::Running,
            1,
            &[
                ("s0", "Plan", WorkflowStepStatus::Completed),
                ("s1", "Implement", WorkflowStepStatus::Running),
            ],
        );
        let mut ui = WorkflowUiState::default();
        ui.replace_workflows(Vec::new(), vec![running_last.clone()]);
        assert!(ui.open_run_editor(&running_last));

        // Opening at start == run.steps.len() yields an empty tail with 2 locked steps, and an
        // unrelated refresh without new pruning keeps the editor open.
        ui.replace_workflows(Vec::new(), vec![running_last.clone()]);
        let editor = ui.run_editor.as_mut().expect("editor stays open");
        assert_eq!(editor.locked_steps.len(), 2);
        assert!(editor.steps.is_empty());
        assert_eq!(
            editor
                .build_steps()
                .expect("empty tail allowed when locked prefix exists"),
            Vec::new()
        );

        // User can add a step via + and also remove back to empty when locked_steps is non-empty.
        editor.add_step(WorkflowStepKind::AgentPrompt);
        assert_eq!(editor.steps.len(), 1);
        assert!(editor.remove_step(0));
        assert!(editor.steps.is_empty());
    }

    #[test]
    fn workflow_step_draft_add_remove_attachment_dedupes_and_caps() {
        let mut step = WorkflowStepDraft::agent_prompt(WorkflowSessionMode::Continue);

        assert!(matches!(
            step.add_attachment(upload_attachment("up-1")),
            Ok(true)
        ));
        assert!(step.attachments.len() == 1);

        // Same upload id dedupes; a workspace file with a different key appends.
        assert!(matches!(
            step.add_attachment(upload_attachment("up-1")),
            Ok(false)
        ));
        assert!(matches!(
            step.add_attachment(workspace_attachment("docs/a.md")),
            Ok(true)
        ));
        assert_eq!(step.attachments.len(), 2);

        // Different workspace rel_path appends; same rel_path dedupes.
        assert!(matches!(
            step.add_attachment(workspace_attachment("docs/a.md")),
            Ok(false)
        ));
        assert!(matches!(
            step.add_attachment(workspace_attachment("docs/b.md")),
            Ok(true)
        ));

        // Fill to the cap then expect TooManyAttachments.
        while step.attachments.len() < MAX_PROMPT_ATTACHMENTS {
            let n = step.attachments.len();
            assert!(matches!(
                step.add_attachment(upload_attachment(&format!("fill-{n}"))),
                Ok(true)
            ));
        }
        assert!(matches!(
            step.add_attachment(upload_attachment("overflow")),
            Err(AttachmentStateError::TooManyAttachments)
        ));

        // remove_attachment returns the removed item and out-of-range is None.
        let removed = step.remove_attachment(0).expect("first attachment removed");
        assert_eq!(removed.id, "up-1");
        assert!(step.remove_attachment(step.attachments.len()).is_none());
    }

    #[test]
    fn resolve_step_effective_workspace_covers_modes_chain_and_prior_steps() {
        let no_sessions = |_id: &str| -> Option<String> { None };

        // New/NewSub/Continue all resolve to the base workspace.
        for mode in [
            WorkflowSessionMode::New,
            WorkflowSessionMode::NewSub,
            WorkflowSessionMode::Continue,
        ] {
            let step = WorkflowStepDraft {
                kind: WorkflowStepKind::AgentPrompt,
                session_mode: mode,
                ..WorkflowStepDraft::default()
            };
            assert_eq!(
                resolve_step_effective_workspace(&[], &[step], 0, "/tmp/base", no_sessions),
                "/tmp/base",
                "mode {mode:?} should resolve to base workspace"
            );
        }

        // Existing resolves the target session's workspace.
        let existing = WorkflowStepDraft {
            kind: WorkflowStepKind::AgentPrompt,
            session_mode: WorkflowSessionMode::Existing,
            target_session_id: "sess-a".into(),
            ..WorkflowStepDraft::default()
        };
        let lookup = |id: &str| (id == "sess-a").then(|| "/tmp/ws-a".to_string());
        assert_eq!(
            resolve_step_effective_workspace(
                &[],
                std::slice::from_ref(&existing),
                0,
                "/tmp/base",
                lookup
            ),
            "/tmp/ws-a"
        );

        // Unknown session id falls back to the base workspace.
        assert_eq!(
            resolve_step_effective_workspace(
                &[],
                std::slice::from_ref(&existing),
                0,
                "/tmp/base",
                no_sessions
            ),
            "/tmp/base"
        );

        // A chained Continue step inherits the previous step's resolved workspace.
        let continue_step = WorkflowStepDraft {
            kind: WorkflowStepKind::AgentPrompt,
            session_mode: WorkflowSessionMode::Continue,
            ..WorkflowStepDraft::default()
        };
        assert_eq!(
            resolve_step_effective_workspace(
                &[],
                &[existing.clone(), continue_step.clone()],
                1,
                "/tmp/base",
                lookup
            ),
            "/tmp/ws-a"
        );

        // Prior (locked) steps seed the chain: Existing in the locked prefix
        // makes a trailing Continue step resolve to that session's workspace.
        assert_eq!(
            resolve_step_effective_workspace(
                std::slice::from_ref(&existing),
                std::slice::from_ref(&continue_step),
                0,
                "/tmp/base",
                lookup
            ),
            "/tmp/ws-a"
        );

        // Non-agent steps do not advance the chain.
        let checkpoint = WorkflowStepDraft {
            kind: WorkflowStepKind::Checkpoint,
            session_mode: WorkflowSessionMode::Continue,
            ..WorkflowStepDraft::default()
        };
        assert_eq!(
            resolve_step_effective_workspace(
                &[],
                &[checkpoint, continue_step.clone()],
                1,
                "/tmp/base",
                no_sessions
            ),
            "/tmp/base"
        );

        // Out-of-range index returns the chain after all preceding steps.
        assert_eq!(
            resolve_step_effective_workspace(
                &[],
                std::slice::from_ref(&existing),
                5,
                "/tmp/base",
                lookup
            ),
            "/tmp/ws-a"
        );
    }

    #[test]
    fn workflow_starter_presets_match_go_reference_and_create_valid_attach_drafts() {
        let presets = workflow_starter_presets();
        assert_eq!(presets.len(), 2);
        assert_eq!(presets[0].key, "code-review-push");
        assert_eq!(presets[0].steps.len(), 5);
        assert_eq!(
            presets[0].steps[0].session_mode,
            Some(WorkflowSessionMode::Continue)
        );
        assert_eq!(
            presets[0].steps[1].session_mode,
            Some(WorkflowSessionMode::New)
        );
        assert_eq!(presets[0].steps[2].kind, WorkflowStepKind::Checkpoint);
        assert_eq!(presets[0].steps[4].kind, WorkflowStepKind::UpdateTaskStatus);
        assert_eq!(presets[1].key, "plan-implement-test");
        assert_eq!(presets[1].steps.len(), 4);

        for preset in &presets {
            let draft = WorkflowAttachDraft::from_starter_preset(preset);
            assert_eq!(draft.source, WorkflowAttachSource::Template);
            assert_eq!(draft.template_id, None);
            assert_eq!(draft.template_name.as_deref(), Some(preset.name));
            assert_eq!(draft.combine_mode, WorkflowAttachCombineMode::TemplateVars);
            assert!(
                draft.validate().is_ok(),
                "preset {} should validate",
                preset.key
            );
        }
    }

    #[test]
    fn filter_workflow_templates_for_project_matches_go_scoping_and_sorting() {
        let make_tpl = |id: &str, name: &str, proj: &str| WorkflowTemplate {
            id: id.to_string(),
            name: name.to_string(),
            description: String::new(),
            default_project_name: proj.to_string(),
            default_agent: Some(AgentType::Antigravity),
            auto_approve: false,
            steps: vec![WorkflowStepSpec {
                id: String::new(),
                title: "Review".to_string(),
                kind: WorkflowStepKind::AgentPrompt,
                prompt: "Review changes".to_string(),
                attachments: Vec::new(),
                session_mode: Some(WorkflowSessionMode::New),
                target_session_id: String::new(),
                agent_type: Some(AgentType::Antigravity),
                model: String::new(),
                hidden_context: String::new(),
                subagent_id: String::new(),
                target_status: String::new(),
                ..Default::default()
            }],
            created_at_ms: 0,
            updated_at_ms: 0,
            ..Default::default()
        };

        let templates = vec![
            make_tpl("t-global", "Global Flow", ""),
            make_tpl("t-other", "Other Repo Flow", "other-repo"),
            make_tpl("t-match", "My Repo Flow", "Agent-Desk"),
        ];

        // Case-insensitive match via project_name: matching project first, then global, other excluded.
        let filtered = filter_workflow_templates_for_project(&templates, Some("agent-desk"), None);
        let ids: Vec<&str> = filtered.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, vec!["t-match", "t-global"]);

        // Falls back to workspace_path basename when project_name is empty.
        let filtered_ws = filter_workflow_templates_for_project(
            &templates,
            Some("   "),
            Some("/Users/dev/agent-desk/"),
        );
        let ws_ids: Vec<&str> = filtered_ws.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ws_ids, vec!["t-match", "t-global"]);

        // Without any project context, only global templates are visible.
        let filtered_none = filter_workflow_templates_for_project(&templates, None, None);
        let none_ids: Vec<&str> = filtered_none.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(none_ids, vec!["t-global"]);
    }

    #[test]
    fn filter_workflow_templates_by_query_matches_name_project_and_step_summary() {
        let mut tpl = WorkflowTemplate {
            id: "t1".to_string(),
            name: "Nightly Audit".to_string(),
            description: String::new(),
            default_project_name: "core-api".to_string(),
            default_agent: Some(AgentType::Antigravity),
            auto_approve: false,
            steps: vec![
                WorkflowStepSpec {
                    id: String::new(),
                    title: "Run Clippy".to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: "cargo clippy".to_string(),
                    attachments: Vec::new(),
                    session_mode: Some(WorkflowSessionMode::Continue),
                    target_session_id: String::new(),
                    agent_type: Some(AgentType::Antigravity),
                    model: String::new(),
                    hidden_context: String::new(),
                    subagent_id: String::new(),
                    target_status: String::new(),
                    ..Default::default()
                },
                WorkflowStepSpec {
                    id: String::new(),
                    title: String::new(),
                    kind: WorkflowStepKind::Checkpoint,
                    prompt: String::new(),
                    attachments: Vec::new(),
                    session_mode: None,
                    target_session_id: String::new(),
                    agent_type: None,
                    model: String::new(),
                    hidden_context: String::new(),
                    subagent_id: String::new(),
                    target_status: String::new(),
                    ..Default::default()
                },
            ],
            created_at_ms: 0,
            updated_at_ms: 0,
            ..Default::default()
        };
        let list = vec![tpl.clone()];
        assert_eq!(
            format_workflow_step_summary(&tpl.steps),
            "Run Clippy → Cần duyệt"
        );
        assert_eq!(filter_workflow_templates_by_query(&list, "").len(), 1);
        assert_eq!(
            filter_workflow_templates_by_query(&list, "nightly").len(),
            1
        );
        assert_eq!(
            filter_workflow_templates_by_query(&list, "CORE-API").len(),
            1
        );
        assert_eq!(filter_workflow_templates_by_query(&list, "clippy").len(), 1);
        assert_eq!(
            filter_workflow_templates_by_query(&list, "nonexistent").len(),
            0
        );
        tpl.name = "Other".to_string();
        assert_eq!(
            filter_workflow_templates_by_query(&[tpl], "nightly").len(),
            0
        );
    }

    #[test]
    fn attach_draft_combine_toggle_numbered_preview_and_add_step_with_mode() {
        let mut custom = WorkflowAttachDraft::from_custom();
        assert!(!custom.should_show_combine_toggle("Fix bug"));
        assert!(!custom.should_show_combine_toggle("   "));

        custom.add_step_with_mode(WorkflowStepKind::AgentPrompt, WorkflowSessionMode::New);
        assert_eq!(custom.steps.len(), 2);
        assert_eq!(custom.active_step_index, 1);
        assert_eq!(custom.steps[1].session_mode, WorkflowSessionMode::New);

        let presets = workflow_starter_presets();
        let tpl_draft = WorkflowAttachDraft::from_starter_preset(&presets[1]);
        assert!(!tpl_draft.should_show_combine_toggle("   "));
        assert!(tpl_draft.should_show_combine_toggle("Build login"));

        let line = tpl_draft.numbered_preview_line("Build login", false);
        assert!(line.starts_with("1. Plan → 2. Approve plan → 3. Implement & Test"));
    }

    #[test]
    fn toggle_sidebar_flips_independent_workflow_sidebar_state() {
        let mut ui = WorkflowUiState::default();
        assert!(!ui.sidebar_collapsed);
        ui.toggle_sidebar();
        assert!(ui.sidebar_collapsed);
        ui.toggle_sidebar();
        assert!(!ui.sidebar_collapsed);
    }
}
