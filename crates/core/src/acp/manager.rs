use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Value, json};

use crate::acp::client::{
    AcpProcess, AcpStarter, AcpTransport, DefaultAcpStarter, build_acp_args, build_cursor_acp_args,
    build_devin_acp_args, build_opencode_acp_args, resolve_agy_binary, resolve_cline_binary,
    resolve_cursor_binary, resolve_devin_binary, resolve_opencode_binary,
};
use crate::acp::wire::{
    AcpToolUpdate, AcpUpdateKind, AgentModelInfo, CLINE_IMAGE_UNSUPPORTED_CODE, ParsedAcpModels,
    PendingPermissionInfo, build_acp_prompt_blocks, build_cline_prompt_blocks,
    build_initialize_params, build_permission_cancelled_result, build_permission_selected_result,
    build_session_cancel_params, build_session_load_params, build_session_new_params,
    build_session_prompt_params_with_blocks, build_session_set_config_option_params,
    build_session_set_mode_params, build_session_set_model_params, parse_acp_models,
    parse_config_option_models, parse_permission_request, parse_session_update,
};
use crate::attachments::ResolvedPromptAttachment;
use crate::auto_approve::{
    AutoApproveConfig, AutoApproveManager, AutoApproveVerdict, evaluate_auto_approve,
};
use crate::coding_agents::ModelDiscoverySource;
use crate::model_catalog::{
    DEFAULT_MODEL_DISCOVERY_TIMEOUT, discover_antigravity_models, discover_opencode_models,
    merge_model_lists, parse_cursor_available_models,
};
use crate::models::{AgentType, CoreError, PromptAttachment};
use crate::questions::AskQuestionItem;

const DEFAULT_APP_DATA_DIR: &str = "antigravity";
const ACP_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const ACP_PROMPT_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);
const ACP_SESSION_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const ACP_CLOSING_WAIT_POLL_INTERVAL: Duration = Duration::from_millis(50);
const RPC_ERR_METHOD_NOT_FOUND: i64 = -32601;
const RPC_ERR_INVALID_PARAMS: i64 = -32602;
const CLINE_SESSION_PREFIX: &str = "cline-";
const CURSOR_SESSION_PREFIX: &str = "cursor-";
const DEVIN_SESSION_PREFIX: &str = "devin-";
const OPENCODE_SESSION_PREFIX: &str = "opencode-";
const CODEX_SESSION_PREFIX: &str = "codex-";
const CLINE_MISSING_BINARY_MESSAGE: &str =
    "Cline CLI not found. Install with `npm install -g cline` and run `cline auth`.";
const CLINE_INCOMPATIBLE_PROTOCOL_MESSAGE: &str = "Cline CLI is not ACP-compatible";
const CLINE_AUTH_REQUIRED_MESSAGE: &str =
    "Cline is not signed in. Run `cline auth` in Terminal and try again.";
const CURSOR_MISSING_BINARY_MESSAGE: &str =
    "Grok Build/Cursor CLI not found. Install `grok` (or `cursor-agent`) and run `grok login`.";
const CURSOR_INCOMPATIBLE_PROTOCOL_MESSAGE: &str = "Grok Build/Cursor CLI is not ACP-compatible";
const CURSOR_AUTH_REQUIRED_MESSAGE: &str = "Grok Build is not signed in. Run `grok login` (or `cursor-agent login`) in Terminal and try again.";
const DEVIN_MISSING_BINARY_MESSAGE: &str =
    "Devin CLI not found. Install `devin` and run `devin auth login`.";
const DEVIN_INCOMPATIBLE_PROTOCOL_MESSAGE: &str = "Devin CLI is not ACP-compatible";
const DEVIN_AUTH_REQUIRED_MESSAGE: &str =
    "Devin is not signed in. Run `devin auth login` in Terminal and try again.";
const OPENCODE_MISSING_BINARY_MESSAGE: &str =
    "OpenCode CLI not found. Install `opencode` and run `opencode auth login`.";
const OPENCODE_INCOMPATIBLE_PROTOCOL_MESSAGE: &str = "OpenCode CLI is not ACP-compatible";
const OPENCODE_AUTH_REQUIRED_MESSAGE: &str =
    "OpenCode is not signed in. Run `opencode auth login` in Terminal and try again.";

/// Configuration for [`AcpManager`].
#[derive(Clone)]
pub struct AcpConfig {
    pub binary_path: Option<PathBuf>,
    pub home_dir: Option<PathBuf>,
    pub app_data_dir: String,
    pub disable_sandbox: bool,
    pub starter: Arc<dyn AcpStarter>,
    pub agent_type: AgentType,
}

impl fmt::Debug for AcpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcpConfig")
            .field("binary_path", &self.binary_path)
            .field("home_dir", &self.home_dir)
            .field("app_data_dir", &self.app_data_dir)
            .field("disable_sandbox", &self.disable_sandbox)
            .field("agent_type", &self.agent_type)
            .finish_non_exhaustive()
    }
}

impl AcpConfig {
    /// Builds the default Antigravity ACP configuration, resolving `agy` from
    /// `home_dir` (`~/.local/bin/agy`), `PATH`, and standard macOS install locations.
    pub fn default_antigravity(home_dir: Option<&Path>) -> Self {
        Self {
            binary_path: resolve_agy_binary(home_dir, std::env::var_os("PATH").as_deref()),
            home_dir: home_dir.map(Path::to_path_buf),
            app_data_dir: DEFAULT_APP_DATA_DIR.to_string(),
            disable_sandbox: false,
            starter: Arc::new(DefaultAcpStarter),
            agent_type: AgentType::Antigravity,
        }
    }

    /// Builds the default Cline ACP configuration (`cline --acp`), resolving `cline` from
    /// `home_dir` (`~/.local/bin/cline`), `PATH`, and standard macOS install locations.
    pub fn default_cline(home_dir: Option<&Path>) -> Self {
        Self {
            binary_path: resolve_cline_binary(home_dir, std::env::var_os("PATH").as_deref()),
            home_dir: home_dir.map(Path::to_path_buf),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter: Arc::new(DefaultAcpStarter),
            agent_type: AgentType::Cline,
        }
    }

    /// Builds the default Grok Build (Cursor) ACP configuration, resolving `grok` or
    /// `cursor-agent` from `home_dir`, `PATH`, and standard macOS install locations.
    pub fn default_cursor(home_dir: Option<&Path>) -> Self {
        Self {
            binary_path: resolve_cursor_binary(home_dir, std::env::var_os("PATH").as_deref()),
            home_dir: home_dir.map(Path::to_path_buf),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter: Arc::new(DefaultAcpStarter),
            agent_type: AgentType::Cursor,
        }
    }

    /// Builds the default Devin ACP configuration, resolving `devin` from `home_dir`,
    /// `PATH`, and standard macOS install locations.
    pub fn default_devin(home_dir: Option<&Path>) -> Self {
        Self {
            binary_path: resolve_devin_binary(home_dir, std::env::var_os("PATH").as_deref()),
            home_dir: home_dir.map(Path::to_path_buf),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter: Arc::new(DefaultAcpStarter),
            agent_type: AgentType::Devin,
        }
    }

    /// Builds the default OpenCode ACP configuration (`opencode acp`), resolving
    /// `opencode` from `home_dir`, `PATH`, and standard macOS install locations.
    pub fn default_opencode(home_dir: Option<&Path>) -> Self {
        Self {
            binary_path: resolve_opencode_binary(home_dir, std::env::var_os("PATH").as_deref()),
            home_dir: home_dir.map(Path::to_path_buf),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter: Arc::new(DefaultAcpStarter),
            agent_type: AgentType::OpenCode,
        }
    }

    /// Returns the CLI arguments used to start the ACP subprocess for this agent.
    pub fn acp_args(&self) -> Vec<String> {
        match self.agent_type {
            AgentType::Cline => vec!["--acp".to_string()],
            AgentType::Cursor => self
                .binary_path
                .as_deref()
                .map(build_cursor_acp_args)
                .unwrap_or_else(|| vec!["acp".to_string()]),
            AgentType::Devin => build_devin_acp_args(),
            AgentType::OpenCode => build_opencode_acp_args(),
            _ => build_acp_args(&self.app_data_dir, self.disable_sandbox),
        }
    }

    /// Returns extra environment variables passed to the ACP subprocess for this agent.
    pub fn extra_env(&self) -> Vec<(String, String)> {
        match self.agent_type {
            AgentType::Cursor => vec![("NO_OPEN_BROWSER".to_string(), "1".to_string())],
            _ => Vec::new(),
        }
    }

    /// Returns whether prompt blocks can include raster image attachments.
    pub fn supports_images(&self) -> bool {
        self.agent_type != AgentType::Cline
    }

    /// Returns whether the agent requires `session/set_config_option auto_approve=false`.
    pub fn forces_auto_approve_off(&self) -> bool {
        self.agent_type == AgentType::Cline
    }

    /// Returns whether model selection uses `session/set_config_option configId:\"model\"`.
    pub fn uses_config_option_model(&self) -> bool {
        matches!(
            self.agent_type,
            AgentType::Cline | AgentType::Cursor | AgentType::Devin | AgentType::OpenCode
        )
    }

    /// Returns the app-facing session id prefix for this agent (if any).
    pub fn session_id_prefix(&self) -> Option<&'static str> {
        match self.agent_type {
            AgentType::Cline => Some(CLINE_SESSION_PREFIX),
            AgentType::Cursor => Some(CURSOR_SESSION_PREFIX),
            AgentType::Devin => Some(DEVIN_SESSION_PREFIX),
            AgentType::OpenCode => Some(OPENCODE_SESSION_PREFIX),
            _ => None,
        }
    }
}

/// Asynchronous events emitted by [`AcpManager`] for UI and state synchronization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "kind",
    content = "data",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AcpEvent {
    SessionCreated {
        session_id: String,
        workspace_path: String,
        project_name: String,
        prompt: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<PromptAttachment>,
    },
    SessionCreateFailed {
        workspace_path: String,
        prompt: String,
        error: String,
    },
    TurnStarted {
        session_id: String,
        prompt: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<PromptAttachment>,
    },
    Update {
        session_id: String,
        kind: AcpUpdateKind,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<AcpToolUpdate>,
    },
    PermissionRequested(PendingPermissionInfo),
    PermissionResolved {
        perm_id: String,
        session_id: String,
    },
    TurnCompleted {
        session_id: String,
        cancelled: bool,
        error: Option<String>,
    },
    ModelsDiscovered {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_type: Option<AgentType>,
        session_id: Option<String>,
        models: Vec<AgentModelInfo>,
        current_model_id: Option<String>,
    },
    ContextUsageUpdated {
        session_id: String,
        usage: crate::context_usage::SessionContextUsage,
    },
    ProcessExited {
        reason: String,
    },
}

#[derive(Clone)]
struct ManagedProcess {
    seq: u64,
    proc: Arc<AcpProcess>,
}

struct ActiveTurn {
    turn_id: u64,
    cancel_flag: Arc<AtomicBool>,
}

struct PendingPermission {
    proc_seq: u64,
    proc: Arc<AcpProcess>,
    req_id: Value,
    session_id: String,
    parent_session_id: Option<String>,
    tool_name: String,
    questions: Vec<AskQuestionItem>,
    allow_option_id: String,
    deny_option_id: String,
}

#[derive(Default)]
struct ManagerState {
    closed: bool,
    proc: Option<ManagedProcess>,
    initializing_proc: Option<ManagedProcess>,
    loaded_sessions: HashSet<String>,
    closing_sessions: HashSet<String>,
    session_models: HashMap<String, String>,
    session_model_catalogs: HashMap<String, Vec<String>>,
    cached_models: Vec<AgentModelInfo>,
    session_projects: HashMap<String, String>,
    active_turns: HashMap<String, ActiveTurn>,
    startup_cancels: HashMap<u64, Arc<AtomicBool>>,
    pending_permissions: HashMap<String, PendingPermission>,
    last_activity_at: Option<Instant>,
    worker_handles: Vec<JoinHandle<()>>,
}

fn is_state_idle(state: &ManagerState) -> bool {
    state.proc.is_some()
        && state.initializing_proc.is_none()
        && state.active_turns.is_empty()
        && state.pending_permissions.is_empty()
        && state.closing_sessions.is_empty()
        && state.startup_cancels.is_empty()
}

struct ManagerInner {
    cfg: AcpConfig,
    auto_approve: Option<Arc<AutoApproveManager>>,
    // Strict lock ordering: always acquire `subagent_resolver` -> `auto_approve` -> `init_mu` -> `state` -> `subscribers`.
    // Never hold `subagent_resolver` while invoking the resolver callback or locking `state`.
    subagent_resolver: Mutex<Option<SubagentParentResolver>>,
    // Strict leaf lock: never acquire `state` or `init_mu` and never invoke callbacks while held.
    subscribers: Mutex<Vec<mpsc::Sender<AcpEvent>>>,
    // Serializes subprocess spawning and `initialize` so concurrent turns share one `agy acp` child.
    init_mu: Mutex<()>,
    shutting_down: AtomicBool,
    next_seq: AtomicU64,
    state: Mutex<ManagerState>,
    closing_cv: Condvar,
}

impl ManagerInner {
    /// Translates an app-facing session id (`<prefix><base>`) to the ACP wire id.
    fn to_wire_session_id(&self, app_session_id: &str) -> String {
        if let Some(prefix) = self.cfg.session_id_prefix() {
            app_session_id
                .strip_prefix(prefix)
                .unwrap_or(app_session_id)
                .to_string()
        } else {
            app_session_id.to_string()
        }
    }

    /// Translates an ACP wire session id to the app-facing session id.
    fn to_app_session_id(&self, wire_session_id: &str) -> String {
        if let Some(prefix) = self.cfg.session_id_prefix() {
            if wire_session_id.starts_with(prefix) {
                wire_session_id.to_string()
            } else {
                format!("{prefix}{wire_session_id}")
            }
        } else {
            wire_session_id.to_string()
        }
    }

    /// Maps an agent error text into a user-facing message for that agent.
    fn map_agent_error_text(&self, detail: &str) -> String {
        if !matches!(
            self.cfg.agent_type,
            AgentType::Cline | AgentType::Cursor | AgentType::Devin | AgentType::OpenCode
        ) {
            return detail.to_string();
        }
        let lower = detail.to_ascii_lowercase();
        let is_auth = lower.contains("authrequired")
            || lower.contains("not logged in")
            || lower.contains("please log in")
            || lower.contains("/login")
            || (self.cfg.agent_type == AgentType::Devin && lower.contains("-32000"))
            || (self.cfg.agent_type == AgentType::OpenCode
                && (lower.contains("auth login")
                    || lower.contains("not authenticated")
                    || lower.contains("unauthorized")));
        if is_auth {
            let message = match self.cfg.agent_type {
                AgentType::Cline => CLINE_AUTH_REQUIRED_MESSAGE,
                AgentType::Cursor => CURSOR_AUTH_REQUIRED_MESSAGE,
                AgentType::Devin => DEVIN_AUTH_REQUIRED_MESSAGE,
                AgentType::OpenCode => OPENCODE_AUTH_REQUIRED_MESSAGE,
                _ => return detail.to_string(),
            };
            return message.to_string();
        }
        detail.to_string()
    }

    /// Maps an `initialize` failure into a user-facing message for this agent.
    fn map_init_error_text(&self, detail: &str) -> String {
        let mapped = self.map_agent_error_text(detail);
        if mapped != detail {
            return mapped;
        }
        match self.cfg.agent_type {
            AgentType::Cline => format!("{CLINE_INCOMPATIBLE_PROTOCOL_MESSAGE}: {detail}"),
            AgentType::Cursor => format!("{CURSOR_INCOMPATIBLE_PROTOCOL_MESSAGE}: {detail}"),
            AgentType::Devin => format!("{DEVIN_INCOMPATIBLE_PROTOCOL_MESSAGE}: {detail}"),
            AgentType::OpenCode => format!("{OPENCODE_INCOMPATIBLE_PROTOCOL_MESSAGE}: {detail}"),
            _ => format!("acp initialize: {detail}"),
        }
    }

    fn emit_event(&self, event: AcpEvent) {
        let mut subs = lock_unpoisoned(&self.subscribers);
        subs.retain(|tx| tx.send(event.clone()).is_ok());
    }
}

/// Parent session attribution resolved for an incoming subagent permission request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSubagentParent {
    pub parent_session_id: String,
    pub subagent_name: String,
}

/// Callback resolving a subagent `session_id` to its root parent session and display name.
pub type SubagentParentResolver = Arc<dyn Fn(&str) -> Option<ResolvedSubagentParent> + Send + Sync>;

/// Callback invoked on the session startup worker after `session/new` succeeds and registers,
/// outside the internal state lock and before [`AcpEvent::SessionCreated`] is emitted.
pub type SessionCreatedCallback = Box<dyn FnOnce(&str) + Send>;

/// Callback invoked on the session startup worker when session creation/registration fails,
/// outside the internal state lock.
pub type SessionCreateFailedCallback = Box<dyn FnOnce(String) + Send>;

/// Optional overrides and lifecycle callback for [`AcpManager::start_session_with_options`].
#[derive(Default)]
pub struct StartSessionOptions {
    pub model: Option<String>,
    pub dispatched_prompt: Option<String>,
    pub attachments: Vec<ResolvedPromptAttachment>,
    pub on_created: Option<SessionCreatedCallback>,
    pub on_create_failed: Option<SessionCreateFailedCallback>,
    /// When `true`, suppresses global `AcpEvent::SessionCreateFailed` emission so
    /// peer startup failures do not disturb `new_session_draft` UI state.
    pub suppress_create_failed_event: bool,
}

impl fmt::Debug for StartSessionOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StartSessionOptions")
            .field("model", &self.model)
            .field("has_dispatched_prompt", &self.dispatched_prompt.is_some())
            .field("attachments", &self.attachments.len())
            .field("has_on_created", &self.on_created.is_some())
            .field("has_on_create_failed", &self.on_create_failed.is_some())
            .field(
                "suppress_create_failed_event",
                &self.suppress_create_failed_event,
            )
            .finish()
    }
}

/// Optional overrides for [`AcpManager::send_prompt_with_options`].
#[derive(Debug, Clone, Default)]
pub struct SendPromptOptions {
    pub model: Option<String>,
    pub dispatched_prompt: Option<String>,
    pub attachments: Vec<ResolvedPromptAttachment>,
}

/// Lifecycle, session dispatch, and permission coordinator for a lazy `agy acp` subprocess.
pub struct AcpManager {
    inner: Arc<ManagerInner>,
}

impl fmt::Debug for AcpManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcpManager")
            .field(
                "shutting_down",
                &self.inner.shutting_down.load(Ordering::Acquire),
            )
            .finish_non_exhaustive()
    }
}

impl AcpManager {
    /// Creates a new [`AcpManager`] and its asynchronous [`AcpEvent`] receiver.
    ///
    /// The `agy acp` subprocess is spawned lazily on the first session or prompt dispatch.
    pub fn new(cfg: AcpConfig) -> (Self, mpsc::Receiver<AcpEvent>) {
        Self::with_auto_approve(cfg, None)
    }

    /// Creates a new [`AcpManager`] optionally wired to a shared [`AutoApproveManager`].
    pub fn with_auto_approve(
        cfg: AcpConfig,
        auto_approve: Option<Arc<AutoApproveManager>>,
    ) -> (Self, mpsc::Receiver<AcpEvent>) {
        let (event_tx, event_rx) = mpsc::channel();
        let inner = Arc::new(ManagerInner {
            cfg,
            auto_approve,
            subagent_resolver: Mutex::new(None),
            subscribers: Mutex::new(vec![event_tx]),
            init_mu: Mutex::new(()),
            shutting_down: AtomicBool::new(false),
            next_seq: AtomicU64::new(1),
            state: Mutex::new(ManagerState::default()),
            closing_cv: Condvar::new(),
        });
        (Self { inner }, event_rx)
    }

    /// Registers a resolver mapping subagent `session_id`s to their root parent session
    /// and display name for turn liveness, auto-approve inheritance, and cancellation routing.
    pub fn set_subagent_resolver(&self, resolver: SubagentParentResolver) {
        *lock_unpoisoned(&self.inner.subagent_resolver) = Some(resolver);
    }

    /// Subscribes an additional receiver to the [`AcpEvent`] stream.
    ///
    /// Returns an immediately closed receiver if the manager has already shut down.
    pub fn subscribe(&self) -> mpsc::Receiver<AcpEvent> {
        let mut subs = lock_unpoisoned(&self.inner.subscribers);
        let (tx, rx) = mpsc::channel();
        if !self.inner.shutting_down.load(Ordering::Acquire) {
            subs.push(tx);
        }
        rx
    }

    /// Validates `workspace_path` and `prompt` synchronously, then spawns a worker thread
    /// to initialize `agy acp`, create a new session via `session/new`, and run `session/prompt`.
    pub fn start_session(&self, workspace_path: String, prompt: String) -> Result<(), CoreError> {
        self.start_session_with_options(workspace_path, prompt, StartSessionOptions::default())
    }

    /// Validates `workspace_path` and `prompt` synchronously, then spawns a worker thread
    /// to initialize `agy acp`, create a new session via `session/new`, apply `model` when
    /// requested via `session/set_model`, and run `session/prompt`.
    pub fn start_session_with_model(
        &self,
        workspace_path: String,
        prompt: String,
        model: Option<String>,
    ) -> Result<(), CoreError> {
        self.start_session_with_options(
            workspace_path,
            prompt,
            StartSessionOptions {
                model,
                ..Default::default()
            },
        )
    }

    /// Validates `workspace_path` and `prompt` synchronously, then spawns a worker thread
    /// to initialize `agy acp`, create a new session via `session/new`, invoke
    /// `options.on_created` outside the internal state lock before emitting
    /// [`AcpEvent::SessionCreated`], apply `options.model`, and dispatch
    /// `options.dispatched_prompt` (falling back to `prompt`).
    pub fn start_session_with_options(
        &self,
        workspace_path: String,
        prompt: String,
        options: StartSessionOptions,
    ) -> Result<(), CoreError> {
        let trimmed_ws = workspace_path.trim().to_string();
        if trimmed_ws.is_empty() {
            return Err(CoreError::Acp(
                "workspace path must not be empty".to_string(),
            ));
        }
        if prompt.trim().is_empty() && options.attachments.is_empty() {
            return Err(CoreError::Acp("prompt must not be empty".to_string()));
        }
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(CoreError::Acp("acp manager closed".to_string()));
        }

        if !self.inner.cfg.supports_images()
            && options.attachments.iter().any(|a| a.attachment.is_image)
        {
            return Err(CoreError::Acp(format!(
                "{CLINE_IMAGE_UNSUPPORTED_CODE}: Cline only supports text files, not images."
            )));
        }

        // Pre-build the ACP prompt blocks synchronously so missing/corrupt
        // attachment files fail fast BEFORE registering `startup_cancels` or
        // spawning the session worker.
        let effective_prompt = options
            .dispatched_prompt
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(prompt.as_str());
        let prompt_blocks = if self.inner.cfg.supports_images() {
            build_acp_prompt_blocks(effective_prompt, &options.attachments)?
        } else {
            build_cline_prompt_blocks(effective_prompt, &options.attachments)?
        };

        let startup_id = self.inner.next_seq.fetch_add(1, Ordering::Relaxed);
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let worker_inner = Arc::clone(&self.inner);

        let mut state = lock_unpoisoned(&self.inner.state);
        if state.closed || self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(CoreError::Acp("acp manager closed".to_string()));
        }
        state
            .startup_cancels
            .insert(startup_id, Arc::clone(&cancel_flag));

        let ws_for_worker = trimmed_ws;
        let prompt_for_worker = prompt;
        let cancel_for_worker = Arc::clone(&cancel_flag);
        let spawn_res = spawn_worker_into_state(&mut state, "acp-start-session", move || {
            run_start_session_worker(
                worker_inner,
                startup_id,
                ws_for_worker,
                prompt_for_worker,
                options,
                prompt_blocks,
                cancel_for_worker,
            );
        });
        if let Err(err) = spawn_res {
            state.startup_cancels.remove(&startup_id);
            return Err(err);
        }
        Ok(())
    }

    /// Validates `session_id` and `prompt`, rejects concurrent active turns for the same
    /// session, emits [`AcpEvent::TurnStarted`], and dispatches `session/load` (when needed)
    /// followed by `session/prompt` on a background worker thread.
    pub fn send_prompt(
        &self,
        session_id: String,
        workspace_path: String,
        prompt: String,
    ) -> Result<(), CoreError> {
        self.send_prompt_with_model(session_id, workspace_path, prompt, None)
    }

    /// Validates `session_id` and `prompt`, rejects concurrent active turns for the same
    /// session, emits [`AcpEvent::TurnStarted`], and dispatches `session/load` (when needed),
    /// `session/set_model` (when `model` differs from the tracked session model), and
    /// `session/prompt` on a background worker thread.
    pub fn send_prompt_with_model(
        &self,
        session_id: String,
        workspace_path: String,
        prompt: String,
        model: Option<String>,
    ) -> Result<(), CoreError> {
        self.send_prompt_with_options(
            session_id,
            workspace_path,
            prompt,
            SendPromptOptions {
                model,
                dispatched_prompt: None,
                attachments: Vec::new(),
            },
        )
    }

    /// Validates `session_id` and `prompt`, rejects concurrent active turns for the same
    /// session, emits [`AcpEvent::TurnStarted`] with the clean display `prompt`, and dispatches
    /// `session/load` (when needed), `session/set_model` (when `options.model` differs from
    /// the tracked session model), and `session/prompt` using `options.dispatched_prompt`
    /// (falling back to `prompt`).
    pub fn send_prompt_with_options(
        &self,
        session_id: String,
        workspace_path: String,
        prompt: String,
        options: SendPromptOptions,
    ) -> Result<(), CoreError> {
        let sid = session_id.trim().to_string();
        if sid.is_empty() {
            return Err(CoreError::Acp("session_id must not be empty".to_string()));
        }
        if prompt.trim().is_empty() && options.attachments.is_empty() {
            return Err(CoreError::Acp("prompt must not be empty".to_string()));
        }
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(CoreError::Acp("acp manager closed".to_string()));
        }

        if !self.inner.cfg.supports_images()
            && options.attachments.iter().any(|a| a.attachment.is_image)
        {
            return Err(CoreError::Acp(format!(
                "{CLINE_IMAGE_UNSUPPORTED_CODE}: Cline only supports text files, not images."
            )));
        }

        // Pre-build the ACP prompt blocks synchronously so missing/corrupt
        // attachment files fail fast BEFORE claiming `active_turns` or
        // emitting `TurnStarted`.
        let effective_prompt = options
            .dispatched_prompt
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(prompt.as_str());
        let prompt_blocks = if self.inner.cfg.supports_images() {
            build_acp_prompt_blocks(effective_prompt, &options.attachments)?
        } else {
            build_cline_prompt_blocks(effective_prompt, &options.attachments)?
        };
        let event_attachments = attachment_metadata(&options.attachments);

        let trimmed_ws = workspace_path.trim().to_string();
        let turn_id = self.inner.next_seq.fetch_add(1, Ordering::Relaxed);
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let worker_inner = Arc::clone(&self.inner);

        let mut state = lock_unpoisoned(&self.inner.state);
        if state.closed || self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(CoreError::Acp("acp manager closed".to_string()));
        }
        if state.active_turns.contains_key(&sid) {
            return Err(CoreError::Acp(format!(
                "session `{sid}` already has an active turn"
            )));
        }

        if !trimmed_ws.is_empty() {
            state
                .session_projects
                .insert(sid.clone(), project_name_from_workspace(&trimmed_ws));
        }
        state.active_turns.insert(
            sid.clone(),
            ActiveTurn {
                turn_id,
                cancel_flag: Arc::clone(&cancel_flag),
            },
        );
        state.last_activity_at = Some(Instant::now());
        // Emit TurnStarted before spawning the worker so it always precedes TurnCompleted.
        self.inner.emit_event(AcpEvent::TurnStarted {
            session_id: sid.clone(),
            prompt: prompt.clone(),
            attachments: event_attachments,
        });

        let sid_for_worker = sid.clone();
        let cancel_for_worker = Arc::clone(&cancel_flag);
        let spawn_res = spawn_worker_into_state(&mut state, "acp-send-prompt", move || {
            run_send_prompt_worker(
                worker_inner,
                sid_for_worker,
                trimmed_ws,
                options,
                prompt_blocks,
                turn_id,
                cancel_for_worker,
            );
        });
        if let Err(err) = spawn_res {
            state.active_turns.remove(&sid);
            drop(state);
            self.inner.emit_event(AcpEvent::TurnCompleted {
                session_id: sid,
                cancelled: false,
                error: Some(err.to_string()),
            });
            return Err(err);
        }
        Ok(())
    }

    /// Returns this manager's agent identity.
    pub fn agent_type(&self) -> AgentType {
        self.inner.cfg.agent_type.clone()
    }

    /// Returns `true` when this manager currently holds a pending permission `perm_id`.
    pub fn owns_permission(&self, perm_id: &str) -> bool {
        let pid = perm_id.trim();
        if pid.is_empty() {
            return false;
        }
        lock_unpoisoned(&self.inner.state)
            .pending_permissions
            .contains_key(pid)
    }

    /// Returns `true` when this manager's agent owns `session_id` (by id prefix).
    pub fn owns_session(&self, session_id: &str) -> bool {
        let id = session_id.trim();
        match self.inner.cfg.session_id_prefix() {
            Some(prefix) => id.starts_with(prefix),
            None => {
                !id.starts_with(CLINE_SESSION_PREFIX)
                    && !id.starts_with(CURSOR_SESSION_PREFIX)
                    && !id.starts_with(DEVIN_SESSION_PREFIX)
                    && !id.starts_with(OPENCODE_SESSION_PREFIX)
                    && !id.starts_with(CODEX_SESSION_PREFIX)
            }
        }
    }

    /// Cancels an active turn for `session_id`, sends a `session/cancel` notification if the
    /// subprocess is alive, and cancels all pending permission requests for that session.
    pub fn cancel_session(&self, session_id: &str) -> Result<(), CoreError> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Err(CoreError::Acp("session_id must not be empty".to_string()));
        }

        let (proc, to_cancel) = {
            let mut state = lock_unpoisoned(&self.inner.state);
            if state.closed || self.inner.shutting_down.load(Ordering::Acquire) {
                return Err(CoreError::Acp("acp manager closed".to_string()));
            }
            if let Some(turn) = state.active_turns.get(sid) {
                turn.cancel_flag.store(true, Ordering::Release);
            }
            self.inner.closing_cv.notify_all();
            let proc = state.proc.as_ref().map(|mp| Arc::clone(&mp.proc));
            let to_cancel = drain_session_permissions(&mut state, sid);
            (proc, to_cancel)
        };

        cancel_and_emit_permissions(&self.inner, to_cancel);
        if let Some(proc) = proc
            && !proc.is_closed()
        {
            let wire_sid = self.inner.to_wire_session_id(sid);
            let _ = proc.notify("session/cancel", build_session_cancel_params(&wire_sid));
        }
        Ok(())
    }

    /// Evicts cached process state for an idle session so its next turn reloads with
    /// up-to-date workspace metadata, and sends a best-effort `session/close` RPC.
    pub fn invalidate_idle_session(&self, session_id: &str) -> Result<(), CoreError> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Err(CoreError::Acp("session_id must not be empty".to_string()));
        }
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(CoreError::Acp("acp manager closed".to_string()));
        }

        let proc_to_close = {
            let mut state = wait_while_session_closing(&self.inner, sid, None)?;
            if state.active_turns.contains_key(sid) {
                return Err(CoreError::Acp(format!(
                    "session `{sid}` already has an active turn"
                )));
            }
            if state.pending_permissions.values().any(|perm| {
                perm.session_id == sid || perm.parent_session_id.as_deref() == Some(sid)
            }) {
                return Err(CoreError::Acp(format!(
                    "session `{sid}` has pending permissions"
                )));
            }

            let was_loaded = state.loaded_sessions.remove(sid);
            state.session_models.remove(sid);
            state.session_model_catalogs.remove(sid);
            state.session_projects.remove(sid);

            let proc_to_close = if was_loaded {
                state
                    .proc
                    .as_ref()
                    .map(|mp| Arc::clone(&mp.proc))
                    .filter(|proc| !proc.is_closed())
            } else {
                None
            };

            if proc_to_close.is_some() {
                state.closing_sessions.insert(sid.to_string());
            }
            proc_to_close
        };

        if let Some(proc) = proc_to_close {
            let _closing_guard = ClosingSessionGuard {
                inner: &self.inner,
                session_id: sid.to_string(),
            };
            let cancel_flag = AtomicBool::new(false);
            let wire_sid = self.inner.to_wire_session_id(sid);
            let _ = proc.call_with_cancel(
                "session/close",
                json!({ "sessionId": wire_sid }),
                &cancel_flag,
                ACP_SESSION_CLOSE_TIMEOUT,
            );
        }

        Ok(())
    }

    /// Responds to a pending `session/request_permission` prompt and emits [`AcpEvent::PermissionResolved`].
    pub fn decide_permission(&self, perm_id: &str, allow: bool) -> Result<(), CoreError> {
        let pid = perm_id.trim();
        if pid.is_empty() {
            return Err(CoreError::Acp(
                "permission id must not be empty".to_string(),
            ));
        }

        let perm = {
            let mut state = lock_unpoisoned(&self.inner.state);
            if state.closed || self.inner.shutting_down.load(Ordering::Acquire) {
                return Err(CoreError::Acp("acp manager closed".to_string()));
            }
            state.pending_permissions.remove(pid).ok_or_else(|| {
                CoreError::Acp(format!(
                    "acp permission `{pid}` not found or already resolved"
                ))
            })?
        };

        let chosen_option = if allow {
            perm.allow_option_id.trim()
        } else {
            perm.deny_option_id.trim()
        };
        let payload = if chosen_option.is_empty() {
            build_permission_cancelled_result()
        } else {
            build_permission_selected_result(chosen_option)
        };

        let write_res = perm.proc.respond_result(perm.req_id, payload);
        self.inner.emit_event(AcpEvent::PermissionResolved {
            perm_id: pid.to_string(),
            session_id: perm.session_id,
        });
        write_res
    }

    /// Evaluates queued ACP permissions against `cfg` and immediately approves eligible ones.
    ///
    /// Returns the number of permissions auto-approved during this sweep.
    pub fn sweep_auto_approve_pending(
        &self,
        cfg: &AutoApproveConfig,
        session_projects: &HashMap<String, String>,
    ) -> usize {
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return 0;
        }

        let to_approve: Vec<(String, PendingPermission)> = {
            let mut state = lock_unpoisoned(&self.inner.state);
            if state.closed || self.inner.shutting_down.load(Ordering::Acquire) {
                return 0;
            }
            let mut matching_ids: Vec<String> = state
                .pending_permissions
                .iter()
                .filter(|&(_, perm)| {
                    let effective_sid = perm
                        .parent_session_id
                        .as_deref()
                        .unwrap_or(&perm.session_id);
                    let project_name = session_projects
                        .get(effective_sid)
                        .map(String::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            session_projects
                                .get(&perm.session_id)
                                .map(String::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        })
                        .or_else(|| {
                            state
                                .session_projects
                                .get(effective_sid)
                                .map(String::as_str)
                        })
                        .or_else(|| {
                            state
                                .session_projects
                                .get(&perm.session_id)
                                .map(String::as_str)
                        });
                    resolve_auto_approve_option_id(
                        cfg,
                        effective_sid,
                        project_name,
                        &perm.tool_name,
                        &perm.questions,
                        &perm.allow_option_id,
                    )
                    .is_some()
                })
                .map(|(pid, _)| pid.clone())
                .collect();
            matching_ids.sort();

            let mut drained = Vec::with_capacity(matching_ids.len());
            for pid in matching_ids {
                if let Some(perm) = state.pending_permissions.remove(&pid) {
                    drained.push((pid, perm));
                }
            }
            drained
        };

        let count = to_approve.len();
        for (perm_id, perm) in to_approve {
            if !perm.proc.is_closed() {
                let _ = perm.proc.respond_result(
                    perm.req_id,
                    build_permission_selected_result(perm.allow_option_id.trim()),
                );
            }
            self.inner.emit_event(AcpEvent::PermissionResolved {
                perm_id,
                session_id: perm.session_id,
            });
        }
        count
    }

    /// Returns the resolved CLI binary path for this agent, if configured.
    pub fn binary_path(&self) -> Option<&Path> {
        self.inner.cfg.binary_path.as_deref()
    }

    /// Returns a copy of the latest discovered model catalog cached by this manager.
    pub fn cached_models(&self) -> Vec<AgentModelInfo> {
        lock_unpoisoned(&self.inner.state).cached_models.clone()
    }

    /// Queries the backing CLI/ACP agent for its available model catalog without
    /// emitting duplicate `ModelsDiscovered` events (`AgentRuntime::refresh_models`
    /// coordinates catalog merges and event broadcast).
    pub fn discover_models(
        &self,
        probe_workspace: Option<&str>,
    ) -> Result<Vec<AgentModelInfo>, CoreError> {
        self.discover_models_detailed(probe_workspace)
            .map(|(models, _, _)| models)
    }

    /// Probes available models via ACP `session/new` without sending any prompt,
    /// emitting `SessionCreated`, or inserting into `loaded_sessions` / `active_turns`.
    fn probe_models_via_acp_session_new(
        &self,
        workspace_path: &str,
        cancel: &AtomicBool,
    ) -> Result<(Vec<AgentModelInfo>, Option<String>), CoreError> {
        let managed = ensure_process(&self.inner, cancel)?;
        let res = managed
            .proc
            .call_with_cancel(
                "session/new",
                build_session_new_params(workspace_path),
                cancel,
                DEFAULT_MODEL_DISCOVERY_TIMEOUT,
            )
            .map_err(|err| {
                CoreError::Acp(
                    self.inner
                        .map_agent_error_text(&format!("acp session/new probe: {err}")),
                )
            })?;
        let wire_sid = res
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if self.inner.cfg.forces_auto_approve_off()
            && config_option_is_true(&res, "auto_approve")
            && let Some(sid) = wire_sid.as_deref()
        {
            let _ = managed.proc.call_with_cancel(
                "session/set_config_option",
                build_session_set_config_option_params(sid, "auto_approve", Value::Bool(false)),
                cancel,
                DEFAULT_MODEL_DISCOVERY_TIMEOUT,
            );
        }
        if let Some(sid) = wire_sid.as_deref() {
            let _ = enforce_devin_safe_mode(&self.inner, &managed, sid, &res, cancel);
        }
        let models = parse_acp_models(&res).models;
        let app_sid = wire_sid.map(|sid| self.inner.to_app_session_id(&sid));
        Ok((models, app_sid))
    }

    /// Queries available models and reports both the [`ModelDiscoverySource`] and any
    /// probed app-level session id (so callers can tombstone Antigravity probes).
    pub fn discover_models_detailed(
        &self,
        probe_workspace: Option<&str>,
    ) -> Result<(Vec<AgentModelInfo>, ModelDiscoverySource, Option<String>), CoreError> {
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(CoreError::Acp("acp manager closed".to_string()));
        }
        let Some(binary_path) = self.inner.cfg.binary_path.as_deref() else {
            return Err(CoreError::Acp("CLI binary not found".to_string()));
        };
        let cancel = AtomicBool::new(false);
        let trimmed_ws = probe_workspace.map(str::trim).filter(|s| !s.is_empty());

        match self.inner.cfg.agent_type {
            AgentType::Antigravity => {
                let primary_err = match discover_antigravity_models(
                    Some(binary_path),
                    DEFAULT_MODEL_DISCOVERY_TIMEOUT,
                ) {
                    Ok(models) if !models.is_empty() => {
                        let mut state = lock_unpoisoned(&self.inner.state);
                        let merged = merge_model_lists(&models, &state.cached_models);
                        state.cached_models = merged.clone();
                        return Ok((merged, ModelDiscoverySource::Cli, None));
                    }
                    Ok(_) => CoreError::Acp("agy models returned no models".to_string()),
                    Err(err) => err,
                };
                if let Some(ws) = trimmed_ws {
                    match self.probe_models_via_acp_session_new(ws, &cancel) {
                        Ok((models, probed_sid)) if !models.is_empty() => {
                            let mut state = lock_unpoisoned(&self.inner.state);
                            let merged = merge_model_lists(&models, &state.cached_models);
                            state.cached_models = merged.clone();
                            return Ok((merged, ModelDiscoverySource::AcpSessionProbe, probed_sid));
                        }
                        Ok((_, probed_sid)) => {
                            return Err(CoreError::Acp(format!(
                                "{primary_err}; acp probe returned no models{}",
                                probed_sid
                                    .as_deref()
                                    .map(|s| format!(" (session {s})"))
                                    .unwrap_or_default()
                            )));
                        }
                        Err(probe_err) => {
                            return Err(CoreError::Acp(format!(
                                "{primary_err}; acp probe failed: {probe_err}"
                            )));
                        }
                    }
                }
                Err(primary_err)
            }
            AgentType::OpenCode => {
                let primary_err = match discover_opencode_models(
                    Some(binary_path),
                    self.inner.cfg.home_dir.as_deref(),
                    DEFAULT_MODEL_DISCOVERY_TIMEOUT,
                ) {
                    Ok(models) if !models.is_empty() => {
                        lock_unpoisoned(&self.inner.state).cached_models = models.clone();
                        return Ok((models, ModelDiscoverySource::Cli, None));
                    }
                    Ok(_) => CoreError::Acp("opencode models returned no models".to_string()),
                    Err(err) => err,
                };
                if let Some(ws) = trimmed_ws {
                    match self.probe_models_via_acp_session_new(ws, &cancel) {
                        Ok((models, probed_sid)) if !models.is_empty() => {
                            lock_unpoisoned(&self.inner.state).cached_models = models.clone();
                            return Ok((models, ModelDiscoverySource::AcpSessionProbe, probed_sid));
                        }
                        Ok(_) => {
                            return Err(CoreError::Acp(format!(
                                "{primary_err}; acp probe returned no models"
                            )));
                        }
                        Err(probe_err) => {
                            return Err(CoreError::Acp(format!(
                                "{primary_err}; acp probe failed: {probe_err}"
                            )));
                        }
                    }
                }
                Err(primary_err)
            }
            AgentType::Cursor => {
                let primary_err = match ensure_process(&self.inner, &cancel).and_then(|managed| {
                    let res = managed.proc.call_with_cancel(
                        "cursor/list_available_models",
                        json!({}),
                        &cancel,
                        DEFAULT_MODEL_DISCOVERY_TIMEOUT,
                    )?;
                    Ok(parse_cursor_available_models(&res))
                }) {
                    Ok(models) if !models.is_empty() => {
                        lock_unpoisoned(&self.inner.state).cached_models = models.clone();
                        return Ok((models, ModelDiscoverySource::Rpc, None));
                    }
                    Ok(_) => CoreError::Acp(
                        "cursor/list_available_models returned no models".to_string(),
                    ),
                    Err(err) => err,
                };
                if let Some(ws) = trimmed_ws {
                    match self.probe_models_via_acp_session_new(ws, &cancel) {
                        Ok((models, probed_sid)) if !models.is_empty() => {
                            lock_unpoisoned(&self.inner.state).cached_models = models.clone();
                            return Ok((models, ModelDiscoverySource::AcpSessionProbe, probed_sid));
                        }
                        Ok(_) => {
                            return Err(CoreError::Acp(format!(
                                "{primary_err}; acp probe returned no models"
                            )));
                        }
                        Err(probe_err) => {
                            return Err(CoreError::Acp(format!(
                                "{primary_err}; acp probe failed: {probe_err}"
                            )));
                        }
                    }
                }
                Err(primary_err)
            }
            AgentType::Devin => {
                let Some(ws) = trimmed_ws else {
                    return Err(CoreError::Acp(
                        "No workspace path available to probe Devin models".to_string(),
                    ));
                };
                let primary_err = match ensure_process(&self.inner, &cancel).and_then(|managed| {
                    let res = managed.proc.call_with_cancel(
                        "_cognition.ai/session/defaultConfigOptions",
                        json!({ "cwd": ws }),
                        &cancel,
                        DEFAULT_MODEL_DISCOVERY_TIMEOUT,
                    )?;
                    Ok(parse_config_option_models(&res).models)
                }) {
                    Ok(models) if !models.is_empty() => {
                        lock_unpoisoned(&self.inner.state).cached_models = models.clone();
                        return Ok((models, ModelDiscoverySource::Rpc, None));
                    }
                    Ok(_) => CoreError::Acp(
                        "_cognition.ai/session/defaultConfigOptions returned no models".to_string(),
                    ),
                    Err(err) => err,
                };
                match self.probe_models_via_acp_session_new(ws, &cancel) {
                    Ok((models, probed_sid)) if !models.is_empty() => {
                        lock_unpoisoned(&self.inner.state).cached_models = models.clone();
                        Ok((models, ModelDiscoverySource::AcpSessionProbe, probed_sid))
                    }
                    Ok(_) => Err(CoreError::Acp(format!(
                        "{primary_err}; acp probe returned no models"
                    ))),
                    Err(probe_err) => Err(CoreError::Acp(format!(
                        "{primary_err}; acp probe failed: {probe_err}"
                    ))),
                }
            }
            AgentType::Cline => {
                let Some(ws) = trimmed_ws else {
                    return Err(CoreError::Acp(
                        "No workspace path available to probe Cline models".to_string(),
                    ));
                };
                let (models, probed_sid) = self.probe_models_via_acp_session_new(ws, &cancel)?;
                if !models.is_empty() {
                    lock_unpoisoned(&self.inner.state).cached_models = models.clone();
                    Ok((models, ModelDiscoverySource::AcpSessionProbe, probed_sid))
                } else {
                    Err(CoreError::Acp(
                        "Cline session/new returned no models".to_string(),
                    ))
                }
            }
            _ => Err(CoreError::Acp(
                "Agent does not support model discovery".to_string(),
            )),
        }
    }

    /// Returns the OS PID of the currently running subprocess, if any.
    pub fn process_pid(&self) -> Option<u32> {
        lock_unpoisoned(&self.inner.state)
            .proc
            .as_ref()
            .and_then(|mp| mp.proc.pid())
    }

    /// Returns whether a subprocess is running and completely idle.
    pub fn is_process_idle(&self) -> bool {
        let state = lock_unpoisoned(&self.inner.state);
        !state.closed && !self.inner.shutting_down.load(Ordering::Acquire) && is_state_idle(&state)
    }

    /// Closes the backing subprocess if it is idle without closing the manager,
    /// allowing the next turn to respawn lazily.
    pub fn stop_idle_process(&self) -> Result<bool, CoreError> {
        let proc = {
            let mut state = lock_unpoisoned(&self.inner.state);
            if state.closed
                || self.inner.shutting_down.load(Ordering::Acquire)
                || state.proc.is_none()
            {
                return Ok(false);
            }
            if !is_state_idle(&state) {
                return Err(CoreError::Acp("agent subprocess is busy".to_string()));
            }
            self.take_proc_for_idle_stop(&mut state)
        };
        if let Some(proc) = proc {
            proc.close();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Closes the backing subprocess if it has been continuously idle for at least `max_idle`.
    pub fn reap_idle_process(&self, max_idle: Duration) -> bool {
        let proc = {
            let mut state = lock_unpoisoned(&self.inner.state);
            if state.closed
                || self.inner.shutting_down.load(Ordering::Acquire)
                || !is_state_idle(&state)
                || state
                    .last_activity_at
                    .is_none_or(|t| t.elapsed() < max_idle)
            {
                return false;
            }
            self.take_proc_for_idle_stop(&mut state)
        };
        if let Some(proc) = proc {
            proc.close();
            true
        } else {
            false
        }
    }

    fn take_proc_for_idle_stop(&self, state: &mut ManagerState) -> Option<Arc<AcpProcess>> {
        state.loaded_sessions.clear();
        state.session_models.clear();
        state.session_model_catalogs.clear();
        state.session_projects.clear();
        state.last_activity_at = None;
        self.inner.closing_cv.notify_all();
        state.proc.take().map(|mp| mp.proc)
    }

    /// Idempotently cancels all active turns and pending permissions, terminates the `agy acp`
    /// subprocess, and joins background worker threads cleanly.
    pub fn shutdown(&self) {
        if self.inner.shutting_down.swap(true, Ordering::AcqRel) {
            return;
        }

        let (proc, init_proc, pending_perms, workers) = {
            let mut state = lock_unpoisoned(&self.inner.state);
            state.closed = true;
            for flag in state.startup_cancels.values() {
                flag.store(true, Ordering::Release);
            }
            for turn in state.active_turns.values() {
                turn.cancel_flag.store(true, Ordering::Release);
            }
            state.loaded_sessions.clear();
            state.closing_sessions.clear();
            state.session_models.clear();
            state.session_model_catalogs.clear();
            state.session_projects.clear();
            self.inner.closing_cv.notify_all();
            let proc = state.proc.take().map(|mp| mp.proc);
            let init_proc = state.initializing_proc.take().map(|mp| mp.proc);
            let pending_perms: Vec<(String, PendingPermission)> =
                state.pending_permissions.drain().collect();
            let workers = std::mem::take(&mut state.worker_handles);
            (proc, init_proc, pending_perms, workers)
        };

        // Respond to pending permissions before closing `AcpProcess` so stdin is still open.
        cancel_and_emit_permissions(&self.inner, pending_perms);

        if let Some(p) = init_proc {
            p.close();
        }
        if let Some(p) = proc {
            p.close();
        }

        let current_tid = thread::current().id();
        for handle in workers {
            if handle.thread().id() != current_tid {
                let _ = handle.join();
            }
        }

        lock_unpoisoned(&self.inner.subscribers).clear();
    }
}

impl Drop for AcpManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct ClosingSessionGuard<'a> {
    inner: &'a ManagerInner,
    session_id: String,
}

impl Drop for ClosingSessionGuard<'_> {
    fn drop(&mut self) {
        let mut state = lock_unpoisoned(&self.inner.state);
        state.closing_sessions.remove(&self.session_id);
        self.inner.closing_cv.notify_all();
    }
}

fn wait_while_session_closing<'a>(
    inner: &'a ManagerInner,
    session_id: &str,
    cancel_flag: Option<&AtomicBool>,
) -> Result<MutexGuard<'a, ManagerState>, CoreError> {
    let mut state = lock_unpoisoned(&inner.state);
    loop {
        if state.closed || inner.shutting_down.load(Ordering::Acquire) {
            return Err(CoreError::Acp("acp manager closed".to_string()));
        }
        if cancel_flag.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(CoreError::Acp("acp turn cancelled".to_string()));
        }
        if !state.closing_sessions.contains(session_id) {
            return Ok(state);
        }
        let (guard, _) = inner
            .closing_cv
            .wait_timeout(state, ACP_CLOSING_WAIT_POLL_INTERVAL)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state = guard;
    }
}

fn spawn_worker_into_state(
    state: &mut ManagerState,
    name: &str,
    f: impl FnOnce() + Send + 'static,
) -> Result<(), CoreError> {
    state.worker_handles.retain(|h| !h.is_finished());
    let handle = thread::Builder::new()
        .name(name.to_string())
        .spawn(f)
        .map_err(|err| CoreError::Acp(format!("failed to spawn `{name}` worker: {err}")))?;
    state.worker_handles.push(handle);
    Ok(())
}

/// Extracts the display metadata carried by [`AcpEvent::SessionCreated`] and
/// [`AcpEvent::TurnStarted`] from resolved prompt attachments.
fn attachment_metadata(items: &[ResolvedPromptAttachment]) -> Vec<PromptAttachment> {
    items.iter().map(|item| item.attachment.clone()).collect()
}

fn run_start_session_worker(
    inner: Arc<ManagerInner>,
    startup_id: u64,
    workspace_path: String,
    prompt: String,
    options: StartSessionOptions,
    prompt_blocks: Vec<Value>,
    cancel_flag: Arc<AtomicBool>,
) {
    let created = create_session_and_register(&inner, startup_id, &workspace_path, &cancel_flag);
    let (managed, session_id, turn_id, parsed_models) = match created {
        Ok(tuple) => tuple,
        Err(err) => {
            {
                let mut state = lock_unpoisoned(&inner.state);
                state.startup_cancels.remove(&startup_id);
            }
            let err_msg = err.to_string();
            if let Some(on_create_failed) = options.on_create_failed {
                on_create_failed(err_msg.clone());
            }
            if !options.suppress_create_failed_event && !inner.shutting_down.load(Ordering::Acquire)
            {
                inner.emit_event(AcpEvent::SessionCreateFailed {
                    workspace_path,
                    prompt,
                    error: err_msg,
                });
            }
            return;
        }
    };

    if let Some(on_created) = options.on_created {
        on_created(&session_id);
    }

    let project_name = project_name_from_workspace(&workspace_path);
    inner.emit_event(AcpEvent::SessionCreated {
        session_id: session_id.clone(),
        workspace_path,
        project_name,
        prompt: prompt.clone(),
        attachments: attachment_metadata(&options.attachments),
    });
    emit_models_discovered(&inner, Some(session_id.clone()), parsed_models);

    if let Err(err) = ensure_session_model(
        &inner,
        &managed,
        &session_id,
        options.model.as_deref(),
        &cancel_flag,
    ) {
        let (cancelled, error) = if cancel_flag.load(Ordering::Acquire) {
            (true, None)
        } else {
            (false, Some(err.to_string()))
        };
        finish_turn(&inner, &session_id, turn_id, cancelled, error);
        return;
    }

    execute_prompt_turn(
        &inner,
        &managed.proc,
        session_id,
        prompt_blocks,
        turn_id,
        cancel_flag,
    );
}

fn create_session_and_register(
    inner: &Arc<ManagerInner>,
    startup_id: u64,
    workspace_path: &str,
    cancel_flag: &Arc<AtomicBool>,
) -> Result<(ManagedProcess, String, u64, ParsedAcpModels), CoreError> {
    let managed = ensure_process(inner, cancel_flag)?;
    let new_res = managed
        .proc
        .call_with_cancel(
            "session/new",
            build_session_new_params(workspace_path),
            cancel_flag,
            ACP_HANDSHAKE_TIMEOUT,
        )
        .map_err(|err| {
            CoreError::Acp(inner.map_agent_error_text(&format!("acp session/new: {err}")))
        })?;

    let wire_session_id = new_res
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Acp(format!(
                "acp session/new returned invalid sessionId: {new_res}"
            ))
        })?
        .to_string();
    let session_id = inner.to_app_session_id(&wire_session_id);
    let parsed_models = parse_acp_models(&new_res);

    if inner.cfg.forces_auto_approve_off() {
        managed
            .proc
            .call_with_cancel(
                "session/set_config_option",
                build_session_set_config_option_params(
                    &wire_session_id,
                    "auto_approve",
                    Value::Bool(false),
                ),
                cancel_flag,
                ACP_HANDSHAKE_TIMEOUT,
            )
            .map_err(|err| {
                CoreError::Acp(inner.map_agent_error_text(&format!(
                    "acp session/set_config_option auto_approve: {err}"
                )))
            })?;
    }
    enforce_devin_safe_mode(inner, &managed, &wire_session_id, &new_res, cancel_flag)?;

    let turn_id = inner.next_seq.fetch_add(1, Ordering::Relaxed);
    let mut state = lock_unpoisoned(&inner.state);
    state.startup_cancels.remove(&startup_id);

    if state.closed || inner.shutting_down.load(Ordering::Acquire) {
        return Err(CoreError::Acp("acp manager closed".to_string()));
    }
    if cancel_flag.load(Ordering::Acquire) {
        return Err(CoreError::Acp("acp session creation cancelled".to_string()));
    }
    if managed.proc.is_closed() || state.proc.as_ref().is_none_or(|p| p.seq != managed.seq) {
        return Err(CoreError::Acp(
            "acp subprocess exited during session/new".to_string(),
        ));
    }
    if state.active_turns.contains_key(&session_id) {
        return Err(CoreError::Acp(format!(
            "session `{session_id}` already has an active turn"
        )));
    }

    // Register the active turn BEFORE emitting SessionCreated so an immediate
    // cancel_session(&session_id) triggered by SessionCreated finds `cancel_flag`.
    state.loaded_sessions.insert(session_id.clone());
    if !workspace_path.trim().is_empty() {
        state.session_projects.insert(
            session_id.clone(),
            project_name_from_workspace(workspace_path),
        );
    }
    if let Some(current_model_id) = &parsed_models.current_model_id {
        state
            .session_models
            .insert(session_id.clone(), current_model_id.clone());
    }
    if !parsed_models.models.is_empty() {
        state.session_model_catalogs.insert(
            session_id.clone(),
            parsed_models.models.iter().map(|m| m.id.clone()).collect(),
        );
    }
    state.active_turns.insert(
        session_id.clone(),
        ActiveTurn {
            turn_id,
            cancel_flag: Arc::clone(cancel_flag),
        },
    );
    Ok((managed, session_id, turn_id, parsed_models))
}

fn run_send_prompt_worker(
    inner: Arc<ManagerInner>,
    session_id: String,
    workspace_path: String,
    options: SendPromptOptions,
    prompt_blocks: Vec<Value>,
    turn_id: u64,
    cancel_flag: Arc<AtomicBool>,
) {
    let managed =
        match prepare_session_for_prompt(&inner, &session_id, &workspace_path, &cancel_flag) {
            Ok(mp) => mp,
            Err(err) => {
                let (cancelled, error) = if cancel_flag.load(Ordering::Acquire) {
                    (true, None)
                } else {
                    (false, Some(err.to_string()))
                };
                finish_turn(&inner, &session_id, turn_id, cancelled, error);
                return;
            }
        };

    if let Err(err) = ensure_session_model(
        &inner,
        &managed,
        &session_id,
        options.model.as_deref(),
        &cancel_flag,
    ) {
        let (cancelled, error) = if cancel_flag.load(Ordering::Acquire) {
            (true, None)
        } else {
            (false, Some(err.to_string()))
        };
        finish_turn(&inner, &session_id, turn_id, cancelled, error);
        return;
    }

    execute_prompt_turn(
        &inner,
        &managed.proc,
        session_id,
        prompt_blocks,
        turn_id,
        cancel_flag,
    );
}

fn prepare_session_for_prompt(
    inner: &Arc<ManagerInner>,
    session_id: &str,
    workspace_path: &str,
    cancel_flag: &AtomicBool,
) -> Result<ManagedProcess, CoreError> {
    drop(wait_while_session_closing(
        inner,
        session_id,
        Some(cancel_flag),
    )?);
    let managed = ensure_process(inner, cancel_flag)?;
    let already_loaded = {
        let state = wait_while_session_closing(inner, session_id, Some(cancel_flag))?;
        state.loaded_sessions.contains(session_id)
    };

    if !already_loaded {
        let wire_sid = inner.to_wire_session_id(session_id);
        let load_res = managed
            .proc
            .call_with_cancel(
                "session/load",
                build_session_load_params(&wire_sid, workspace_path),
                cancel_flag,
                ACP_HANDSHAKE_TIMEOUT,
            )
            .map_err(|err| {
                CoreError::Acp(inner.map_agent_error_text(&format!("acp session/load: {err}")))
            })?;
        if inner.cfg.forces_auto_approve_off() {
            managed
                .proc
                .call_with_cancel(
                    "session/set_config_option",
                    build_session_set_config_option_params(
                        &wire_sid,
                        "auto_approve",
                        Value::Bool(false),
                    ),
                    cancel_flag,
                    ACP_HANDSHAKE_TIMEOUT,
                )
                .map_err(|err| {
                    CoreError::Acp(inner.map_agent_error_text(&format!(
                        "acp session/set_config_option auto_approve: {err}"
                    )))
                })?;
        }
        enforce_devin_safe_mode(inner, &managed, &wire_sid, &load_res, cancel_flag)?;
        let parsed_models = parse_acp_models(&load_res);

        {
            let mut state = lock_unpoisoned(&inner.state);
            if state.closed || inner.shutting_down.load(Ordering::Acquire) {
                return Err(CoreError::Acp("acp manager closed".to_string()));
            }
            if managed.proc.is_closed() || state.proc.as_ref().is_none_or(|p| p.seq != managed.seq)
            {
                return Err(CoreError::Acp(
                    "acp subprocess exited during session/load".to_string(),
                ));
            }
            state.loaded_sessions.insert(session_id.to_string());
            if let Some(current_model_id) = &parsed_models.current_model_id {
                state
                    .session_models
                    .insert(session_id.to_string(), current_model_id.clone());
            }
            if !parsed_models.models.is_empty() {
                state.session_model_catalogs.insert(
                    session_id.to_string(),
                    parsed_models.models.iter().map(|m| m.id.clone()).collect(),
                );
            }
        }
        emit_models_discovered(inner, Some(session_id.to_string()), parsed_models);
    }

    Ok(managed)
}

fn config_option_is_true(result: &Value, target_id: &str) -> bool {
    let Some(options) = result.get("configOptions").and_then(Value::as_array) else {
        return false;
    };
    options.iter().filter_map(Value::as_object).any(|obj| {
        obj.get("id")
            .or_else(|| obj.get("configId"))
            .and_then(Value::as_str)
            .is_some_and(|id| id.trim() == target_id)
            && obj
                .get("currentValue")
                .and_then(Value::as_bool)
                .unwrap_or(false)
    })
}

fn emit_models_discovered(
    inner: &Arc<ManagerInner>,
    session_id: Option<String>,
    parsed: ParsedAcpModels,
) {
    if parsed.models.is_empty() && parsed.current_model_id.is_none() {
        return;
    }
    if !parsed.models.is_empty() {
        lock_unpoisoned(&inner.state).cached_models = parsed.models.clone();
    }
    inner.emit_event(AcpEvent::ModelsDiscovered {
        agent_type: Some(inner.cfg.agent_type.clone()),
        session_id,
        models: parsed.models,
        current_model_id: parsed.current_model_id,
    });
}

fn ensure_session_model(
    inner: &Arc<ManagerInner>,
    managed: &ManagedProcess,
    session_id: &str,
    model: Option<&str>,
    cancel_flag: &AtomicBool,
) -> Result<(), CoreError> {
    let Some(target) = model.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };

    {
        let state = lock_unpoisoned(&inner.state);
        if state.closed || inner.shutting_down.load(Ordering::Acquire) {
            return Err(CoreError::Acp("acp manager closed".to_string()));
        }
        if cancel_flag.load(Ordering::Acquire) {
            return Err(CoreError::Acp(
                "acp session/set_model cancelled".to_string(),
            ));
        }
        if state.session_models.get(session_id).map(String::as_str) == Some(target) {
            return Ok(());
        }
        if inner.cfg.uses_config_option_model()
            && let Some(catalog) = state.session_model_catalogs.get(session_id)
            && !catalog.is_empty()
            && !catalog.iter().any(|id| id == target)
        {
            // Unknown model id for this provider: keep the Cline default instead of sending it.
            return Ok(());
        }
    }

    if inner.cfg.uses_config_option_model() {
        let wire_sid = inner.to_wire_session_id(session_id);
        let first = managed.proc.call_with_cancel(
            "session/set_config_option",
            build_session_set_config_option_params(
                &wire_sid,
                "model",
                Value::String(target.to_string()),
            ),
            cancel_flag,
            ACP_HANDSHAKE_TIMEOUT,
        );
        if let Err(err) = first {
            let detail = err.to_string();
            let can_retry_object = inner.cfg.agent_type == AgentType::Cursor
                && (detail.contains("-32602")
                    || detail.to_ascii_lowercase().contains("invalid params"));
            if can_retry_object {
                managed
                    .proc
                    .call_with_cancel(
                        "session/set_config_option",
                        build_session_set_config_option_params(
                            &wire_sid,
                            "model",
                            json!({ "value": target }),
                        ),
                        cancel_flag,
                        ACP_HANDSHAKE_TIMEOUT,
                    )
                    .map_err(|err| {
                        CoreError::Acp(inner.map_agent_error_text(&format!(
                            "acp session/set_config_option model: {err}"
                        )))
                    })?;
            } else {
                return Err(CoreError::Acp(inner.map_agent_error_text(&format!(
                    "acp session/set_config_option model: {err}"
                ))));
            }
        }
    } else {
        managed
            .proc
            .call_with_cancel(
                "session/set_model",
                build_session_set_model_params(session_id, target),
                cancel_flag,
                ACP_HANDSHAKE_TIMEOUT,
            )
            .map_err(|err| CoreError::Acp(format!("acp session/set_model: {err}")))?;
    }

    let updated = {
        let mut state = lock_unpoisoned(&inner.state);
        if state.proc.as_ref().is_some_and(|p| p.seq == managed.seq) {
            state
                .session_models
                .insert(session_id.to_string(), target.to_string());
            true
        } else {
            false
        }
    };
    if updated {
        inner.emit_event(AcpEvent::ModelsDiscovered {
            agent_type: Some(inner.cfg.agent_type.clone()),
            session_id: Some(session_id.to_string()),
            models: Vec::new(),
            current_model_id: Some(target.to_string()),
        });
    }
    Ok(())
}

fn execute_prompt_turn(
    inner: &Arc<ManagerInner>,
    proc: &Arc<AcpProcess>,
    session_id: String,
    prompt_blocks: Vec<Value>,
    turn_id: u64,
    cancel_flag: Arc<AtomicBool>,
) {
    let wire_sid = inner.to_wire_session_id(&session_id);
    let prompt_res = if cancel_flag.load(Ordering::Acquire) {
        Err(CoreError::Acp("acp `session/prompt` cancelled".to_string()))
    } else {
        proc.call_with_cancel(
            "session/prompt",
            build_session_prompt_params_with_blocks(&wire_sid, prompt_blocks),
            &cancel_flag,
            ACP_PROMPT_TIMEOUT,
        )
    };

    let (cancelled, error) = if cancel_flag.load(Ordering::Acquire) {
        (true, None)
    } else {
        match prompt_res {
            Ok(_) => (false, None),
            Err(err) => {
                let msg = inner.map_agent_error_text(&err.to_string());
                (false, Some(msg))
            }
        }
    };

    finish_turn(inner, &session_id, turn_id, cancelled, error);
}

fn finish_turn(
    inner: &Arc<ManagerInner>,
    session_id: &str,
    turn_id: u64,
    cancelled: bool,
    error: Option<String>,
) {
    let remaining_perms = {
        let mut state = lock_unpoisoned(&inner.state);
        if state
            .active_turns
            .get(session_id)
            .is_some_and(|t| t.turn_id == turn_id)
        {
            state.active_turns.remove(session_id);
        }
        state.last_activity_at = Some(Instant::now());
        drain_session_permissions(&mut state, session_id)
    };

    cancel_and_emit_permissions(inner, remaining_perms);
    inner.emit_event(AcpEvent::TurnCompleted {
        session_id: session_id.to_string(),
        cancelled,
        error,
    });
}

fn ensure_process(
    inner: &Arc<ManagerInner>,
    cancel_flag: &AtomicBool,
) -> Result<ManagedProcess, CoreError> {
    if inner.shutting_down.load(Ordering::Acquire) {
        return Err(CoreError::Acp("acp manager closed".to_string()));
    }
    if cancel_flag.load(Ordering::Acquire) {
        return Err(CoreError::Acp("acp startup cancelled".to_string()));
    }

    {
        let state = lock_unpoisoned(&inner.state);
        if state.closed || inner.shutting_down.load(Ordering::Acquire) {
            return Err(CoreError::Acp("acp manager closed".to_string()));
        }
        if let Some(mp) = &state.proc
            && !mp.proc.is_closed()
        {
            return Ok(mp.clone());
        }
    }

    let _init_guard = lock_unpoisoned(&inner.init_mu);

    {
        let state = lock_unpoisoned(&inner.state);
        if state.closed || inner.shutting_down.load(Ordering::Acquire) {
            return Err(CoreError::Acp("acp manager closed".to_string()));
        }
        if cancel_flag.load(Ordering::Acquire) {
            return Err(CoreError::Acp("acp startup cancelled".to_string()));
        }
        if let Some(mp) = &state.proc
            && !mp.proc.is_closed()
        {
            return Ok(mp.clone());
        }
    }

    let binary = resolve_binary_str(inner.cfg.binary_path.as_deref(), &inner.cfg.agent_type)?;
    let args = inner.cfg.acp_args();
    let transport = inner
        .cfg
        .starter
        .start_with_env(&binary, &args, &inner.cfg.extra_env())?;
    let proc_seq = inner.next_seq.fetch_add(1, Ordering::Relaxed);

    let proc = spawn_managed_process(inner, proc_seq, transport);

    {
        let mut state = lock_unpoisoned(&inner.state);
        if state.closed || inner.shutting_down.load(Ordering::Acquire) {
            drop(state);
            proc.close();
            return Err(CoreError::Acp("acp manager closed".to_string()));
        }
        state.initializing_proc = Some(ManagedProcess {
            seq: proc_seq,
            proc: Arc::clone(&proc),
        });
    }

    let init_res = proc.call_with_cancel(
        "initialize",
        build_initialize_params(),
        cancel_flag,
        ACP_HANDSHAKE_TIMEOUT,
    );

    let mut close_after_unlock = false;
    let outcome = {
        let mut state = lock_unpoisoned(&inner.state);
        if state
            .initializing_proc
            .as_ref()
            .is_some_and(|p| p.seq == proc_seq)
        {
            state.initializing_proc = None;
        }

        if let Err(err) = init_res {
            close_after_unlock = true;
            Err(CoreError::Acp(inner.map_init_error_text(&err.to_string())))
        } else if state.closed || inner.shutting_down.load(Ordering::Acquire) {
            close_after_unlock = true;
            Err(CoreError::Acp("acp manager closed".to_string()))
        } else if proc.is_closed() {
            close_after_unlock = true;
            Err(CoreError::Acp(
                "acp subprocess exited during initialize".to_string(),
            ))
        } else {
            // Fresh process knows nothing about prior session/load or session/set_model calls.
            state.loaded_sessions.clear();
            state.session_models.clear();
            state.session_model_catalogs.clear();
            let managed = ManagedProcess {
                seq: proc_seq,
                proc: Arc::clone(&proc),
            };
            state.proc = Some(managed.clone());
            state.last_activity_at = Some(Instant::now());
            if cancel_flag.load(Ordering::Acquire) {
                Err(CoreError::Acp("acp startup cancelled".to_string()))
            } else {
                Ok(managed)
            }
        }
    };

    if close_after_unlock {
        proc.close();
    }
    outcome
}

fn spawn_managed_process(
    inner: &Arc<ManagerInner>,
    proc_seq: u64,
    transport: AcpTransport,
) -> Arc<AcpProcess> {
    // Store Weak<AcpProcess> in the callback slot so the reader thread cannot create an Arc cycle.
    let proc_slot: Arc<(Mutex<Option<Weak<AcpProcess>>>, Condvar)> =
        Arc::new((Mutex::new(None), Condvar::new()));

    let inner_req = Arc::downgrade(inner);
    let slot_req = Arc::clone(&proc_slot);
    let on_request: Arc<dyn Fn(Value, String, Value) + Send + Sync> =
        Arc::new(move |id, method, params| {
            let Some(mgr) = inner_req.upgrade() else {
                return;
            };
            let Some(proc) = resolve_weak_proc(&slot_req) else {
                return;
            };
            handle_server_request(&mgr, proc_seq, &proc, id, method, params);
        });

    let inner_notif = Arc::downgrade(inner);
    let on_notification: Arc<dyn Fn(String, Value) + Send + Sync> =
        Arc::new(move |method, params| {
            let Some(mgr) = inner_notif.upgrade() else {
                return;
            };
            handle_server_notification(&mgr, &method, &params);
        });

    let inner_exit = Arc::downgrade(inner);
    let on_exit: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |reason| {
        let Some(mgr) = inner_exit.upgrade() else {
            return;
        };
        handle_process_exit(&mgr, proc_seq, reason);
    });

    let proc = Arc::new(AcpProcess::spawn(
        transport,
        on_request,
        on_notification,
        on_exit,
    ));

    let (lock, cvar) = &*proc_slot;
    {
        let mut guard = lock_unpoisoned(lock);
        *guard = Some(Arc::downgrade(&proc));
    }
    cvar.notify_all();
    proc
}

fn resolve_weak_proc(slot: &(Mutex<Option<Weak<AcpProcess>>>, Condvar)) -> Option<Arc<AcpProcess>> {
    let (lock, cvar) = slot;
    let mut guard = lock_unpoisoned(lock);
    while guard.is_none() {
        guard = cvar.wait(guard).unwrap_or_else(|p| p.into_inner());
    }
    guard.as_ref().and_then(Weak::upgrade)
}

fn handle_server_request(
    inner: &Arc<ManagerInner>,
    proc_seq: u64,
    proc: &Arc<AcpProcess>,
    id: Value,
    method: String,
    params: Value,
) {
    if method == "elicitation/create" {
        let _ = proc.respond_result(id, json!({ "action": "decline" }));
        return;
    }
    if method != "session/request_permission" {
        let _ = proc.respond_error(
            id,
            RPC_ERR_METHOD_NOT_FOUND,
            format!("unsupported client method `{method}`"),
        );
        return;
    }

    let mut parsed = match parse_permission_request(&params) {
        Ok(p) => p,
        Err(err) => {
            let _ = proc.respond_error(id, RPC_ERR_INVALID_PARAMS, err);
            return;
        }
    };
    if !parsed.session_id.is_empty() {
        parsed.session_id = inner.to_app_session_id(&parsed.session_id);
    }

    let perm_seq = inner.next_seq.fetch_add(1, Ordering::Relaxed);
    let perm_id = if parsed.session_id.is_empty() {
        format!("perm-acp-{perm_seq}")
    } else {
        format!("perm-{}-acp-{perm_seq}", parsed.session_id)
    };
    let created_at_ms = current_epoch_ms();
    // Strict lock ordering: resolve parent OUTSIDE `subagent_resolver`, `auto_approve`, and `inner.state`.
    let resolved_parent = if parsed.session_id.is_empty() {
        None
    } else {
        let resolver = lock_unpoisoned(&inner.subagent_resolver).clone();
        resolver
            .and_then(|r| r(&parsed.session_id))
            .and_then(|res| {
                let parent_session_id = res.parent_session_id.trim().to_string();
                if parent_session_id.is_empty() || parent_session_id == parsed.session_id {
                    None
                } else {
                    Some(ResolvedSubagentParent {
                        parent_session_id,
                        subagent_name: res.subagent_name.trim().to_string(),
                    })
                }
            })
    };
    // Strict lock ordering: evaluate effective AutoApproveManager config BEFORE locking `inner.state`.
    let auto_approve_cfg = inner
        .auto_approve
        .as_ref()
        .map(|mgr| mgr.effective_config());

    enum PermissionRequestAction {
        AutoCancel,
        AutoApprove(String),
        Pending,
    }

    let action = {
        let mut state = lock_unpoisoned(&inner.state);
        let has_active_uncancelled_turn = if parsed.session_id.is_empty() {
            state
                .active_turns
                .values()
                .any(|t| !t.cancel_flag.load(Ordering::Acquire))
        } else {
            state
                .active_turns
                .get(&parsed.session_id)
                .is_some_and(|t| !t.cancel_flag.load(Ordering::Acquire))
                || resolved_parent.as_ref().is_some_and(|parent| {
                    state
                        .active_turns
                        .get(&parent.parent_session_id)
                        .is_some_and(|t| !t.cancel_flag.load(Ordering::Acquire))
                })
        };
        if state.closed
            || inner.shutting_down.load(Ordering::Acquire)
            || !has_active_uncancelled_turn
        {
            PermissionRequestAction::AutoCancel
        } else {
            let effective_sid = resolved_parent
                .as_ref()
                .map_or(parsed.session_id.as_str(), |p| p.parent_session_id.as_str());
            let project_name = state
                .session_projects
                .get(effective_sid)
                .map(String::as_str)
                .or_else(|| {
                    state
                        .session_projects
                        .get(&parsed.session_id)
                        .map(String::as_str)
                });
            if let Some(cfg) = auto_approve_cfg.as_ref()
                && let Some(option_id) = resolve_auto_approve_option_id(
                    cfg,
                    effective_sid,
                    project_name,
                    &parsed.tool_name,
                    &parsed.questions,
                    &parsed.allow_option_id,
                )
            {
                PermissionRequestAction::AutoApprove(option_id.to_string())
            } else {
                let parent_session_id = resolved_parent
                    .as_ref()
                    .map(|p| p.parent_session_id.clone());
                let subagent_name = resolved_parent
                    .and_then(|p| (!p.subagent_name.is_empty()).then_some(p.subagent_name));
                state.pending_permissions.insert(
                    perm_id.clone(),
                    PendingPermission {
                        proc_seq,
                        proc: Arc::clone(proc),
                        req_id: id.clone(),
                        session_id: parsed.session_id.clone(),
                        parent_session_id: parent_session_id.clone(),
                        tool_name: parsed.tool_name.clone(),
                        questions: parsed.questions.clone(),
                        allow_option_id: parsed.allow_option_id,
                        deny_option_id: parsed.deny_option_id,
                    },
                );
                // Emit while still holding `state` so PermissionRequested always precedes
                // any subsequent PermissionResolved / TurnCompleted for this request.
                inner.emit_event(AcpEvent::PermissionRequested(PendingPermissionInfo {
                    id: perm_id,
                    session_id: parsed.session_id,
                    tool_name: parsed.tool_name,
                    summary: parsed.summary,
                    args_json: parsed.args_json,
                    created_at_ms,
                    questions: parsed.questions,
                    parent_session_id,
                    subagent_name,
                }));
                PermissionRequestAction::Pending
            }
        }
    };

    match action {
        PermissionRequestAction::AutoCancel => {
            if !proc.is_closed() {
                let _ = proc.respond_result(id, build_permission_cancelled_result());
            }
        }
        PermissionRequestAction::AutoApprove(option_id) => {
            if !proc.is_closed() {
                let _ = proc.respond_result(id, build_permission_selected_result(&option_id));
            }
        }
        PermissionRequestAction::Pending => {}
    }
}

fn resolve_auto_approve_option_id<'a>(
    cfg: &AutoApproveConfig,
    session_id: &str,
    project_name: Option<&str>,
    tool_name: &str,
    questions: &[AskQuestionItem],
    allow_option_id: &'a str,
) -> Option<&'a str> {
    let trimmed_opt = allow_option_id.trim();
    if trimmed_opt.is_empty() {
        return None;
    }
    (evaluate_auto_approve(cfg, session_id, project_name, tool_name, questions)
        != AutoApproveVerdict::Manual)
        .then_some(trimmed_opt)
}

fn handle_server_notification(inner: &Arc<ManagerInner>, method: &str, params: &Value) {
    if method != "session/update" || inner.shutting_down.load(Ordering::Acquire) {
        return;
    }
    if let Some(parsed) = parse_session_update(params) {
        inner.emit_event(AcpEvent::Update {
            session_id: inner.to_app_session_id(&parsed.session_id),
            kind: parsed.kind,
            text: parsed.text,
            tool: parsed.tool,
        });
    }
}

fn handle_process_exit(inner: &Arc<ManagerInner>, proc_seq: u64, reason: String) {
    let orphaned_perms = {
        let mut state = lock_unpoisoned(&inner.state);
        if state.proc.as_ref().is_some_and(|p| p.seq == proc_seq) {
            state.proc = None;
            state.last_activity_at = None;
            state.loaded_sessions.clear();
            state.session_models.clear();
            state.session_model_catalogs.clear();
        }
        if state
            .initializing_proc
            .as_ref()
            .is_some_and(|p| p.seq == proc_seq)
        {
            state.initializing_proc = None;
        }
        drain_matching_permissions(&mut state, |p| p.proc_seq == proc_seq)
    };

    for (perm_id, perm) in orphaned_perms {
        inner.emit_event(AcpEvent::PermissionResolved {
            perm_id,
            session_id: perm.session_id,
        });
    }
    inner.emit_event(AcpEvent::ProcessExited { reason });
}

fn drain_session_permissions(
    state: &mut ManagerState,
    session_id: &str,
) -> Vec<(String, PendingPermission)> {
    drain_matching_permissions(state, |p| {
        p.session_id == session_id || p.parent_session_id.as_deref() == Some(session_id)
    })
}

fn drain_matching_permissions<F>(
    state: &mut ManagerState,
    mut pred: F,
) -> Vec<(String, PendingPermission)>
where
    F: FnMut(&PendingPermission) -> bool,
{
    let matching_ids: Vec<String> = state
        .pending_permissions
        .iter()
        .filter(|&(_, perm)| pred(perm))
        .map(|(pid, _)| pid.clone())
        .collect();
    let mut drained = Vec::with_capacity(matching_ids.len());
    for pid in matching_ids {
        if let Some(perm) = state.pending_permissions.remove(&pid) {
            drained.push((pid, perm));
        }
    }
    drained
}

fn cancel_and_emit_permissions(inner: &Arc<ManagerInner>, perms: Vec<(String, PendingPermission)>) {
    for (perm_id, perm) in perms {
        if !perm.proc.is_closed() {
            let _ = perm
                .proc
                .respond_result(perm.req_id, build_permission_cancelled_result());
        }
        inner.emit_event(AcpEvent::PermissionResolved {
            perm_id,
            session_id: perm.session_id,
        });
    }
}

fn enforce_devin_safe_mode(
    inner: &Arc<ManagerInner>,
    managed: &ManagedProcess,
    wire_session_id: &str,
    response: &Value,
    cancel_flag: &AtomicBool,
) -> Result<(), CoreError> {
    if inner.cfg.agent_type != AgentType::Devin {
        return Ok(());
    }
    let current = response
        .pointer("/modes/currentModeId")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(current.as_str(), "bypass" | "smart" | "ask") {
        return Ok(());
    }
    managed
        .proc
        .call_with_cancel(
            "session/set_mode",
            build_session_set_mode_params(wire_session_id, "accept-edits"),
            cancel_flag,
            ACP_HANDSHAKE_TIMEOUT,
        )
        .map_err(|err| {
            CoreError::Acp(
                inner.map_agent_error_text(&format!("Devin safe mode switch failed: {err}")),
            )
        })?;
    Ok(())
}

fn resolve_binary_str(
    binary_path: Option<&Path>,
    agent_type: &AgentType,
) -> Result<String, CoreError> {
    let Some(path) = binary_path else {
        let missing = match agent_type {
            AgentType::Cline => CLINE_MISSING_BINARY_MESSAGE,
            AgentType::Cursor => CURSOR_MISSING_BINARY_MESSAGE,
            AgentType::Devin => DEVIN_MISSING_BINARY_MESSAGE,
            AgentType::OpenCode => OPENCODE_MISSING_BINARY_MESSAGE,
            _ => {
                return Err(CoreError::Acp(
                    "`agy` binary not found in ~/.local/bin, PATH, /opt/homebrew/bin, or /usr/local/bin"
                        .to_string(),
                ));
            }
        };
        return Err(CoreError::Acp(missing.to_string()));
    };
    let text = path.to_string_lossy();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Acp(
            "`agy` binary path must not be empty".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn project_name_from_workspace(workspace_path: &str) -> String {
    let trimmed = workspace_path.trim();
    if trimmed.is_empty() {
        return "workspace".to_string();
    }
    let stripped = trimmed.trim_end_matches('/');
    if stripped.is_empty() {
        return "/".to_string();
    }
    Path::new(stripped)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(stripped)
        .to_string()
}

fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::fs;
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex, mpsc};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use serde_json::{Value, json};

    use super::*;
    use crate::acp::client::{AcpStarter, AcpTransport};
    use crate::acp::wire::AcpUpdateKind;
    use crate::models::CoreError;

    struct MemPipeState {
        buf: VecDeque<u8>,
        closed: bool,
    }

    #[derive(Clone)]
    struct MemPipeControl {
        shared: Arc<(Mutex<MemPipeState>, Condvar)>,
    }

    impl MemPipeControl {
        fn force_close(&self) {
            let (lock, cvar) = &*self.shared;
            let mut state = lock.lock().expect("mempipe lock");
            state.closed = true;
            cvar.notify_all();
        }
    }

    struct MemPipeReader {
        shared: Arc<(Mutex<MemPipeState>, Condvar)>,
    }

    impl Read for MemPipeReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if out.is_empty() {
                return Ok(0);
            }
            let (lock, cvar) = &*self.shared;
            let mut state = lock.lock().expect("mempipe lock");
            while state.buf.is_empty() && !state.closed {
                state = cvar.wait(state).expect("mempipe wait");
            }
            if state.buf.is_empty() {
                return Ok(0);
            }
            let count = out.len().min(state.buf.len());
            for byte in out.iter_mut().take(count) {
                *byte = state.buf.pop_front().expect("checked non-empty");
            }
            Ok(count)
        }
    }

    struct MemPipeWriter {
        shared: Arc<(Mutex<MemPipeState>, Condvar)>,
    }

    impl Write for MemPipeWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            let (lock, cvar) = &*self.shared;
            let mut state = lock.lock().expect("mempipe lock");
            if state.closed {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed"));
            }
            state.buf.extend(data);
            cvar.notify_all();
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Drop for MemPipeWriter {
        fn drop(&mut self) {
            let (lock, cvar) = &*self.shared;
            let mut state = lock.lock().expect("mempipe lock");
            state.closed = true;
            cvar.notify_all();
        }
    }

    fn mem_pipe() -> (MemPipeReader, MemPipeWriter, MemPipeControl) {
        let shared = Arc::new((
            Mutex::new(MemPipeState {
                buf: VecDeque::new(),
                closed: false,
            }),
            Condvar::new(),
        ));
        (
            MemPipeReader {
                shared: Arc::clone(&shared),
            },
            MemPipeWriter {
                shared: Arc::clone(&shared),
            },
            MemPipeControl { shared },
        )
    }

    fn write_json_line(writer: &mut impl Write, val: &Value) {
        let mut raw = serde_json::to_vec(val).expect("serialize test json");
        raw.push(b'\n');
        let _ = writer.write_all(&raw);
        let _ = writer.flush();
    }

    fn read_json_line(reader: &mut BufReader<MemPipeReader>) -> Option<Value> {
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => return None,
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    return serde_json::from_str(trimmed).ok();
                }
                Err(_) => return None,
            }
        }
    }

    type ServerHandler = Box<dyn Fn(usize, BufReader<MemPipeReader>, MemPipeWriter) + Send + Sync>;

    struct ScriptedAcpStarter {
        starts: AtomicUsize,
        shutdowns: Arc<AtomicUsize>,
        recorded_invocations: Mutex<Vec<(String, Vec<String>)>>,
        server_threads: Mutex<Vec<thread::JoinHandle<()>>>,
        handler: Arc<dyn Fn(usize) -> Result<ServerHandler, CoreError> + Send + Sync>,
    }

    impl ScriptedAcpStarter {
        fn new(
            handler: impl Fn(usize) -> Result<ServerHandler, CoreError> + Send + Sync + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                starts: AtomicUsize::new(0),
                shutdowns: Arc::new(AtomicUsize::new(0)),
                recorded_invocations: Mutex::new(Vec::new()),
                server_threads: Mutex::new(Vec::new()),
                handler: Arc::new(handler),
            })
        }

        fn start_count(&self) -> usize {
            self.starts.load(Ordering::Acquire)
        }

        fn shutdown_count(&self) -> usize {
            self.shutdowns.load(Ordering::Acquire)
        }

        fn invocations(&self) -> Vec<(String, Vec<String>)> {
            self.recorded_invocations
                .lock()
                .expect("invocations lock")
                .clone()
        }

        fn join_servers(&self) {
            let handles = std::mem::take(&mut *self.server_threads.lock().expect("threads lock"));
            for h in handles {
                let _ = h.join();
            }
        }
    }

    impl AcpStarter for ScriptedAcpStarter {
        fn start(&self, binary: &str, args: &[String]) -> Result<AcpTransport, CoreError> {
            let idx = self.starts.fetch_add(1, Ordering::AcqRel);
            self.recorded_invocations
                .lock()
                .expect("invocations lock")
                .push((binary.to_string(), args.to_vec()));

            let server_fn = (self.handler)(idx)?;

            let (stdin_r, stdin_w, stdin_ctrl) = mem_pipe();
            let (stdout_r, stdout_w, stdout_ctrl) = mem_pipe();

            let handle = thread::spawn(move || {
                server_fn(idx, BufReader::new(stdin_r), stdout_w);
            });
            self.server_threads
                .lock()
                .expect("threads lock")
                .push(handle);

            let shutdowns = Arc::clone(&self.shutdowns);
            Ok(AcpTransport {
                stdin: Box::new(stdin_w),
                stdout: Box::new(stdout_r),
                stderr: None,
                pid: None,
                shutdown: Box::new(move || {
                    shutdowns.fetch_add(1, Ordering::AcqRel);
                    stdin_ctrl.force_close();
                    stdout_ctrl.force_close();
                }),
            })
        }
    }

    fn recv_until<F>(rx: &mpsc::Receiver<AcpEvent>, timeout: Duration, mut pred: F) -> Vec<AcpEvent>
    where
        F: FnMut(&AcpEvent) -> bool,
    {
        let deadline = Instant::now() + timeout;
        let mut collected = Vec::new();
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or(Duration::ZERO);
            if remaining.is_zero() {
                panic!("timed out waiting for expected AcpEvent; collected: {collected:?}");
            }
            match rx.recv_timeout(remaining) {
                Ok(ev) => {
                    let done = pred(&ev);
                    collected.push(ev);
                    if done {
                        return collected;
                    }
                }
                Err(err) => {
                    panic!(
                        "channel error waiting for AcpEvent ({err:?}); collected: {collected:?}"
                    );
                }
            }
        }
    }

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock after epoch")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "agent_desk_core_acp_mgr_{label}_{}_{unique}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn default_antigravity_config_uses_expected_defaults() {
        let temp = TempDir::new("default-cfg");
        let bin_dir = temp.path().join(".local/bin");
        fs::create_dir_all(&bin_dir).expect("create bin dir");
        let agy_bin = bin_dir.join("agy");
        fs::write(&agy_bin, b"#!/bin/sh\nexit 0\n").expect("write fake agy");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&agy_bin, fs::Permissions::from_mode(0o755))
                .expect("set executable permission");
        }

        let cfg = AcpConfig::default_antigravity(Some(temp.path()));
        assert_eq!(cfg.binary_path, Some(agy_bin));
        assert_eq!(cfg.app_data_dir, "antigravity");
        assert!(!cfg.disable_sandbox);
    }

    #[test]
    fn start_session_initializes_creates_session_streams_updates_and_completes() {
        let starter = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                // 1. initialize
                let init_req = read_json_line(&mut reader).expect("initialize req");
                assert_eq!(init_req["method"], "initialize");
                assert_eq!(init_req["params"]["protocolVersion"], 1);
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );

                // 2. session/new
                let new_req = read_json_line(&mut reader).expect("session/new req");
                assert_eq!(new_req["method"], "session/new");
                assert_eq!(new_req["params"]["cwd"], "/ws/agent-desk/");
                assert_eq!(new_req["params"]["mcpServers"], json!([]));
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": new_req["id"],
                        "result": { "sessionId": "sess-1" }
                    }),
                );

                // 3. session/prompt
                let prompt_req = read_json_line(&mut reader).expect("session/prompt req");
                assert_eq!(prompt_req["method"], "session/prompt");
                assert_eq!(prompt_req["params"]["sessionId"], "sess-1");
                assert_eq!(
                    prompt_req["params"]["prompt"],
                    json!([{ "type": "text", "text": "  hello world\n" }])
                );

                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": "sess-1",
                            "update": {
                                "sessionUpdate": "agent_thought_chunk",
                                "content": { "type": "text", "text": "Thinking..." }
                            }
                        }
                    }),
                );
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": "sess-1",
                            "update": {
                                "sessionUpdate": "tool_call_update",
                                "title": "Reading lib.rs"
                            }
                        }
                    }),
                );
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": "sess-1",
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "content": { "type": "text", "text": "Done!" }
                            }
                        }
                    }),
                );
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": prompt_req["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );

                while read_json_line(&mut reader).is_some() {}
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        // Synchronous validation rejects empty workspace or prompt.
        assert!(matches!(
            manager.start_session("   ".to_string(), "hello".to_string()),
            Err(CoreError::Acp(_))
        ));
        assert!(matches!(
            manager.start_session("/ws/agent-desk".to_string(), " \n ".to_string()),
            Err(CoreError::Acp(_))
        ));

        manager
            .start_session("/ws/agent-desk/".to_string(), "  hello world\n".to_string())
            .expect("start_session should succeed");

        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });

        assert_eq!(starter.start_count(), 1);
        let invocations = starter.invocations();
        assert_eq!(invocations[0].0, "/fake/agy");
        assert_eq!(
            invocations[0].1,
            vec![
                "acp",
                "--app-data-dir",
                "antigravity",
                "--process-per-session",
                "--sandbox",
                "--stdio",
            ]
        );

        assert_eq!(
            events,
            vec![
                AcpEvent::SessionCreated {
                    session_id: "sess-1".to_string(),
                    workspace_path: "/ws/agent-desk/".to_string(),
                    project_name: "agent-desk".to_string(),
                    prompt: "  hello world\n".to_string(),
                    attachments: Vec::new(),
                },
                AcpEvent::Update {
                    session_id: "sess-1".to_string(),
                    kind: AcpUpdateKind::AgentThoughtChunk,
                    text: "Thinking...".to_string(),
                    tool: None,
                },
                AcpEvent::Update {
                    session_id: "sess-1".to_string(),
                    kind: AcpUpdateKind::ToolActivity,
                    text: "Reading lib.rs".to_string(),
                    tool: Some(AcpToolUpdate {
                        title: "Reading lib.rs".to_string(),
                        status: crate::acp::AcpToolStatus::Running,
                        ..AcpToolUpdate::default()
                    }),
                },
                AcpEvent::Update {
                    session_id: "sess-1".to_string(),
                    kind: AcpUpdateKind::AgentMessageChunk,
                    text: "Done!".to_string(),
                    tool: None,
                },
                AcpEvent::TurnCompleted {
                    session_id: "sess-1".to_string(),
                    cancelled: false,
                    error: None,
                },
            ]
        );

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn start_session_emits_session_create_failed_preserving_prompt_on_error() {
        // 1. Missing binary_path
        let unused_starter = ScriptedAcpStarter::new(|_| unreachable!("must not start"));
        let (mgr_missing, rx_missing) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: None,
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: unused_starter.clone(),
        });
        mgr_missing
            .start_session("/ws/repo".to_string(), "  Keep my prompt! ".to_string())
            .expect("valid args spawn async worker");
        let events = recv_until(&rx_missing, Duration::from_secs(2), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        });
        assert_eq!(unused_starter.start_count(), 0);
        match &events[0] {
            AcpEvent::SessionCreateFailed {
                workspace_path,
                prompt,
                error,
            } => {
                assert_eq!(workspace_path, "/ws/repo");
                assert_eq!(prompt, "  Keep my prompt! ");
                assert!(!error.is_empty());
            }
            other => panic!("expected SessionCreateFailed, got {other:?}"),
        }
        mgr_missing.shutdown();

        // 2. Starter returns error
        let fail_starter = ScriptedAcpStarter::new(|_| {
            Err(CoreError::Acp(
                "spawn failed: permission denied".to_string(),
            ))
        });
        let (mgr_spawn_err, rx_spawn_err) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: true,
            agent_type: AgentType::Antigravity,
            starter: fail_starter,
        });
        mgr_spawn_err
            .start_session("/ws/repo".to_string(), "prompt on starter err".to_string())
            .expect("spawn error runs asynchronously");
        let events = recv_until(&rx_spawn_err, Duration::from_secs(2), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        });
        match &events[0] {
            AcpEvent::SessionCreateFailed { prompt, error, .. } => {
                assert_eq!(prompt, "prompt on starter err");
                assert!(error.contains("spawn failed"));
            }
            other => panic!("expected SessionCreateFailed, got {other:?}"),
        }
        mgr_spawn_err.shutdown();

        // 3. session/new RPC error
        let rpc_err_starter = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("init");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );
                let new_req = read_json_line(&mut reader).expect("session/new");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": new_req["id"],
                        "error": { "code": -32000, "message": "workspace unavailable" }
                    }),
                );
                while read_json_line(&mut reader).is_some() {}
            }))
        });
        let (mgr_rpc_err, rx_rpc_err) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: rpc_err_starter.clone(),
        });
        mgr_rpc_err
            .start_session("/ws/repo".to_string(), "prompt on rpc err".to_string())
            .expect("session/new rpc error runs asynchronously");
        let events = recv_until(&rx_rpc_err, Duration::from_secs(2), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        });
        let failed = events
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::SessionCreateFailed {
                    workspace_path,
                    prompt,
                    error,
                } => Some((workspace_path, prompt, error)),
                _ => None,
            })
            .expect("must emit SessionCreateFailed");
        assert_eq!(failed.0, "/ws/repo");
        assert_eq!(failed.1, "prompt on rpc err");
        assert!(failed.2.contains("workspace unavailable"));
        mgr_rpc_err.shutdown();
        rpc_err_starter.join_servers();
    }

    #[test]
    fn send_prompt_loads_once_rejects_concurrent_turn_and_handles_permission_approval() {
        let load_calls = Arc::new(AtomicUsize::new(0));
        let load_calls_srv = Arc::clone(&load_calls);

        let starter = ScriptedAcpStarter::new(move |_| {
            let load_calls_srv = Arc::clone(&load_calls_srv);
            Ok(Box::new(move |_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );

                // First turn: session/load
                let load_req = read_json_line(&mut reader).expect("session/load");
                assert_eq!(load_req["method"], "session/load");
                assert_eq!(load_req["params"]["sessionId"], "sess-42");
                assert_eq!(load_req["params"]["cwd"], "/ws/repo");
                load_calls_srv.fetch_add(1, Ordering::AcqRel);
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": load_req["id"],
                        "result": {}
                    }),
                );

                // First turn: session/prompt -> send unknown method + permission request
                let p1 = read_json_line(&mut reader).expect("prompt 1");
                assert_eq!(p1["method"], "session/prompt");

                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 700,
                        "method": "unknown/callback",
                        "params": {}
                    }),
                );
                let unk_resp = read_json_line(&mut reader).expect("unknown error resp");
                assert_eq!(unk_resp["id"], 700);
                assert_eq!(unk_resp["error"]["code"], -32601);

                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 701,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-42",
                            "toolCall": {
                                "toolCallId": "tc-1",
                                "kind": "run_command",
                                "title": "",
                                "rawInput": { "CommandLine": "cargo test" }
                            },
                            "options": [
                                { "optionId": "allow-once-id", "name": "Allow once", "kind": "allow_once" },
                                { "optionId": "reject-once-id", "name": "Reject once", "kind": "reject_once" }
                            ]
                        }
                    }),
                );

                let perm_resp = read_json_line(&mut reader).expect("permission resp");
                assert_eq!(perm_resp["id"], 701);
                assert_eq!(
                    perm_resp["result"],
                    json!({
                        "outcome": { "outcome": "selected", "optionId": "allow-once-id" }
                    })
                );

                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": p1["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );

                // Second turn: must go straight to session/prompt (NO second session/load)
                let p2 = read_json_line(&mut reader).expect("prompt 2");
                assert_eq!(p2["method"], "session/prompt");
                assert_eq!(p2["params"]["sessionId"], "sess-42");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": p2["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );

                while read_json_line(&mut reader).is_some() {}
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        assert!(matches!(
            manager.send_prompt("  ".to_string(), "/ws/repo".to_string(), "hi".to_string()),
            Err(CoreError::Acp(_))
        ));
        assert!(matches!(
            manager.send_prompt(
                "sess-42".to_string(),
                "/ws/repo".to_string(),
                "  ".to_string()
            ),
            Err(CoreError::Acp(_))
        ));

        manager
            .send_prompt(
                "sess-42".to_string(),
                "/ws/repo".to_string(),
                "first prompt".to_string(),
            )
            .expect("first prompt starts");

        // Concurrent turn on same session must be rejected immediately.
        let dup_err = manager
            .send_prompt(
                "sess-42".to_string(),
                "/ws/repo".to_string(),
                "concurrent prompt".to_string(),
            )
            .expect_err("concurrent turn must fail");
        assert!(matches!(dup_err, CoreError::Acp(_)));

        let events_until_perm = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });
        assert!(matches!(
            &events_until_perm[0],
            AcpEvent::TurnStarted {
                session_id, prompt, ..
            } if session_id == "sess-42" && prompt == "first prompt"
        ));
        let perm_info = events_until_perm
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.clone()),
                _ => None,
            })
            .expect("PermissionRequested present");
        assert_eq!(perm_info.session_id, "sess-42");
        assert_eq!(perm_info.tool_name, "run_command");
        assert_eq!(perm_info.summary, "cargo test");

        manager
            .decide_permission(&perm_info.id, true)
            .expect("decide_permission should succeed");

        let events_turn_1 = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(events_turn_1.contains(&AcpEvent::PermissionResolved {
            perm_id: perm_info.id.clone(),
            session_id: "sess-42".to_string(),
        }));
        assert!(events_turn_1.contains(&AcpEvent::TurnCompleted {
            session_id: "sess-42".to_string(),
            cancelled: false,
            error: None,
        }));

        // Second turn reuses loaded session without session/load.
        manager
            .send_prompt(
                "sess-42".to_string(),
                "/ws/repo".to_string(),
                "second prompt".to_string(),
            )
            .expect("second prompt starts");

        let events_turn_2 = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert_eq!(
            events_turn_2,
            vec![
                AcpEvent::TurnStarted {
                    session_id: "sess-42".to_string(),
                    prompt: "second prompt".to_string(),
                    attachments: Vec::new(),
                },
                AcpEvent::TurnCompleted {
                    session_id: "sess-42".to_string(),
                    cancelled: false,
                    error: None,
                },
            ]
        );
        assert_eq!(starter.start_count(), 1);
        assert_eq!(load_calls.load(Ordering::Acquire), 1);

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn cancel_session_cancels_pending_permission_and_completes_cancelled() {
        let saw_perm_cancelled = Arc::new(AtomicBool::new(false));
        let saw_session_cancel = Arc::new(AtomicBool::new(false));
        let saw_perm_c = Arc::clone(&saw_perm_cancelled);
        let saw_sess_c = Arc::clone(&saw_session_cancel);

        let starter = ScriptedAcpStarter::new(move |_| {
            let saw_perm_c = Arc::clone(&saw_perm_c);
            let saw_sess_c = Arc::clone(&saw_sess_c);
            Ok(Box::new(move |_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );

                let load_req = read_json_line(&mut reader).expect("session/load");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": load_req["id"],
                        "result": {}
                    }),
                );

                let _prompt_req = read_json_line(&mut reader).expect("session/prompt");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 55,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-cancel",
                            "toolCall": {
                                "toolCallId": "tc-c",
                                "kind": "run_command",
                                "title": "rm -rf /tmp/x"
                            },
                            "options": [
                                { "optionId": "allow-1", "name": "Allow", "kind": "allow_once" }
                            ]
                        }
                    }),
                );

                // Expect permission cancelled response and session/cancel notification.
                while let Some(msg) = read_json_line(&mut reader) {
                    if msg.get("id") == Some(&json!(55))
                        && msg["result"]["outcome"]["outcome"] == "cancelled"
                    {
                        saw_perm_c.store(true, Ordering::Release);
                    }
                    if msg.get("method") == Some(&json!("session/cancel"))
                        && msg["params"]["sessionId"] == "sess-cancel"
                    {
                        saw_sess_c.store(true, Ordering::Release);
                    }
                    if saw_perm_c.load(Ordering::Acquire) && saw_sess_c.load(Ordering::Acquire) {
                        break;
                    }
                }
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        manager
            .send_prompt(
                "sess-cancel".to_string(),
                "/ws/repo".to_string(),
                "run command".to_string(),
            )
            .expect("send_prompt succeeds");

        let pre_cancel = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });
        let perm_id = pre_cancel
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.id.clone()),
                _ => None,
            })
            .expect("permission requested");

        manager
            .cancel_session("sess-cancel")
            .expect("cancel_session succeeds");

        let post_cancel = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(post_cancel.contains(&AcpEvent::PermissionResolved {
            perm_id: perm_id.clone(),
            session_id: "sess-cancel".to_string(),
        }));
        assert!(post_cancel.contains(&AcpEvent::TurnCompleted {
            session_id: "sess-cancel".to_string(),
            cancelled: true,
            error: None,
        }));

        // Resolving an already-cancelled permission must error.
        assert!(matches!(
            manager.decide_permission(&perm_id, true),
            Err(CoreError::Acp(_))
        ));

        starter.join_servers();
        assert!(saw_perm_cancelled.load(Ordering::Acquire));
        assert!(saw_session_cancel.load(Ordering::Acquire));
        manager.shutdown();
    }

    #[test]
    fn shutdown_cleans_up_process_and_cancels_pending_permissions() {
        let saw_perm_cancelled = Arc::new(AtomicBool::new(false));
        let saw_perm_c = Arc::clone(&saw_perm_cancelled);

        let starter = ScriptedAcpStarter::new(move |_| {
            let saw_perm_c = Arc::clone(&saw_perm_c);
            Ok(Box::new(move |_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );
                let load_req = read_json_line(&mut reader).expect("session/load");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": load_req["id"],
                        "result": {}
                    }),
                );
                let _prompt_req = read_json_line(&mut reader).expect("session/prompt");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 88,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-shut",
                            "toolCall": { "toolCallId": "tc-s", "title": "Write file" },
                            "options": [
                                { "optionId": "allow-1", "name": "Allow", "kind": "allow_once" }
                            ]
                        }
                    }),
                );

                while let Some(msg) = read_json_line(&mut reader) {
                    if msg.get("id") == Some(&json!(88))
                        && msg["result"]["outcome"]["outcome"] == "cancelled"
                    {
                        saw_perm_c.store(true, Ordering::Release);
                    }
                }
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        manager
            .send_prompt(
                "sess-shut".to_string(),
                "/ws/repo".to_string(),
                "hang on perm".to_string(),
            )
            .expect("send_prompt succeeds");

        let pre_shut = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });
        let perm_id = pre_shut
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.id.clone()),
                _ => None,
            })
            .expect("permission requested");

        // Idempotent shutdown
        manager.shutdown();
        manager.shutdown();

        // Join server thread before reading its atomic flag so buffered stdin lines are fully drained.
        starter.join_servers();

        let post_shut = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(post_shut.contains(&AcpEvent::PermissionResolved {
            perm_id,
            session_id: "sess-shut".to_string(),
        }));
        assert!(saw_perm_cancelled.load(Ordering::Acquire));
        assert_eq!(starter.shutdown_count(), 1);

        // Post-shutdown dispatch must fail cleanly.
        assert!(matches!(
            manager.start_session("/ws/repo".to_string(), "after".to_string()),
            Err(CoreError::Acp(_))
        ));
        assert!(matches!(
            manager.send_prompt("s".to_string(), "/ws/repo".to_string(), "after".to_string()),
            Err(CoreError::Acp(_))
        ));
    }

    #[test]
    fn process_restart_after_eof_clears_loaded_sessions_and_pending_permissions() {
        let load_calls = Arc::new(AtomicUsize::new(0));
        let load_calls_srv = Arc::clone(&load_calls);

        let starter = ScriptedAcpStarter::new(move |idx| {
            let load_calls_srv = Arc::clone(&load_calls_srv);
            Ok(Box::new(move |_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );

                let load_req = read_json_line(&mut reader).expect("session/load");
                assert_eq!(load_req["method"], "session/load");
                load_calls_srv.fetch_add(1, Ordering::AcqRel);
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": load_req["id"],
                        "result": {}
                    }),
                );

                let p = read_json_line(&mut reader).expect("session/prompt");
                if idx == 0 {
                    // First process sends a permission request and crashes (EOF) without replying.
                    write_json_line(
                        &mut writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": 901,
                            "method": "session/request_permission",
                            "params": {
                                "sessionId": "sess-eof",
                                "toolCall": { "toolCallId": "tc-e", "title": "Need perm" },
                                "options": [{ "optionId": "a", "name": "Allow", "kind": "allow_once" }]
                            }
                        }),
                    );
                    // Wait until client receives PermissionRequested? Actually dropping writer after
                    // a tiny pause or letting test wait for PermissionRequested first?
                    // Better: read nothing or wait until test drops / closes? Wait: if we wait for
                    // another prompt? No, test triggers crash? Let's wait for a brief moment ONLY
                    // after PermissionRequested is received? No, send permission AND immediately exit
                    // OR wait for session/cancel?
                    // To test EOF clearing pending permissions cleanly without timing flakiness,
                    // wait on a second dummy line or send permission and exit on EOF? If we wait
                    // for client to NOT answer, we can wait for a second message? No, if we exit
                    // right after writing PermissionRequested, stdout_loop reads PermissionRequested
                    // first (emitting PermissionRequested) and then reads EOF (emitting PermissionResolved
                    // + ProcessExited)! Both events are in order in stdout!
                    drop(writer);
                    return;
                }

                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": p["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );
                while read_json_line(&mut reader).is_some() {}
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        manager
            .send_prompt(
                "sess-eof".to_string(),
                "/ws/repo".to_string(),
                "turn 1".to_string(),
            )
            .expect("turn 1 starts");

        // Wait until both TurnCompleted and ProcessExited arrive for crashed proc 0.
        let mut turn1_events = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !(turn1_events
            .iter()
            .any(|e| matches!(e, AcpEvent::TurnCompleted { .. }))
            && turn1_events
                .iter()
                .any(|e| matches!(e, AcpEvent::ProcessExited { .. })))
        {
            let rem = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or(Duration::ZERO);
            assert!(!rem.is_zero(), "timed out; got {turn1_events:?}");
            turn1_events.push(rx.recv_timeout(rem).expect("event before timeout"));
        }

        let perm_id = turn1_events
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.id.clone()),
                _ => None,
            })
            .expect("PermissionRequested emitted before EOF");
        assert!(turn1_events.contains(&AcpEvent::PermissionResolved {
            perm_id,
            session_id: "sess-eof".to_string(),
        }));
        assert!(turn1_events.iter().any(|ev| matches!(
            ev,
            AcpEvent::TurnCompleted {
                session_id,
                cancelled: false,
                error: Some(_),
            } if session_id == "sess-eof"
        )));

        // Second turn must spawn a fresh process and re-run session/load.
        manager
            .send_prompt(
                "sess-eof".to_string(),
                "/ws/repo".to_string(),
                "turn 2".to_string(),
            )
            .expect("turn 2 starts on fresh process");

        let turn2_events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(turn2_events.contains(&AcpEvent::TurnCompleted {
            session_id: "sess-eof".to_string(),
            cancelled: false,
            error: None,
        }));
        assert_eq!(starter.start_count(), 2);
        assert_eq!(load_calls.load(Ordering::Acquire), 2);

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn concurrent_turns_share_single_initialized_process() {
        let starter = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize");
                // Slight delay on initialize to ensure both threads contend on `init_mu`.
                thread::sleep(Duration::from_millis(30));
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );

                while let Some(msg) = read_json_line(&mut reader) {
                    match msg["method"].as_str() {
                        Some("session/load") => {
                            write_json_line(
                                &mut writer,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": msg["id"],
                                    "result": {}
                                }),
                            );
                        }
                        Some("session/prompt") => {
                            write_json_line(
                                &mut writer,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": msg["id"],
                                    "result": { "stopReason": "end_turn" }
                                }),
                            );
                        }
                        _ => {}
                    }
                }
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        manager
            .send_prompt("s-a".to_string(), "/ws/a".to_string(), "hi a".to_string())
            .expect("s-a starts");
        manager
            .send_prompt("s-b".to_string(), "/ws/b".to_string(), "hi b".to_string())
            .expect("s-b starts");

        let mut completed = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while completed.len() < 2 {
            let rem = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or(Duration::ZERO);
            assert!(!rem.is_zero(), "timed out; completed: {completed:?}");
            if let AcpEvent::TurnCompleted {
                session_id,
                cancelled,
                error,
            } = rx.recv_timeout(rem).expect("event")
            {
                assert!(!cancelled);
                assert_eq!(error, None);
                completed.push(session_id);
            }
        }

        assert_eq!(starter.start_count(), 1);
        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn start_session_to_cancel_session_race_completes_cancelled() {
        let starter = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );
                let new_req = read_json_line(&mut reader).expect("session/new");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": new_req["id"],
                        "result": { "sessionId": "sess-race" }
                    }),
                );
                // Swallow session/prompt without replying (cancelled by client).
                while read_json_line(&mut reader).is_some() {}
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        manager
            .start_session("/ws/race".to_string(), "go".to_string())
            .expect("start_session succeeds");

        let created = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreated { .. })
        });
        let session_id = created
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::SessionCreated { session_id, .. } => Some(session_id.clone()),
                _ => None,
            })
            .expect("SessionCreated received");

        manager
            .cancel_session(&session_id)
            .expect("immediate cancel_session succeeds");

        let done = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert_eq!(
            done,
            vec![AcpEvent::TurnCompleted {
                session_id,
                cancelled: true,
                error: None,
            }]
        );

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn drop_cleans_up_process_and_pending_permissions() {
        let starter = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );
                let load_req = read_json_line(&mut reader).expect("session/load");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": load_req["id"],
                        "result": {}
                    }),
                );
                let _prompt_req = read_json_line(&mut reader).expect("session/prompt");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 44,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-drop",
                            "toolCall": { "toolCallId": "tc-d", "title": "Drop test" },
                            "options": [{ "optionId": "a", "name": "Allow", "kind": "allow_once" }]
                        }
                    }),
                );
                while read_json_line(&mut reader).is_some() {}
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        manager
            .send_prompt(
                "sess-drop".to_string(),
                "/ws/repo".to_string(),
                "drop".to_string(),
            )
            .expect("send_prompt succeeds");

        recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });

        drop(manager);
        assert_eq!(starter.shutdown_count(), 1);
        starter.join_servers();
    }

    #[test]
    fn decide_permission_deny_selects_reject_option_or_falls_back_to_cancelled() {
        let starter = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );
                let load_req = read_json_line(&mut reader).expect("session/load");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": load_req["id"],
                        "result": {}
                    }),
                );
                let prompt_req = read_json_line(&mut reader).expect("session/prompt");

                // 1. Permission with explicit reject_once option
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 201,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-deny",
                            "toolCall": { "toolCallId": "tc-1", "title": "Delete file" },
                            "options": [
                                { "optionId": "allow-1", "name": "Allow", "kind": "allow_once" },
                                { "optionId": "deny-1", "name": "Reject", "kind": "reject_once" }
                            ]
                        }
                    }),
                );
                let resp1 = read_json_line(&mut reader).expect("deny resp 1");
                assert_eq!(resp1["id"], 201);
                assert_eq!(
                    resp1["result"],
                    json!({ "outcome": { "outcome": "selected", "optionId": "deny-1" } })
                );

                // 2. Allow-only permission -> denying must fall back to outcome: cancelled
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 202,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-deny",
                            "toolCall": { "toolCallId": "tc-2", "title": "Allow-only tool" },
                            "options": [
                                { "optionId": "allow-only", "name": "Allow once", "kind": "allow_once" }
                            ]
                        }
                    }),
                );
                let resp2 = read_json_line(&mut reader).expect("deny resp 2");
                assert_eq!(resp2["id"], 202);
                assert_eq!(
                    resp2["result"],
                    json!({ "outcome": { "outcome": "cancelled" } })
                );

                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": prompt_req["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );
                while read_json_line(&mut reader).is_some() {}
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        manager
            .send_prompt(
                "sess-deny".to_string(),
                "/ws/repo".to_string(),
                "test deny".to_string(),
            )
            .expect("send_prompt succeeds");

        let ev1 = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });
        let perm1 = ev1
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.id.clone()),
                _ => None,
            })
            .expect("perm1");
        manager
            .decide_permission(&perm1, false)
            .expect("deny perm1 succeeds");

        let ev2 = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });
        let perm2 = ev2
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.id.clone()),
                _ => None,
            })
            .expect("perm2");
        manager
            .decide_permission(&perm2, false)
            .expect("deny perm2 falls back to cancelled");

        let done = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(done.contains(&AcpEvent::PermissionResolved {
            perm_id: perm2,
            session_id: "sess-deny".to_string(),
        }));
        assert!(done.contains(&AcpEvent::TurnCompleted {
            session_id: "sess-deny".to_string(),
            cancelled: false,
            error: None,
        }));

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn late_permission_after_cancel_and_turn_completed_is_auto_cancelled() {
        let (completed_tx, completed_rx) = mpsc::channel();
        let (late_checked_tx, late_checked_rx) = mpsc::channel();
        let completed_rx = Arc::new(Mutex::new(completed_rx));

        let starter = ScriptedAcpStarter::new(move |_| {
            let completed_rx = Arc::clone(&completed_rx);
            let late_checked_tx = late_checked_tx.clone();
            Ok(Box::new(move |_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );
                let load_req = read_json_line(&mut reader).expect("session/load");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": load_req["id"],
                        "result": {}
                    }),
                );

                // 1. Read prompt 1, emit an update so test knows prompt 1 is in flight, then read session/cancel.
                let p1 = read_json_line(&mut reader).expect("prompt 1");
                assert_eq!(p1["method"], "session/prompt");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": "sess-late",
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "content": { "type": "text", "text": "in-flight" }
                            }
                        }
                    }),
                );
                let cancel_notif = read_json_line(&mut reader).expect("session/cancel");
                assert_eq!(cancel_notif["method"], "session/cancel");

                // Wait until test confirms TurnCompleted already ran on client (`active_turns` removed).
                completed_rx
                    .lock()
                    .expect("completed_rx lock")
                    .recv_timeout(Duration::from_secs(2))
                    .expect("test signals TurnCompleted observed");

                // 2. Send a late pipelined permission request for the already-completed session.
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 601,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-late",
                            "toolCall": { "toolCallId": "tc-late", "title": "Late tool" },
                            "options": [
                                { "optionId": "allow-1", "name": "Allow", "kind": "allow_once" }
                            ]
                        }
                    }),
                );
                let late_resp = read_json_line(&mut reader).expect("late perm cancelled resp");
                assert_eq!(late_resp["id"], 601);
                assert_eq!(
                    late_resp["result"],
                    json!({ "outcome": { "outcome": "cancelled" } })
                );

                // 3. Also verify empty sessionId permission with no active turns is auto-cancelled.
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 602,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "",
                            "toolCall": { "toolCallId": "tc-empty", "title": "Orphan empty sid" },
                            "options": [
                                { "optionId": "allow-1", "name": "Allow", "kind": "allow_once" }
                            ]
                        }
                    }),
                );
                let empty_resp =
                    read_json_line(&mut reader).expect("empty sid perm cancelled resp");
                assert_eq!(empty_resp["id"], 602);
                assert_eq!(
                    empty_resp["result"],
                    json!({ "outcome": { "outcome": "cancelled" } })
                );

                let _ = late_checked_tx.send(());

                // 4. Subsequent prompt on the same session completes cleanly with no leaked perms.
                let p2 = read_json_line(&mut reader).expect("prompt 2");
                assert_eq!(p2["method"], "session/prompt");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": p2["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );
                while read_json_line(&mut reader).is_some() {}
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        manager
            .send_prompt(
                "sess-late".to_string(),
                "/ws/repo".to_string(),
                "turn 1".to_string(),
            )
            .expect("send_prompt 1 succeeds");

        recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::Update { .. })
        });
        manager
            .cancel_session("sess-late")
            .expect("cancel_session succeeds");

        let turn1_done = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert_eq!(
            turn1_done,
            vec![AcpEvent::TurnCompleted {
                session_id: "sess-late".to_string(),
                cancelled: true,
                error: None,
            }]
        );

        // Now `finish_turn` has already removed `sess-late` from `active_turns`.
        completed_tx.send(()).expect("signal TurnCompleted");

        // Wait until the server confirms both late permission requests were answered with cancelled.
        if let Err(err) = late_checked_rx.recv_timeout(Duration::from_secs(1)) {
            let leaked: Vec<_> = rx.try_iter().collect();
            panic!("late permissions were not auto-cancelled ({err:?}); leaked events: {leaked:?}");
        }

        // Follow-up turn on the same process must observe zero leaked PermissionRequested events.
        manager
            .send_prompt(
                "sess-late".to_string(),
                "/ws/repo".to_string(),
                "turn 2".to_string(),
            )
            .expect("send_prompt 2 succeeds");

        let turn2_events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert_eq!(
            turn2_events,
            vec![
                AcpEvent::TurnStarted {
                    session_id: "sess-late".to_string(),
                    prompt: "turn 2".to_string(),
                    attachments: Vec::new(),
                },
                AcpEvent::TurnCompleted {
                    session_id: "sess-late".to_string(),
                    cancelled: false,
                    error: None,
                },
            ]
        );

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn start_session_and_send_prompt_discover_models_and_call_set_model_only_when_changed() {
        let seen_methods: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_for_server = Arc::clone(&seen_methods);

        let starter = ScriptedAcpStarter::new(move |_| {
            let seen = Arc::clone(&seen_for_server);
            Ok(Box::new(move |_, mut reader, mut writer| {
                while let Some(req) = read_json_line(&mut reader) {
                    let method = req["method"].as_str().unwrap_or("").to_string();
                    let params = req["params"].clone();
                    seen.lock()
                        .expect("seen lock")
                        .push((method.clone(), params));

                    match method.as_str() {
                        "initialize" => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": { "protocolVersion": 1 }
                            }),
                        ),
                        "session/new" => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": {
                                    "sessionId": "sess-1",
                                    "models": {
                                        "currentModelId": "claude-sonnet",
                                        "availableModels": [
                                            { "modelId": "claude-sonnet", "name": "Claude Sonnet" },
                                            { "modelId": "gemini-pro", "name": "Gemini Pro" }
                                        ]
                                    }
                                }
                            }),
                        ),
                        "session/load" => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": {
                                    "models": {
                                        "currentModelId": "claude-sonnet",
                                        "availableModels": [
                                            { "modelId": "claude-sonnet", "name": "Claude Sonnet" },
                                            { "modelId": "gemini-pro", "name": "Gemini Pro" }
                                        ]
                                    }
                                }
                            }),
                        ),
                        "session/set_model" => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": {}
                            }),
                        ),
                        "session/prompt" => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": { "stopReason": "end_turn" }
                            }),
                        ),
                        other => panic!("unexpected RPC method: {other}"),
                    }
                }
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        let expected_models = vec![
            AgentModelInfo {
                id: "claude-sonnet".to_string(),
                name: "Claude Sonnet".to_string(),
                provider: String::new(),
                is_default: true,
            },
            AgentModelInfo {
                id: "gemini-pro".to_string(),
                name: "Gemini Pro".to_string(),
                provider: String::new(),
                is_default: false,
            },
        ];

        // 1. start_session_with_model requests a non-default model -> discovers models and calls session/set_model.
        manager
            .start_session_with_model(
                "/ws/repo".to_string(),
                "turn 1".to_string(),
                Some("gemini-pro".to_string()),
            )
            .expect("start_session_with_model succeeds");

        let ev1 = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(ev1.contains(&AcpEvent::ModelsDiscovered {
            agent_type: Some(AgentType::Antigravity),
            session_id: Some("sess-1".to_string()),
            models: expected_models.clone(),
            current_model_id: Some("claude-sonnet".to_string()),
        }));
        assert!(ev1.contains(&AcpEvent::ModelsDiscovered {
            agent_type: Some(AgentType::Antigravity),
            session_id: Some("sess-1".to_string()),
            models: Vec::new(),
            current_model_id: Some("gemini-pro".to_string()),
        }));
        assert!(ev1.contains(&AcpEvent::TurnCompleted {
            session_id: "sess-1".to_string(),
            cancelled: false,
            error: None,
        }));

        // 2. Follow-up send_prompt_with_model with the same model skips session/set_model.
        manager
            .send_prompt_with_model(
                "sess-1".to_string(),
                "/ws/repo".to_string(),
                "turn 2 same model".to_string(),
                Some("  gemini-pro  ".to_string()),
            )
            .expect("send_prompt_with_model same model succeeds");
        let ev2 = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(ev2.contains(&AcpEvent::TurnCompleted {
            session_id: "sess-1".to_string(),
            cancelled: false,
            error: None,
        }));

        // 3. Switching back to claude-sonnet calls session/set_model again.
        manager
            .send_prompt_with_model(
                "sess-1".to_string(),
                "/ws/repo".to_string(),
                "turn 3 switch model".to_string(),
                Some("claude-sonnet".to_string()),
            )
            .expect("send_prompt_with_model switch succeeds");
        let ev3 = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(ev3.contains(&AcpEvent::TurnCompleted {
            session_id: "sess-1".to_string(),
            cancelled: false,
            error: None,
        }));

        // 4. Unloaded session calls session/load, emits ModelsDiscovered, and skips set_model when matching currentModelId.
        manager
            .send_prompt_with_model(
                "sess-2".to_string(),
                "/ws/repo".to_string(),
                "turn 4 loaded default".to_string(),
                Some("claude-sonnet".to_string()),
            )
            .expect("send_prompt_with_model on sess-2 succeeds");
        let ev4 = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(ev4.contains(&AcpEvent::ModelsDiscovered {
            agent_type: Some(AgentType::Antigravity),
            session_id: Some("sess-2".to_string()),
            models: expected_models,
            current_model_id: Some("claude-sonnet".to_string()),
        }));
        assert!(ev4.contains(&AcpEvent::TurnCompleted {
            session_id: "sess-2".to_string(),
            cancelled: false,
            error: None,
        }));

        let recorded = seen_methods.lock().expect("seen lock").clone();
        let method_names: Vec<&str> = recorded.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(
            method_names,
            vec![
                "initialize",
                "session/new",
                "session/set_model",
                "session/prompt",
                "session/prompt",
                "session/set_model",
                "session/prompt",
                "session/load",
                "session/prompt",
            ]
        );
        assert_eq!(
            recorded[2].1,
            json!({ "sessionId": "sess-1", "modelId": "gemini-pro" })
        );
        assert_eq!(
            recorded[5].1,
            json!({ "sessionId": "sess-1", "modelId": "claude-sonnet" })
        );

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn set_model_error_finishes_turn_and_process_restart_clears_session_models() {
        let seen_by_proc: Arc<Mutex<Vec<(usize, String, Value)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let seen_for_server = Arc::clone(&seen_by_proc);

        let starter = ScriptedAcpStarter::new(move |_| {
            let seen = Arc::clone(&seen_for_server);
            Ok(Box::new(move |proc_idx, mut reader, mut writer| {
                while let Some(req) = read_json_line(&mut reader) {
                    let method = req["method"].as_str().unwrap_or("").to_string();
                    let params = req["params"].clone();
                    seen.lock().expect("seen lock").push((
                        proc_idx,
                        method.clone(),
                        params.clone(),
                    ));

                    match method.as_str() {
                        "initialize" => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": { "protocolVersion": 1 }
                            }),
                        ),
                        "session/new" => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": {
                                    "sessionId": "sess-err",
                                    "models": {
                                        "currentModelId": "claude-sonnet",
                                        "availableModels": [
                                            { "modelId": "claude-sonnet", "name": "Claude Sonnet" },
                                            { "modelId": "gemini-pro", "name": "Gemini Pro" }
                                        ]
                                    }
                                }
                            }),
                        ),
                        "session/load" => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": {
                                    "models": {
                                        "currentModelId": "claude-sonnet",
                                        "availableModels": [
                                            { "modelId": "claude-sonnet", "name": "Claude Sonnet" },
                                            { "modelId": "gemini-pro", "name": "Gemini Pro" }
                                        ]
                                    }
                                }
                            }),
                        ),
                        "session/set_model" => {
                            if params["modelId"] == "bad-model" {
                                write_json_line(
                                    &mut writer,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "id": req["id"],
                                        "error": { "code": -32602, "message": "unknown model" }
                                    }),
                                );
                            } else {
                                write_json_line(
                                    &mut writer,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "id": req["id"],
                                        "result": {}
                                    }),
                                );
                            }
                        }
                        "session/prompt" => {
                            if proc_idx == 0 && params["prompt"][0]["text"] == "crash now" {
                                // Simulate unexpected process crash before answering prompt.
                                drop(writer);
                                return;
                            }
                            write_json_line(
                                &mut writer,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": req["id"],
                                    "result": { "stopReason": "end_turn" }
                                }),
                            );
                        }
                        other => panic!("unexpected RPC method: {other}"),
                    }
                }
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        // 1. start_session_with_model fails at session/set_model -> finishes turn cleanly without session/prompt.
        manager
            .start_session_with_model(
                "/ws/repo".to_string(),
                "bad model turn".to_string(),
                Some("bad-model".to_string()),
            )
            .expect("start_session_with_model enqueues worker");
        let ev1 = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(ev1.iter().any(|ev| matches!(
            ev,
            AcpEvent::TurnCompleted {
                session_id,
                cancelled: false,
                error: Some(err),
            } if session_id == "sess-err" && err.contains("unknown model")
        )));

        // 2. Subsequent turn switches to gemini-pro and crashes the subprocess.
        manager
            .send_prompt_with_model(
                "sess-err".to_string(),
                "/ws/repo".to_string(),
                "crash now".to_string(),
                Some("gemini-pro".to_string()),
            )
            .expect("send_prompt_with_model crash turn succeeds");
        let mut saw_completed = false;
        let mut saw_exited = false;
        let _ = recv_until(&rx, Duration::from_secs(3), |ev| {
            if matches!(ev, AcpEvent::TurnCompleted { .. }) {
                saw_completed = true;
            }
            if matches!(ev, AcpEvent::ProcessExited { .. }) {
                saw_exited = true;
            }
            saw_completed && saw_exited
        });

        // 3. After subprocess exit & restart, session_models was cleared so requesting gemini-pro calls set_model again.
        manager
            .send_prompt_with_model(
                "sess-err".to_string(),
                "/ws/repo".to_string(),
                "after restart".to_string(),
                Some("gemini-pro".to_string()),
            )
            .expect("send_prompt_with_model after restart succeeds");
        let ev3 = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(ev3.contains(&AcpEvent::TurnCompleted {
            session_id: "sess-err".to_string(),
            cancelled: false,
            error: None,
        }));

        assert_eq!(starter.start_count(), 2);
        let recorded = seen_by_proc.lock().expect("seen lock").clone();
        let proc0_methods: Vec<&str> = recorded
            .iter()
            .filter(|(idx, _, _)| *idx == 0)
            .map(|(_, m, _)| m.as_str())
            .collect();
        assert_eq!(
            proc0_methods,
            vec![
                "initialize",
                "session/new",
                "session/set_model",
                "session/set_model",
                "session/prompt",
            ]
        );
        let proc1_methods: Vec<&str> = recorded
            .iter()
            .filter(|(idx, _, _)| *idx == 1)
            .map(|(_, m, _)| m.as_str())
            .collect();
        assert_eq!(
            proc1_methods,
            vec![
                "initialize",
                "session/load",
                "session/set_model",
                "session/prompt",
            ]
        );

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn subscribe_fans_out_events_to_multiple_receivers_and_prunes_dropped_ones() {
        let starter = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_proc_idx, mut reader, mut writer| {
                while let Some(req) = read_json_line(&mut reader) {
                    let method = req["method"].as_str().unwrap_or("");
                    match method {
                        "initialize" => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": { "protocolVersion": 1 }
                            }),
                        ),
                        "session/new" => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": { "sessionId": "sess-fanout" }
                            }),
                        ),
                        "session/prompt" => {
                            write_json_line(
                                &mut writer,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "method": "session/update",
                                    "params": {
                                        "sessionId": "sess-fanout",
                                        "update": {
                                            "sessionUpdate": "agent_message_chunk",
                                            "content": { "type": "text", "text": "hello fanout" }
                                        }
                                    }
                                }),
                            );
                            write_json_line(
                                &mut writer,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": req["id"],
                                    "result": { "stopReason": "end_turn" }
                                }),
                            );
                        }
                        other => panic!("unexpected RPC method: {other}"),
                    }
                }
            }))
        });

        let (manager, primary_rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        let sub1 = manager.subscribe();
        let sub2 = manager.subscribe();
        drop(sub2);

        manager
            .start_session("/ws/demo".to_string(), "ping all".to_string())
            .expect("start_session should succeed");

        let primary_events = recv_until(&primary_rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        let sub1_events = recv_until(&sub1, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });

        let expected = vec![
            AcpEvent::SessionCreated {
                session_id: "sess-fanout".to_string(),
                workspace_path: "/ws/demo".to_string(),
                project_name: "demo".to_string(),
                prompt: "ping all".to_string(),
                attachments: Vec::new(),
            },
            AcpEvent::Update {
                session_id: "sess-fanout".to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "hello fanout".to_string(),
                tool: None,
            },
            AcpEvent::TurnCompleted {
                session_id: "sess-fanout".to_string(),
                cancelled: false,
                error: None,
            },
        ];
        assert_eq!(primary_events, expected);
        assert_eq!(sub1_events, expected);
        assert_eq!(
            lock_unpoisoned(&manager.inner.subscribers).len(),
            2,
            "dropped subscriber should be pruned during emit"
        );

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn shutdown_closes_all_subscribers_and_post_shutdown_subscribe_is_closed() {
        let starter = ScriptedAcpStarter::new(|_| Ok(Box::new(|_, _, _| {})));
        let (manager, primary_rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter,
        });

        let sub1 = manager.subscribe();
        let sub2 = manager.subscribe();

        manager.shutdown();

        assert!(primary_rx.recv().is_err());
        assert!(sub1.recv().is_err());
        assert!(sub2.recv().is_err());

        let post_shutdown_rx = manager.subscribe();
        assert!(post_shutdown_rx.recv().is_err());
    }

    #[test]
    fn acp_event_and_core_dtos_serialize_with_camel_case() {
        let app_json =
            serde_json::to_value(crate::AppInfo::default()).expect("AppInfo should serialize");
        assert_eq!(
            app_json,
            json!({
                "name": "Agent Desk",
                "version": env!("CARGO_PKG_VERSION"),
                "defaultDataDirName": ".agent-manager",
            })
        );

        let skill_json = serde_json::to_value(crate::skills::SkillInfo {
            name: "brainstorming".to_string(),
            description: "Design before coding".to_string(),
            source: "superpowers".to_string(),
            path: "/home/.gemini/skills/brainstorming/SKILL.md".to_string(),
            workspace_path: "/ws/repo".to_string(),
            model_binding: None,
        })
        .expect("SkillInfo should serialize");
        assert_eq!(
            skill_json,
            json!({
                "name": "brainstorming",
                "description": "Design before coding",
                "source": "superpowers",
                "path": "/home/.gemini/skills/brainstorming/SKILL.md",
                "workspacePath": "/ws/repo",
            })
        );

        let model_json = serde_json::to_value(AgentModelInfo {
            id: "claude-sonnet".to_string(),
            name: "Claude Sonnet".to_string(),
            provider: String::new(),
            is_default: true,
        })
        .expect("AgentModelInfo should serialize");
        assert_eq!(
            model_json,
            json!({
                "id": "claude-sonnet",
                "name": "Claude Sonnet",
                "isDefault": true,
            })
        );

        let perm = PendingPermissionInfo {
            id: "perm-1".to_string(),
            session_id: "sess-1".to_string(),
            tool_name: "run_command".to_string(),
            summary: "cargo test".to_string(),
            args_json: r#"{"cmd":"cargo test"}"#.to_string(),
            created_at_ms: 1_700_000_000_123,
            questions: Vec::new(),
            parent_session_id: None,
            subagent_name: None,
        };
        let perm_json =
            serde_json::to_value(&perm).expect("PendingPermissionInfo should serialize");
        assert_eq!(
            perm_json,
            json!({
                "id": "perm-1",
                "sessionId": "sess-1",
                "toolName": "run_command",
                "summary": "cargo test",
                "argsJson": r#"{"cmd":"cargo test"}"#,
                "createdAt": 1_700_000_000_123_i64,
            })
        );

        let perm_event_json = serde_json::to_value(AcpEvent::PermissionRequested(perm))
            .expect("PermissionRequested should serialize");
        assert_eq!(
            perm_event_json,
            json!({
                "kind": "permissionRequested",
                "data": {
                    "id": "perm-1",
                    "sessionId": "sess-1",
                    "toolName": "run_command",
                    "summary": "cargo test",
                    "argsJson": r#"{"cmd":"cargo test"}"#,
                    "createdAt": 1_700_000_000_123_i64,
                }
            })
        );

        let turn_started_json = serde_json::to_value(AcpEvent::TurnStarted {
            session_id: "sess-1".to_string(),
            prompt: "hello".to_string(),
            attachments: Vec::new(),
        })
        .expect("TurnStarted should serialize");
        assert_eq!(
            turn_started_json,
            json!({
                "kind": "turnStarted",
                "data": {
                    "sessionId": "sess-1",
                    "prompt": "hello",
                }
            })
        );

        let update_json = serde_json::to_value(AcpEvent::Update {
            session_id: "sess-1".to_string(),
            kind: AcpUpdateKind::AgentThoughtChunk,
            text: "thinking".to_string(),
            tool: None,
        })
        .expect("Update should serialize");
        assert_eq!(
            update_json,
            json!({
                "kind": "update",
                "data": {
                    "sessionId": "sess-1",
                    "kind": "agentThoughtChunk",
                    "text": "thinking",
                }
            })
        );

        let tool_update_json = serde_json::to_value(AcpEvent::Update {
            session_id: "sess-1".to_string(),
            kind: AcpUpdateKind::ToolActivity,
            text: "run_command: ls".to_string(),
            tool: Some(crate::acp::AcpToolUpdate {
                tool_call_id: "tc-1".to_string(),
                tool_name: "run_command".to_string(),
                title: "run_command: ls".to_string(),
                status: crate::acp::AcpToolStatus::Running,
                args: "{\"command\":\"ls\"}".to_string(),
                output: "a.rs\n".to_string(),
                output_append: true,
            }),
        })
        .expect("Tool update should serialize");
        assert_eq!(
            tool_update_json,
            json!({
                "kind": "update",
                "data": {
                    "sessionId": "sess-1",
                    "kind": "toolActivity",
                    "text": "run_command: ls",
                    "tool": {
                        "toolCallId": "tc-1",
                        "toolName": "run_command",
                        "title": "run_command: ls",
                        "status": "running",
                        "args": "{\"command\":\"ls\"}",
                        "output": "a.rs\n",
                        "outputAppend": true,
                    }
                }
            })
        );

        let models_json = serde_json::to_value(AcpEvent::ModelsDiscovered {
            agent_type: None,
            session_id: Some("sess-1".to_string()),
            models: vec![AgentModelInfo {
                id: "m-1".to_string(),
                name: "Model 1".to_string(),
                provider: String::new(),
                is_default: false,
            }],
            current_model_id: Some("m-1".to_string()),
        })
        .expect("ModelsDiscovered should serialize");
        assert_eq!(
            models_json,
            json!({
                "kind": "modelsDiscovered",
                "data": {
                    "sessionId": "sess-1",
                    "models": [{
                        "id": "m-1",
                        "name": "Model 1",
                        "isDefault": false,
                    }],
                    "currentModelId": "m-1",
                }
            })
        );

        let resolved_json = serde_json::to_value(AcpEvent::PermissionResolved {
            perm_id: "perm-1".to_string(),
            session_id: "sess-1".to_string(),
        })
        .expect("PermissionResolved should serialize");
        assert_eq!(
            resolved_json,
            json!({
                "kind": "permissionResolved",
                "data": {
                    "permId": "perm-1",
                    "sessionId": "sess-1",
                }
            })
        );

        let completed_json = serde_json::to_value(AcpEvent::TurnCompleted {
            session_id: "sess-1".to_string(),
            cancelled: true,
            error: Some("stopped".to_string()),
        })
        .expect("TurnCompleted should serialize");
        assert_eq!(
            completed_json,
            json!({
                "kind": "turnCompleted",
                "data": {
                    "sessionId": "sess-1",
                    "cancelled": true,
                    "error": "stopped",
                }
            })
        );
    }

    #[test]
    fn with_auto_approve_approves_enabled_project_tools_and_keeps_unrecommended_ask_manual() {
        use crate::auto_approve::{AutoApproveConfig, AutoApproveManager, AutoApproveScope};
        use crate::questions::AskQuestionItem;

        let mut initial_cfg = AutoApproveConfig::default();
        initial_cfg
            .apply_scope_change(AutoApproveScope::Project, Some("Agent-Desk"), true)
            .expect("enable project auto-approve");
        let auto_approve = Arc::new(AutoApproveManager::new(initial_cfg));

        let starter = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );

                // Turn 1: start_session -> session/new + session/prompt on sess-new
                let new_req = read_json_line(&mut reader).expect("session/new");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": new_req["id"],
                        "result": { "sessionId": "sess-new" }
                    }),
                );
                let p1 = read_json_line(&mut reader).expect("prompt 1");

                // Tool permission in enabled project -> auto-approved immediately!
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 910,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-new",
                            "toolCall": {
                                "toolCallId": "tc-auto-tool",
                                "kind": "run_command",
                                "title": "",
                                "rawInput": { "CommandLine": "cargo fmt --check" }
                            },
                            "options": [
                                { "optionId": "allow-once-tool", "name": "Allow once", "kind": "allow_once" },
                                { "optionId": "deny-once-tool", "name": "Reject once", "kind": "reject_once" }
                            ]
                        }
                    }),
                );
                let auto_tool_resp = read_json_line(&mut reader).expect("auto tool resp");
                assert_eq!(auto_tool_resp["id"], 910);
                assert_eq!(
                    auto_tool_resp["result"],
                    json!({ "outcome": { "outcome": "selected", "optionId": "allow-once-tool" } })
                );

                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": p1["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );

                // Turn 2: send_prompt -> session/load + session/prompt on sess-loaded
                let load_req = read_json_line(&mut reader).expect("session/load");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": load_req["id"],
                        "result": {}
                    }),
                );
                let p2 = read_json_line(&mut reader).expect("prompt 2");

                // ask_question WITHOUT (Recommended) -> MUST stay manual (emit PermissionRequested).
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 911,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-loaded",
                            "toolCall": {
                                "toolCallId": "tc-manual-ask",
                                "kind": "ask_question",
                                "title": "Ask Question",
                                "rawInput": {
                                    "questions": [
                                        {
                                            "question": "Pick database?",
                                            "options": ["SQLite", "Postgres"]
                                        }
                                    ]
                                }
                            },
                            "options": [
                                { "optionId": "allow-ask-manual", "name": "Allow once", "kind": "allow_once" },
                                { "optionId": "deny-ask-manual", "name": "Reject once", "kind": "reject_once" }
                            ]
                        }
                    }),
                );
                let manual_ask_resp = read_json_line(&mut reader).expect("manual ask resp");
                assert_eq!(manual_ask_resp["id"], 911);
                assert_eq!(
                    manual_ask_resp["result"],
                    json!({ "outcome": { "outcome": "selected", "optionId": "allow-ask-manual" } })
                );

                // ask_question WITH (Recommended) -> auto-approved immediately!
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 912,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-loaded",
                            "toolCall": {
                                "toolCallId": "tc-auto-ask",
                                "kind": "ask_question",
                                "title": "Ask Question",
                                "rawInput": {
                                    "questions": [
                                        {
                                            "question": "Use WAL?",
                                            "options": ["(Recommended) Yes", "No"]
                                        }
                                    ]
                                }
                            },
                            "options": [
                                { "optionId": "allow-ask-rec", "name": "Allow once", "kind": "allow_once" }
                            ]
                        }
                    }),
                );
                let auto_ask_resp = read_json_line(&mut reader).expect("auto ask resp");
                assert_eq!(auto_ask_resp["id"], 912);
                assert_eq!(
                    auto_ask_resp["result"],
                    json!({ "outcome": { "outcome": "selected", "optionId": "allow-ask-rec" } })
                );

                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": p2["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );
                while read_json_line(&mut reader).is_some() {}
            }))
        });

        let (manager, rx) = AcpManager::with_auto_approve(
            AcpConfig {
                home_dir: None,
                binary_path: Some(PathBuf::from("/fake/agy")),
                app_data_dir: "antigravity".to_string(),
                disable_sandbox: false,
                agent_type: AgentType::Antigravity,
                starter: starter.clone(),
            },
            Some(auto_approve),
        );

        manager
            .start_session("/ws/agent-desk/".to_string(), "turn 1".to_string())
            .expect("start_session succeeds");
        let turn1_events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(
            !turn1_events
                .iter()
                .any(|ev| matches!(ev, AcpEvent::PermissionRequested(_))),
            "auto-approved tool must not emit PermissionRequested: {turn1_events:?}"
        );

        manager
            .send_prompt(
                "sess-loaded".to_string(),
                "/ws/agent-desk".to_string(),
                "turn 2".to_string(),
            )
            .expect("send_prompt succeeds");
        let pre_manual = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });
        let perm_info = pre_manual
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.clone()),
                _ => None,
            })
            .expect("manual ask_question should emit PermissionRequested");
        assert_eq!(perm_info.summary, "Pick database?");
        assert_eq!(
            perm_info.questions,
            vec![AskQuestionItem {
                question: "Pick database?".to_string(),
                options: vec!["SQLite".to_string(), "Postgres".to_string()],
                is_multi_select: false,
            }]
        );

        manager
            .decide_permission(&perm_info.id, true)
            .expect("decide manual ask_question");

        let turn2_events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(
            !turn2_events
                .iter()
                .any(|ev| matches!(ev, AcpEvent::PermissionRequested(_))),
            "auto-approved recommended ask_question must not emit PermissionRequested: {turn2_events:?}"
        );

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn sweep_auto_approve_pending_resolves_eligible_queued_permissions_and_skips_manual_or_empty_option()
     {
        use crate::auto_approve::{AutoApproveConfig, AutoApproveManager, AutoApproveScope};

        let auto_approve = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));

        let starter = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );
                let load_req = read_json_line(&mut reader).expect("session/load");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": load_req["id"],
                        "result": {}
                    }),
                );
                let prompt_req = read_json_line(&mut reader).expect("session/prompt");

                // 1. Queued ask_question WITH (Recommended) -> eligible once project enabled.
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 801,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-sweep",
                            "toolCall": {
                                "toolCallId": "tc-801",
                                "kind": "ask_question",
                                "title": "Ask Question",
                                "rawInput": {
                                    "questions": [
                                        {
                                            "question": "Use recommended?",
                                            "options": ["(Recommended) Yes", "No"]
                                        }
                                    ]
                                }
                            },
                            "options": [
                                { "optionId": "allow-rec", "name": "Allow once", "kind": "allow_once" }
                            ]
                        }
                    }),
                );
                // 2. Queued ask_question WITHOUT (Recommended) -> must remain manual.
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 802,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-sweep",
                            "toolCall": {
                                "toolCallId": "tc-802",
                                "kind": "ask_question",
                                "title": "Ask Question",
                                "rawInput": {
                                    "questions": [
                                        {
                                            "question": "Pick manually?",
                                            "options": ["Alpha", "Beta"]
                                        }
                                    ]
                                }
                            },
                            "options": [
                                { "optionId": "allow-man", "name": "Allow once", "kind": "allow_once" }
                            ]
                        }
                    }),
                );
                // 3. Queued run_command with empty options (empty allow_option_id) -> must NOT auto-approve.
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 803,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-sweep",
                            "toolCall": {
                                "toolCallId": "tc-803",
                                "kind": "run_command",
                                "title": "cargo check"
                            },
                            "options": []
                        }
                    }),
                );

                // Expect swept response for 801, then manual responses for 802 & 803.
                let mut responses = HashMap::new();
                while responses.len() < 3 {
                    let Some(msg) = read_json_line(&mut reader) else {
                        break;
                    };
                    if let Some(id) = msg.get("id").and_then(Value::as_i64) {
                        responses.insert(id, msg["result"].clone());
                    }
                }
                assert_eq!(
                    responses.get(&801),
                    Some(&json!({ "outcome": { "outcome": "selected", "optionId": "allow-rec" } }))
                );
                assert_eq!(
                    responses.get(&802),
                    Some(&json!({ "outcome": { "outcome": "selected", "optionId": "allow-man" } }))
                );
                assert_eq!(
                    responses.get(&803),
                    Some(&json!({ "outcome": { "outcome": "cancelled" } }))
                );

                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": prompt_req["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );

                // Turn 2: sess-ext (blank workspace_path) receives a run_command permission
                // resolved via explicit `session_projects` parameter in sweep_auto_approve_pending.
                let load_ext = read_json_line(&mut reader).expect("session/load ext");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": load_ext["id"],
                        "result": {}
                    }),
                );
                let prompt_ext = read_json_line(&mut reader).expect("session/prompt ext");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 804,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-ext",
                            "toolCall": {
                                "toolCallId": "tc-804",
                                "kind": "run_command",
                                "title": "cargo clippy"
                            },
                            "options": [
                                { "optionId": "allow-ext", "name": "Allow once", "kind": "allow_once" }
                            ]
                        }
                    }),
                );
                let ext_resp = read_json_line(&mut reader).expect("resp 804");
                assert_eq!(ext_resp["id"], 804);
                assert_eq!(
                    ext_resp["result"],
                    json!({ "outcome": { "outcome": "selected", "optionId": "allow-ext" } })
                );
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": prompt_ext["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );
                while read_json_line(&mut reader).is_some() {}
            }))
        });

        let (manager, rx) = AcpManager::with_auto_approve(
            AcpConfig {
                home_dir: None,
                binary_path: Some(PathBuf::from("/fake/agy")),
                app_data_dir: "antigravity".to_string(),
                disable_sandbox: false,
                agent_type: AgentType::Antigravity,
                starter: starter.clone(),
            },
            Some(Arc::clone(&auto_approve)),
        );

        manager
            .send_prompt(
                "sess-sweep".to_string(),
                "/ws/sweep-proj".to_string(),
                "queue permissions".to_string(),
            )
            .expect("send_prompt succeeds");

        let mut requested = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while requested.len() < 3 {
            let rem = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or(Duration::ZERO);
            assert!(
                !rem.is_zero(),
                "timed out waiting for 3 PermissionRequested"
            );
            if let AcpEvent::PermissionRequested(info) = rx.recv_timeout(rem).expect("event") {
                requested.push(info);
            }
        }
        let rec_perm_id = requested
            .iter()
            .find(|p| p.summary == "Use recommended?")
            .expect("rec perm")
            .id
            .clone();
        let manual_perm_id = requested
            .iter()
            .find(|p| p.summary == "Pick manually?")
            .expect("manual perm")
            .id
            .clone();
        let empty_opt_perm_id = requested
            .iter()
            .find(|p| p.summary == "cargo check")
            .expect("empty opt perm")
            .id
            .clone();

        let next_cfg = auto_approve
            .set_scope_persisted(AutoApproveScope::Project, Some("Sweep-Proj"), true, None)
            .expect("enable project auto-approve");

        // Passing empty map verifies fallback to state.session_projects populated by send_prompt_with_model.
        let swept = manager.sweep_auto_approve_pending(&next_cfg, &HashMap::new());
        assert_eq!(swept, 1);

        let swept_events = recv_until(
            &rx,
            Duration::from_secs(3),
            |ev| matches!(ev, AcpEvent::PermissionResolved { perm_id, .. } if perm_id == &rec_perm_id),
        );
        assert!(swept_events.contains(&AcpEvent::PermissionResolved {
            perm_id: rec_perm_id,
            session_id: "sess-sweep".to_string(),
        }));

        // Remaining 2 permissions stay pending until manually decided.
        // Calling sweep with an explicit session_projects override for an unrelated project leaves them manual.
        let mut other_cfg = AutoApproveConfig::default();
        other_cfg
            .apply_scope_change(AutoApproveScope::Project, Some("External-Proj"), true)
            .expect("enable external project");
        assert_eq!(
            manager.sweep_auto_approve_pending(&other_cfg, &HashMap::new()),
            0
        );

        // Now pass an explicit session_projects override mapping sess-sweep -> External-Proj:
        // req 802 (manual ask without Recommended) and req 803 (empty allow_option_id) MUST still stay manual!
        let override_projects =
            HashMap::from([("sess-sweep".to_string(), "External-Proj".to_string())]);
        assert_eq!(
            manager.sweep_auto_approve_pending(&other_cfg, &override_projects),
            0
        );

        manager
            .decide_permission(&manual_perm_id, true)
            .expect("manual ask perm should still be pending");
        manager
            .decide_permission(&empty_opt_perm_id, false)
            .expect("empty option perm should still be pending");

        recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });

        // Turn 2: blank workspace_path leaves state.session_projects empty for sess-ext,
        // so sweep_auto_approve_pending resolves it via the explicit `session_projects` argument.
        manager
            .send_prompt(
                "sess-ext".to_string(),
                "   ".to_string(),
                "run ext".to_string(),
            )
            .expect("send_prompt ext succeeds");
        let ext_req = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });
        let ext_perm_id = ext_req
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.id.clone()),
                _ => None,
            })
            .expect("ext perm requested");

        assert_eq!(
            manager.sweep_auto_approve_pending(&other_cfg, &HashMap::new()),
            0
        );
        let ext_projects = HashMap::from([("sess-ext".to_string(), "External-Proj".to_string())]);
        assert_eq!(
            manager.sweep_auto_approve_pending(&other_cfg, &ext_projects),
            1
        );
        let ext_done = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(ext_done.contains(&AcpEvent::PermissionResolved {
            perm_id: ext_perm_id,
            session_id: "sess-ext".to_string(),
        }));

        manager.shutdown();
        assert_eq!(
            manager.sweep_auto_approve_pending(&next_cfg, &HashMap::new()),
            0
        );
        starter.join_servers();
    }

    #[test]
    fn invalidate_idle_session_rejects_busy_or_pending_permission_without_evicting() {
        let load_calls = Arc::new(AtomicUsize::new(0));
        let load_calls_srv = Arc::clone(&load_calls);
        let (turn2_in_flight_tx, turn2_in_flight_rx) = mpsc::channel();
        let (allow_perm_tx, allow_perm_rx) = mpsc::channel::<()>();
        let allow_perm_rx = Arc::new(Mutex::new(allow_perm_rx));

        let starter = ScriptedAcpStarter::new(move |_| {
            let load_calls_srv = Arc::clone(&load_calls_srv);
            let turn2_in_flight_tx = turn2_in_flight_tx.clone();
            let allow_perm_rx = Arc::clone(&allow_perm_rx);
            Ok(Box::new(move |_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );

                // Turn 1: session/load + session/prompt
                let load_req = read_json_line(&mut reader).expect("turn 1 session/load");
                assert_eq!(load_req["method"], "session/load");
                load_calls_srv.fetch_add(1, Ordering::AcqRel);
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": load_req["id"],
                        "result": {}
                    }),
                );
                let prompt1 = read_json_line(&mut reader).expect("turn 1 session/prompt");
                assert_eq!(prompt1["method"], "session/prompt");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": prompt1["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );

                // Turn 2: session/prompt only (session already loaded), blocks then asks permission
                let prompt2 = read_json_line(&mut reader).expect("turn 2 session/prompt");
                assert_eq!(prompt2["method"], "session/prompt");
                let _ = turn2_in_flight_tx.send(());
                let _ = allow_perm_rx
                    .lock()
                    .expect("allow_perm_rx lock")
                    .recv_timeout(Duration::from_secs(3));

                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 901,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-busy",
                            "toolCall": {
                                "toolCallId": "tc-busy-1",
                                "kind": "run_command",
                                "title": "echo busy"
                            },
                            "options": [
                                { "optionId": "allow-1", "name": "Allow once", "kind": "allow_once" }
                            ]
                        }
                    }),
                );
                let perm_resp = read_json_line(&mut reader).expect("perm resp 901");
                assert_eq!(perm_resp["id"], 901);
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": prompt2["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );

                // Turn 3: must still go straight to session/prompt (not evicted)
                let prompt3 = read_json_line(&mut reader).expect("turn 3 session/prompt");
                assert_eq!(prompt3["method"], "session/prompt");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": prompt3["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );

                while read_json_line(&mut reader).is_some() {}
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        // Turn 1 loads session once.
        manager
            .send_prompt(
                "sess-busy".to_string(),
                "/ws/proj-a".to_string(),
                "turn 1".to_string(),
            )
            .expect("turn 1 send_prompt");
        recv_until(
            &rx,
            Duration::from_secs(3),
            |ev| matches!(ev, AcpEvent::TurnCompleted { session_id, .. } if session_id == "sess-busy"),
        );
        assert_eq!(load_calls.load(Ordering::Acquire), 1);

        // Turn 2 is active in flight (before permission arrives).
        manager
            .send_prompt(
                "sess-busy".to_string(),
                "/ws/proj-a".to_string(),
                "turn 2".to_string(),
            )
            .expect("turn 2 send_prompt");
        turn2_in_flight_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("turn 2 reached prompt");

        assert!(matches!(
            manager.invalidate_idle_session("sess-busy"),
            Err(CoreError::Acp(_))
        ));
        {
            let state = lock_unpoisoned(&manager.inner.state);
            assert!(state.loaded_sessions.contains("sess-busy"));
            assert!(state.session_projects.contains_key("sess-busy"));
        }

        // Now trigger pending permission on the active turn and verify rejection again.
        allow_perm_tx.send(()).expect("allow perm");
        let perm_events = recv_until(
            &rx,
            Duration::from_secs(3),
            |ev| matches!(ev, AcpEvent::PermissionRequested(info) if info.session_id == "sess-busy"),
        );
        let perm_id = perm_events
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.id.clone()),
                _ => None,
            })
            .expect("permission id");

        assert!(matches!(
            manager.invalidate_idle_session("sess-busy"),
            Err(CoreError::Acp(_))
        ));
        {
            let state = lock_unpoisoned(&manager.inner.state);
            assert!(state.loaded_sessions.contains("sess-busy"));
        }

        manager
            .decide_permission(&perm_id, true)
            .expect("approve permission");
        recv_until(
            &rx,
            Duration::from_secs(3),
            |ev| matches!(ev, AcpEvent::TurnCompleted { session_id, .. } if session_id == "sess-busy"),
        );

        // Also verify pure pending_permissions guard even when active_turns has no entry.
        {
            let mut state = lock_unpoisoned(&manager.inner.state);
            let proc = Arc::clone(&state.proc.as_ref().expect("live proc").proc);
            state.pending_permissions.insert(
                "perm-orphan".to_string(),
                PendingPermission {
                    proc_seq: 1,
                    proc,
                    req_id: json!(999),
                    session_id: "sess-busy".to_string(),
                    parent_session_id: None,
                    tool_name: "run_command".to_string(),
                    questions: Vec::new(),
                    allow_option_id: "allow".to_string(),
                    deny_option_id: "deny".to_string(),
                },
            );
        }
        assert!(matches!(
            manager.invalidate_idle_session("sess-busy"),
            Err(CoreError::Acp(_))
        ));
        {
            let mut state = lock_unpoisoned(&manager.inner.state);
            assert!(state.loaded_sessions.contains("sess-busy"));
            state.pending_permissions.remove("perm-orphan");
        }

        // Turn 3 proves loaded_sessions was never evicted.
        manager
            .send_prompt(
                "sess-busy".to_string(),
                "/ws/proj-a".to_string(),
                "turn 3".to_string(),
            )
            .expect("turn 3 send_prompt");
        recv_until(
            &rx,
            Duration::from_secs(3),
            |ev| matches!(ev, AcpEvent::TurnCompleted { session_id, .. } if session_id == "sess-busy"),
        );
        assert_eq!(load_calls.load(Ordering::Acquire), 1);

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn invalidate_idle_session_closes_idle_session_and_reloads_with_new_cwd() {
        let seen_loads = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let seen_loads_srv = Arc::clone(&seen_loads);
        let seen_closes = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_closes_srv = Arc::clone(&seen_closes);
        let (close_arrived_tx, close_arrived_rx) = mpsc::channel();
        let (close_release_tx, close_release_rx) = mpsc::channel::<()>();
        let close_release_rx = Arc::new(Mutex::new(close_release_rx));

        let starter = ScriptedAcpStarter::new(move |_| {
            let seen_loads_srv = Arc::clone(&seen_loads_srv);
            let seen_closes_srv = Arc::clone(&seen_closes_srv);
            let close_arrived_tx = close_arrived_tx.clone();
            let close_release_rx = Arc::clone(&close_release_rx);
            Ok(Box::new(move |_, mut reader, mut writer| {
                let mut close_count = 0usize;
                while let Some(req) = read_json_line(&mut reader) {
                    let method = req["method"].as_str().unwrap_or("");
                    match method {
                        "initialize" => {
                            write_json_line(
                                &mut writer,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": req["id"],
                                    "result": { "protocolVersion": 1 }
                                }),
                            );
                        }
                        "session/load" => {
                            let sid = req["params"]["sessionId"]
                                .as_str()
                                .unwrap_or("")
                                .to_string();
                            let cwd = req["params"]["cwd"].as_str().unwrap_or("").to_string();
                            seen_loads_srv.lock().expect("loads lock").push((sid, cwd));
                            write_json_line(
                                &mut writer,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": req["id"],
                                    "result": {
                                        "models": {
                                            "currentModelId": "model-a",
                                            "availableModels": [
                                                { "modelId": "model-a", "name": "Model A" }
                                            ]
                                        }
                                    }
                                }),
                            );
                        }
                        "session/set_model" => {
                            write_json_line(
                                &mut writer,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": req["id"],
                                    "result": {}
                                }),
                            );
                        }
                        "session/prompt" => {
                            write_json_line(
                                &mut writer,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": req["id"],
                                    "result": { "stopReason": "end_turn" }
                                }),
                            );
                        }
                        "session/close" => {
                            close_count += 1;
                            let sid = req["params"]["sessionId"]
                                .as_str()
                                .unwrap_or("")
                                .to_string();
                            seen_closes_srv.lock().expect("closes lock").push(sid);
                            if close_count == 1 {
                                let _ = close_arrived_tx.send(());
                                let _ = close_release_rx
                                    .lock()
                                    .expect("close release rx")
                                    .recv_timeout(Duration::from_secs(3));
                                write_json_line(
                                    &mut writer,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "id": req["id"],
                                        "result": {}
                                    }),
                                );
                            } else {
                                write_json_line(
                                    &mut writer,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "id": req["id"],
                                        "error": { "code": -32601, "message": "Method not found" }
                                    }),
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        // Empty session_id is rejected and no-process call returns Ok(()).
        assert!(matches!(
            manager.invalidate_idle_session("   "),
            Err(CoreError::Acp(_))
        ));
        manager
            .invalidate_idle_session("sess-move")
            .expect("invalidate before process spawn succeeds");
        assert_eq!(starter.start_count(), 0);

        // Turn 1 with workspace_a
        manager
            .send_prompt_with_model(
                "sess-move".to_string(),
                "/ws/workspace_a".to_string(),
                "turn 1".to_string(),
                Some("model-a".to_string()),
            )
            .expect("turn 1 send_prompt");
        recv_until(
            &rx,
            Duration::from_secs(3),
            |ev| matches!(ev, AcpEvent::TurnCompleted { session_id, .. } if session_id == "sess-move"),
        );

        // Invalidate on a thread so we can assert `state` lock is released before session/close RPC returns.
        let mgr_ref = &manager;
        thread::scope(|s| {
            let handle = s.spawn(|| mgr_ref.invalidate_idle_session("sess-move"));
            close_arrived_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("fake server received session/close");

            {
                let state = manager
                    .inner
                    .state
                    .try_lock()
                    .expect("state lock must be released before session/close RPC");
                assert!(!state.loaded_sessions.contains("sess-move"));
                assert!(!state.session_models.contains_key("sess-move"));
                assert!(!state.session_projects.contains_key("sess-move"));
            }
            manager
                .cancel_session("other-session")
                .expect("other manager calls do not block on state during session/close");

            close_release_tx.send(()).expect("release session/close");
            handle
                .join()
                .expect("join invalidate thread")
                .expect("invalidate_idle_session succeeds");
        });

        // Turn 2 with workspace_b must trigger a fresh session/load with workspace_b.
        manager
            .send_prompt(
                "sess-move".to_string(),
                "/ws/workspace_b".to_string(),
                "turn 2".to_string(),
            )
            .expect("turn 2 send_prompt");
        recv_until(
            &rx,
            Duration::from_secs(3),
            |ev| matches!(ev, AcpEvent::TurnCompleted { session_id, .. } if session_id == "sess-move"),
        );

        // Second invalidate where fake subprocess returns RPC -32601 error still succeeds & evicts cache.
        manager
            .invalidate_idle_session("sess-move")
            .expect("RPC error on session/close is ignored after cache eviction");
        {
            let state = lock_unpoisoned(&manager.inner.state);
            assert!(!state.loaded_sessions.contains("sess-move"));
            assert!(!state.session_models.contains_key("sess-move"));
            assert!(!state.session_projects.contains_key("sess-move"));
        }
        // Already evicted -> does not send another session/close.
        manager
            .invalidate_idle_session("sess-move")
            .expect("second invalidate is a clean no-op");

        let loads = seen_loads.lock().expect("loads lock").clone();
        assert_eq!(
            loads,
            vec![
                ("sess-move".to_string(), "/ws/workspace_a".to_string()),
                ("sess-move".to_string(), "/ws/workspace_b".to_string()),
            ]
        );
        let closes = seen_closes.lock().expect("closes lock").clone();
        assert_eq!(
            closes,
            vec!["sess-move".to_string(), "sess-move".to_string()]
        );

        manager.shutdown();
        assert!(matches!(
            manager.invalidate_idle_session("sess-move"),
            Err(CoreError::Acp(_))
        ));
        starter.join_servers();
    }

    #[test]
    fn send_prompt_waits_for_in_flight_session_close_before_session_load() {
        let events_log = Arc::new(Mutex::new(Vec::<String>::new()));
        let events_log_srv = Arc::clone(&events_log);
        let (close_arrived_tx, close_arrived_rx) = mpsc::channel();
        let (close_release_tx, close_release_rx) = mpsc::channel::<()>();
        let close_release_rx = Arc::new(Mutex::new(close_release_rx));

        let starter = ScriptedAcpStarter::new(move |_| {
            let events_log_srv = Arc::clone(&events_log_srv);
            let close_arrived_tx = close_arrived_tx.clone();
            let close_release_rx = Arc::clone(&close_release_rx);
            Ok(Box::new(move |_, mut reader, writer| {
                let writer = Arc::new(Mutex::new(writer));
                let mut close_threads = Vec::new();
                while let Some(req) = read_json_line(&mut reader) {
                    let method = req["method"].as_str().unwrap_or("");
                    match method {
                        "initialize" => {
                            let mut w = writer.lock().expect("writer lock");
                            write_json_line(
                                &mut *w,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": req["id"],
                                    "result": { "protocolVersion": 1 }
                                }),
                            );
                        }
                        "session/load" => {
                            let sid = req["params"]["sessionId"].as_str().unwrap_or("");
                            let cwd = req["params"]["cwd"].as_str().unwrap_or("");
                            events_log_srv
                                .lock()
                                .expect("events log")
                                .push(format!("load:{sid}:{cwd}"));
                            let mut w = writer.lock().expect("writer lock");
                            write_json_line(
                                &mut *w,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": req["id"],
                                    "result": {}
                                }),
                            );
                        }
                        "session/prompt" => {
                            let sid = req["params"]["sessionId"].as_str().unwrap_or("");
                            events_log_srv
                                .lock()
                                .expect("events log")
                                .push(format!("prompt:{sid}"));
                            let mut w = writer.lock().expect("writer lock");
                            write_json_line(
                                &mut *w,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": req["id"],
                                    "result": { "stopReason": "end_turn" }
                                }),
                            );
                        }
                        "session/close" => {
                            let sid = req["params"]["sessionId"]
                                .as_str()
                                .unwrap_or("")
                                .to_string();
                            events_log_srv
                                .lock()
                                .expect("events log")
                                .push(format!("close_started:{sid}"));
                            let writer_c = Arc::clone(&writer);
                            let events_c = Arc::clone(&events_log_srv);
                            let close_arrived_tx_c = close_arrived_tx.clone();
                            let close_release_rx_c = Arc::clone(&close_release_rx);
                            let req_id = req["id"].clone();
                            close_threads.push(thread::spawn(move || {
                                let _ = close_arrived_tx_c.send(sid.clone());
                                let _ = close_release_rx_c
                                    .lock()
                                    .expect("close release rx")
                                    .recv_timeout(Duration::from_secs(3));
                                events_c
                                    .lock()
                                    .expect("events log")
                                    .push(format!("close_responded:{sid}"));
                                let mut w = writer_c.lock().expect("writer lock");
                                write_json_line(
                                    &mut *w,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "id": req_id,
                                        "result": {}
                                    }),
                                );
                            }));
                        }
                        _ => {}
                    }
                }
                for h in close_threads {
                    let _ = h.join();
                }
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        // 1. Load & complete turn 1 for both sess-race and sess-cancel.
        manager
            .send_prompt(
                "sess-race".to_string(),
                "/ws/a".to_string(),
                "turn 1".to_string(),
            )
            .expect("turn 1 sess-race");
        recv_until(
            &rx,
            Duration::from_secs(3),
            |ev| matches!(ev, AcpEvent::TurnCompleted { session_id, .. } if session_id == "sess-race"),
        );

        manager
            .send_prompt(
                "sess-cancel".to_string(),
                "/ws/a".to_string(),
                "turn 1".to_string(),
            )
            .expect("turn 1 sess-cancel");
        recv_until(
            &rx,
            Duration::from_secs(3),
            |ev| matches!(ev, AcpEvent::TurnCompleted { session_id, .. } if session_id == "sess-cancel"),
        );

        // 2. Start invalidate_idle_session("sess-race"), hold session/close open, and dispatch send_prompt concurrently.
        let mgr_ref = &manager;
        thread::scope(|s| {
            let close_handle = s.spawn(|| mgr_ref.invalidate_idle_session("sess-race"));
            let arrived = close_arrived_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("session/close started for sess-race");
            assert_eq!(arrived, "sess-race");

            manager
                .send_prompt(
                    "sess-race".to_string(),
                    "/ws/b".to_string(),
                    "turn 2".to_string(),
                )
                .expect("concurrent send_prompt accepted while session/close in flight");

            // Give the worker thread a chance to hit the barrier before releasing session/close.
            thread::sleep(Duration::from_millis(120));
            assert!(
                !events_log
                    .lock()
                    .expect("events log")
                    .iter()
                    .any(|e| e == "load:sess-race:/ws/b"),
                "session/load must wait until in-flight session/close finishes"
            );
            close_release_tx.send(()).expect("release session/close");
            close_handle
                .join()
                .expect("join invalidate thread")
                .expect("invalidate_idle_session succeeds");
        });

        recv_until(
            &rx,
            Duration::from_secs(3),
            |ev| matches!(ev, AcpEvent::TurnCompleted { session_id, .. } if session_id == "sess-race"),
        );

        // 3. Also verify cancel_session immediately wakes a worker waiting on closing_cv without sending session/load.
        thread::scope(|s| {
            let close_handle = s.spawn(|| mgr_ref.invalidate_idle_session("sess-cancel"));
            let arrived = close_arrived_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("session/close started for sess-cancel");
            assert_eq!(arrived, "sess-cancel");

            manager
                .send_prompt(
                    "sess-cancel".to_string(),
                    "/ws/c".to_string(),
                    "cancelled turn".to_string(),
                )
                .expect("send_prompt while closing");
            thread::sleep(Duration::from_millis(50));
            manager
                .cancel_session("sess-cancel")
                .expect("cancel_session while waiting on closing_cv");

            let cancelled_events = recv_until(
                &rx,
                Duration::from_secs(3),
                |ev| matches!(ev, AcpEvent::TurnCompleted { session_id, .. } if session_id == "sess-cancel"),
            );
            assert!(cancelled_events.iter().any(|ev| matches!(
                ev,
                AcpEvent::TurnCompleted {
                    session_id,
                    cancelled: true,
                    error: None
                } if session_id == "sess-cancel"
            )));

            close_release_tx
                .send(())
                .expect("release sess-cancel close");
            close_handle
                .join()
                .expect("join sess-cancel invalidate")
                .expect("invalidate sess-cancel succeeds");
        });

        let log = events_log.lock().expect("events log").clone();
        assert_eq!(
            log,
            vec![
                "load:sess-race:/ws/a".to_string(),
                "prompt:sess-race".to_string(),
                "load:sess-cancel:/ws/a".to_string(),
                "prompt:sess-cancel".to_string(),
                "close_started:sess-race".to_string(),
                "close_responded:sess-race".to_string(),
                "load:sess-race:/ws/b".to_string(),
                "prompt:sess-race".to_string(),
                "close_started:sess-cancel".to_string(),
                "close_responded:sess-cancel".to_string(),
            ]
        );

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn start_session_with_options_runs_on_created_outside_lock_before_event_and_dispatches_separate_prompt()
     {
        let display_prompt = "Clean user prompt".to_string();
        let dispatched_prompt = format!(
            "[AGENT_MANAGER_HANDOFF_START]\nBranched conversation context for antigravity from prior turns:\n[antigravity | user] prior step\n[AGENT_MANAGER_HANDOFF_END]\n\n{display_prompt}"
        );
        let expected_dispatched = dispatched_prompt.clone();

        let starter = ScriptedAcpStarter::new(move |_| {
            let expected_dispatched = expected_dispatched.clone();
            Ok(Box::new(move |_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize req");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );

                let new_req = read_json_line(&mut reader).expect("session/new req");
                assert_eq!(new_req["method"], "session/new");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": new_req["id"],
                        "result": { "sessionId": "sess-branch-1" }
                    }),
                );

                let prompt_req = read_json_line(&mut reader).expect("session/prompt req");
                assert_eq!(prompt_req["method"], "session/prompt");
                assert_eq!(prompt_req["params"]["sessionId"], "sess-branch-1");
                assert_eq!(
                    prompt_req["params"]["prompt"],
                    json!([{ "type": "text", "text": expected_dispatched }])
                );

                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": prompt_req["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );

                while read_json_line(&mut reader).is_some() {}
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });
        let manager = Arc::new(manager);
        let rx_observer = manager.subscribe();

        let on_created_called = Arc::new(AtomicBool::new(false));
        let on_created_sid = Arc::new(Mutex::new(None::<String>));
        let lock_probe_ok = Arc::new(AtomicBool::new(false));
        let pre_event_empty_ok = Arc::new(AtomicBool::new(false));

        let mgr_cb = Arc::clone(&manager);
        let called_cb = Arc::clone(&on_created_called);
        let sid_cb = Arc::clone(&on_created_sid);
        let lock_cb = Arc::clone(&lock_probe_ok);
        let event_cb = Arc::clone(&pre_event_empty_ok);

        manager
            .start_session_with_options(
                "/ws/branch-proj".to_string(),
                display_prompt.clone(),
                StartSessionOptions {
                    model: None,
                    dispatched_prompt: Some(dispatched_prompt),
                    on_created: Some(Box::new(move |sid| {
                        *sid_cb.lock().expect("sid lock") = Some(sid.to_string());
                        // Must NOT deadlock on `inner.state` and must observe the active turn.
                        let err = mgr_cb
                            .invalidate_idle_session(sid)
                            .expect_err("active session cannot be invalidated");
                        assert!(err.to_string().contains("already has an active turn"));
                        lock_cb.store(true, Ordering::Release);
                        // Must run BEFORE AcpEvent::SessionCreated is emitted.
                        assert!(matches!(
                            rx_observer.try_recv(),
                            Err(mpsc::TryRecvError::Empty)
                        ));
                        event_cb.store(true, Ordering::Release);
                        called_cb.store(true, Ordering::Release);
                    })),
                    ..Default::default()
                },
            )
            .expect("start_session_with_options succeeds");

        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });

        assert!(on_created_called.load(Ordering::Acquire));
        assert!(lock_probe_ok.load(Ordering::Acquire));
        assert!(pre_event_empty_ok.load(Ordering::Acquire));
        assert_eq!(
            on_created_sid.lock().expect("sid lock").as_deref(),
            Some("sess-branch-1")
        );

        let created = events
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::SessionCreated {
                    session_id, prompt, ..
                } => Some((session_id.as_str(), prompt.as_str())),
                _ => None,
            })
            .expect("SessionCreated emitted");
        assert_eq!(created, ("sess-branch-1", display_prompt.as_str()));
        assert!(!created.1.contains("[AGENT_MANAGER_HANDOFF_START]"));

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn subagent_permission_inherits_parent_turn_liveness_auto_approve_and_parent_cancel() {
        use crate::acp::{ResolvedSubagentParent, SubagentParentResolver};
        use crate::auto_approve::{AutoApproveConfig, AutoApproveManager, AutoApproveScope};

        let auto_approve = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));

        let starter = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );

                let load_req = read_json_line(&mut reader).expect("session/load");
                assert_eq!(load_req["params"]["sessionId"], "sess-root");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": load_req["id"],
                        "result": {}
                    }),
                );

                let prompt_req = read_json_line(&mut reader).expect("session/prompt");

                // 1. Subagent permission while manual -> NOT auto-cancelled, approved via decide_permission.
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 1001,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sub-1",
                            "toolCall": {
                                "toolCallId": "tc-sub-1",
                                "kind": "run_command",
                                "title": "",
                                "rawInput": { "CommandLine": "cargo test" }
                            },
                            "options": [
                                { "optionId": "allow-sub-1", "name": "Allow once", "kind": "allow_once" },
                                { "optionId": "deny-sub-1", "name": "Reject once", "kind": "reject_once" }
                            ]
                        }
                    }),
                );
                let resp_1 = read_json_line(&mut reader).expect("resp 1001");
                assert_eq!(resp_1["id"], 1001);
                assert_eq!(
                    resp_1["result"],
                    json!({ "outcome": { "outcome": "selected", "optionId": "allow-sub-1" } })
                );

                // 2. Subagent permission queued while manual, then swept via sweep_auto_approve_pending.
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 1002,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sub-1",
                            "toolCall": {
                                "toolCallId": "tc-sub-2",
                                "kind": "run_command",
                                "title": "",
                                "rawInput": { "CommandLine": "git status" }
                            },
                            "options": [
                                { "optionId": "allow-sub-2", "name": "Allow once", "kind": "allow_once" }
                            ]
                        }
                    }),
                );
                let resp_2 = read_json_line(&mut reader).expect("resp 1002");
                assert_eq!(resp_2["id"], 1002);
                assert_eq!(
                    resp_2["result"],
                    json!({ "outcome": { "outcome": "selected", "optionId": "allow-sub-2" } })
                );

                // 3. AutoApprove Session on sess-root is now enabled -> immediate auto-approve.
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 1003,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sub-1",
                            "toolCall": {
                                "toolCallId": "tc-sub-3",
                                "kind": "run_command",
                                "title": "",
                                "rawInput": { "CommandLine": "ls -la" }
                            },
                            "options": [
                                { "optionId": "allow-sub-3", "name": "Allow once", "kind": "allow_once" }
                            ]
                        }
                    }),
                );
                let resp_3 = read_json_line(&mut reader).expect("resp 1003");
                assert_eq!(resp_3["id"], 1003);
                assert_eq!(
                    resp_3["result"],
                    json!({ "outcome": { "outcome": "selected", "optionId": "allow-sub-3" } })
                );

                // 4. Manual ask_question on sub-1 -> cancelled when parent sess-root is cancelled.
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 1004,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sub-1",
                            "toolCall": {
                                "toolCallId": "tc-sub-4",
                                "kind": "ask_question",
                                "title": "Ask Question",
                                "rawInput": {
                                    "questions": [
                                        {
                                            "question": "Pick manually?",
                                            "options": ["Alpha", "Beta"]
                                        }
                                    ]
                                }
                            },
                            "options": [
                                { "optionId": "allow-sub-4", "name": "Allow once", "kind": "allow_once" }
                            ]
                        }
                    }),
                );

                let mut saw_perm_cancelled = false;
                let mut saw_parent_cancel = false;
                while !(saw_perm_cancelled && saw_parent_cancel) {
                    let Some(msg) = read_json_line(&mut reader) else {
                        break;
                    };
                    if msg.get("id") == Some(&json!(1004))
                        && msg["result"]["outcome"]["outcome"] == "cancelled"
                    {
                        saw_perm_cancelled = true;
                    }
                    if msg.get("method") == Some(&json!("session/cancel"))
                        && msg["params"]["sessionId"] == "sess-root"
                    {
                        saw_parent_cancel = true;
                    }
                }
                assert!(saw_perm_cancelled);
                assert!(saw_parent_cancel);

                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": prompt_req["id"],
                        "result": { "stopReason": "cancelled" }
                    }),
                );
                while read_json_line(&mut reader).is_some() {}
            }))
        });

        let (manager, rx) = AcpManager::with_auto_approve(
            AcpConfig {
                home_dir: None,
                binary_path: Some(PathBuf::from("/fake/agy")),
                app_data_dir: "antigravity".to_string(),
                disable_sandbox: false,
                agent_type: AgentType::Antigravity,
                starter: starter.clone(),
            },
            Some(Arc::clone(&auto_approve)),
        );
        let manager = Arc::new(manager);
        let mgr_weak = Arc::downgrade(&manager);
        let aa_probe = Arc::clone(&auto_approve);
        let resolver: SubagentParentResolver = Arc::new(move |sid| {
            // Prove lock ordering: neither AutoApproveManager nor inner.state is held here.
            let _ = aa_probe.snapshot();
            if let Some(mgr) = mgr_weak.upgrade() {
                let _ = mgr.invalidate_idle_session("probe-unloaded-session");
            }
            (sid == "sub-1").then(|| ResolvedSubagentParent {
                parent_session_id: "sess-root".to_string(),
                subagent_name: "Code Auditor".to_string(),
            })
        });
        manager.set_subagent_resolver(resolver);

        manager
            .send_prompt(
                "sess-root".to_string(),
                "/ws/proj-sub".to_string(),
                "run audit".to_string(),
            )
            .expect("send_prompt starts parent turn");

        // Step 1: manual subagent permission arrives with parent attribution.
        let ev1 = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });
        let perm1 = ev1
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.clone()),
                _ => None,
            })
            .expect("PermissionRequested for sub-1 #1");
        assert_eq!(perm1.session_id, "sub-1");
        assert_eq!(perm1.parent_session_id.as_deref(), Some("sess-root"));
        assert_eq!(perm1.subagent_name.as_deref(), Some("Code Auditor"));
        assert_eq!(perm1.effective_session_id(), "sess-root");
        assert!(perm1.belongs_to_session("sess-root"));
        assert!(perm1.belongs_to_session("sub-1"));

        manager
            .decide_permission(&perm1.id, true)
            .expect("decide_permission for sub-1");

        // Step 2: queued manual permission swept once parent Session AutoApprove turns on.
        let ev2 = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });
        let perm2 = ev2
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.clone()),
                _ => None,
            })
            .expect("PermissionRequested for sub-1 #2");
        assert_eq!(perm2.session_id, "sub-1");
        assert_eq!(perm2.parent_session_id.as_deref(), Some("sess-root"));

        let next_cfg = auto_approve
            .set_scope_persisted(AutoApproveScope::Session, Some("sess-root"), true, None)
            .expect("enable parent session auto-approve");
        assert_eq!(
            manager.sweep_auto_approve_pending(&next_cfg, &HashMap::new()),
            1
        );

        // Step 3 (auto-approved 1003 without PermissionRequested) -> Step 4 (manual ask 1004).
        let ev4 = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });
        assert!(
            !ev4.iter()
                .any(|ev| matches!(ev, AcpEvent::PermissionRequested(p) if p.summary == "ls -la")),
            "1003 should have been auto-approved without PermissionRequested: {ev4:?}"
        );
        let perm4 = ev4
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.clone()),
                _ => None,
            })
            .expect("PermissionRequested for sub-1 #4");
        assert_eq!(perm4.session_id, "sub-1");
        assert_eq!(perm4.parent_session_id.as_deref(), Some("sess-root"));

        manager
            .cancel_session("sess-root")
            .expect("cancel_session on parent");

        let done_events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(done_events.contains(&AcpEvent::PermissionResolved {
            perm_id: perm4.id,
            session_id: "sub-1".to_string(),
        }));
        assert!(done_events.contains(&AcpEvent::TurnCompleted {
            session_id: "sess-root".to_string(),
            cancelled: true,
            error: None,
        }));

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn subagent_pending_permission_blocks_parent_invalidation_and_drains_on_normal_finish_turn() {
        use crate::acp::{ResolvedSubagentParent, SubagentParentResolver};

        let saw_sub_perm_cancelled = Arc::new(AtomicBool::new(false));
        let saw_sub_perm_c = Arc::clone(&saw_sub_perm_cancelled);
        let (allow_finish_tx, allow_finish_rx) = mpsc::channel::<()>();
        let allow_finish_rx = Arc::new(Mutex::new(allow_finish_rx));

        let starter = ScriptedAcpStarter::new(move |_| {
            let saw_sub_perm_c = Arc::clone(&saw_sub_perm_c);
            let allow_finish_rx = Arc::clone(&allow_finish_rx);
            Ok(Box::new(move |_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );

                let load_req = read_json_line(&mut reader).expect("session/load");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": load_req["id"],
                        "result": {}
                    }),
                );

                let prompt_req = read_json_line(&mut reader).expect("session/prompt");

                // Subagent sends permission while parent turn is active.
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 1101,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sub-finish",
                            "toolCall": {
                                "toolCallId": "tc-sub-finish",
                                "kind": "run_command",
                                "title": "echo finish"
                            },
                            "options": [
                                { "optionId": "allow-sub-finish", "name": "Allow once", "kind": "allow_once" }
                            ]
                        }
                    }),
                );

                // Wait until the test observes PermissionRequested, then end the parent turn normally
                // without deciding the subagent permission.
                let _ = allow_finish_rx
                    .lock()
                    .expect("rx lock")
                    .recv_timeout(Duration::from_secs(3));
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": prompt_req["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );

                while let Some(msg) = read_json_line(&mut reader) {
                    if msg.get("id") == Some(&json!(1101))
                        && msg["result"]["outcome"]["outcome"] == "cancelled"
                    {
                        saw_sub_perm_c.store(true, Ordering::Release);
                    }
                    if msg.get("method") == Some(&json!("session/close")) {
                        write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": msg["id"],
                                "result": {}
                            }),
                        );
                    }
                }
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });
        let resolver: SubagentParentResolver = Arc::new(|sid| {
            (sid == "sub-finish").then(|| ResolvedSubagentParent {
                parent_session_id: "sess-parent".to_string(),
                subagent_name: "Finish Guard".to_string(),
            })
        });
        manager.set_subagent_resolver(resolver);

        manager
            .send_prompt(
                "sess-parent".to_string(),
                "/ws/proj-finish".to_string(),
                "turn 1".to_string(),
            )
            .expect("send_prompt succeeds");

        let pre_events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });
        let perm = pre_events
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.clone()),
                _ => None,
            })
            .expect("subagent PermissionRequested");
        assert_eq!(perm.session_id, "sub-finish");
        assert_eq!(perm.parent_session_id.as_deref(), Some("sess-parent"));

        // While parent turn is active (and permission pending), invalidate_idle_session rejects.
        assert!(matches!(
            manager.invalidate_idle_session("sess-parent"),
            Err(CoreError::Acp(_))
        ));

        allow_finish_tx.send(()).expect("release prompt turn");
        let done_events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        let resolved_idx = done_events
            .iter()
            .position(|ev| {
                ev == &AcpEvent::PermissionResolved {
                    perm_id: perm.id.clone(),
                    session_id: "sub-finish".to_string(),
                }
            })
            .expect("finish_turn must emit PermissionResolved for subagent");
        let completed_idx = done_events
            .iter()
            .position(|ev| {
                ev == &AcpEvent::TurnCompleted {
                    session_id: "sess-parent".to_string(),
                    cancelled: false,
                    error: None,
                }
            })
            .expect("TurnCompleted present");
        assert!(resolved_idx < completed_idx);

        // Even with NO active turn on sess-parent, a pending permission whose parent_session_id
        // is sess-parent must block invalidate_idle_session and keep sess-parent loaded.
        {
            let mut state = lock_unpoisoned(&manager.inner.state);
            let proc = Arc::clone(&state.proc.as_ref().expect("live proc").proc);
            state.pending_permissions.insert(
                "perm-sub-orphan".to_string(),
                PendingPermission {
                    proc_seq: 1,
                    proc,
                    req_id: json!(1199),
                    session_id: "sub-finish".to_string(),
                    parent_session_id: Some("sess-parent".to_string()),
                    tool_name: "run_command".to_string(),
                    questions: Vec::new(),
                    allow_option_id: "allow".to_string(),
                    deny_option_id: "deny".to_string(),
                },
            );
        }
        let err = manager
            .invalidate_idle_session("sess-parent")
            .expect_err("pending subagent permission must block parent invalidation");
        assert!(err.to_string().contains("has pending permissions"));
        {
            let mut state = lock_unpoisoned(&manager.inner.state);
            assert!(state.loaded_sessions.contains("sess-parent"));
            state.pending_permissions.remove("perm-sub-orphan");
        }

        // Once subagent permission is cleared, invalidate_idle_session succeeds cleanly.
        manager
            .invalidate_idle_session("sess-parent")
            .expect("invalidate_idle_session succeeds once subagent permissions clear");

        manager.shutdown();
        starter.join_servers();
        assert!(saw_sub_perm_cancelled.load(Ordering::Acquire));
    }

    #[test]
    fn start_session_failure_invokes_on_create_failed_callback() {
        let starter = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize req");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );

                let new_req = read_json_line(&mut reader).expect("session/new req");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": new_req["id"],
                        "error": { "code": -32000, "message": "boom during session/new" }
                    }),
                );

                while read_json_line(&mut reader).is_some() {}
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });
        let manager = Arc::new(manager);

        let (tx_cb, rx_cb) = mpsc::sync_channel::<String>(1);
        let mgr_cb = Arc::clone(&manager);
        manager
            .start_session_with_options(
                "/ws/fail-proj".to_string(),
                "hello".to_string(),
                StartSessionOptions {
                    on_create_failed: Some(Box::new(move |err| {
                        // Must run outside `inner.state` lock so calling manager methods does not deadlock.
                        let _ = mgr_cb.invalidate_idle_session("nonexistent");
                        let _ = tx_cb.send(err);
                    })),
                    ..Default::default()
                },
            )
            .expect("start_session_with_options spawns worker");

        let cb_err = rx_cb
            .recv_timeout(Duration::from_secs(3))
            .expect("on_create_failed callback fired");
        assert!(cb_err.contains("boom during session/new"));

        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        });
        assert!(events.iter().any(|ev| matches!(
            ev,
            AcpEvent::SessionCreateFailed { error, .. } if error.contains("boom during session/new")
        )));

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn send_prompt_with_options_dispatches_hidden_context_while_emitting_clean_turn_started() {
        let clean_prompt = "Clean step prompt".to_string();
        let dispatched_prompt = format!(
            "[AGENT_MANAGER_HANDOFF_START]\nHidden workflow context\n[AGENT_MANAGER_HANDOFF_END]\n\n{clean_prompt}"
        );
        let expected_dispatched = dispatched_prompt.clone();

        let starter = ScriptedAcpStarter::new(move |_| {
            let expected_dispatched = expected_dispatched.clone();
            Ok(Box::new(move |_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize req");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );

                let load_req = read_json_line(&mut reader).expect("session/load req");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": load_req["id"],
                        "result": {}
                    }),
                );

                let prompt_req = read_json_line(&mut reader).expect("session/prompt req");
                assert_eq!(
                    prompt_req["params"]["prompt"],
                    json!([{ "type": "text", "text": expected_dispatched }])
                );
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": prompt_req["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );

                while read_json_line(&mut reader).is_some() {}
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        manager
            .send_prompt_with_options(
                "sess-wf-1".to_string(),
                "/ws/wf".to_string(),
                clean_prompt.clone(),
                SendPromptOptions {
                    model: None,
                    dispatched_prompt: Some(dispatched_prompt),
                    attachments: Vec::new(),
                },
            )
            .expect("send_prompt_with_options succeeds");

        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(events.iter().any(|ev| matches!(
            ev,
            AcpEvent::TurnStarted {
                session_id, prompt, ..
            } if session_id == "sess-wf-1" && prompt == &clean_prompt
        )));

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn dynamic_auto_approve_provider_approves_acp_permission_without_mutating_snapshot() {
        use crate::auto_approve::{AutoApproveConfig, AutoApproveManager};
        use std::collections::HashSet;

        let auto_approve = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));
        auto_approve
            .set_dynamic_session_provider(Arc::new(|| HashSet::from(["sess-wf-auto".to_string()])));

        let saw_allow = Arc::new(AtomicBool::new(false));
        let saw_allow_srv = Arc::clone(&saw_allow);

        let starter = ScriptedAcpStarter::new(move |_| {
            let saw_allow_srv = Arc::clone(&saw_allow_srv);
            Ok(Box::new(move |_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );

                let load_req = read_json_line(&mut reader).expect("session/load");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": load_req["id"],
                        "result": {}
                    }),
                );

                let prompt_req = read_json_line(&mut reader).expect("session/prompt");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 99,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-wf-auto",
                            "toolCall": { "title": "run_command", "rawInput": { "CommandLine": "ls" } },
                            "options": [
                                { "optionId": "allow-once", "kind": "allow_once", "name": "Allow" },
                                { "optionId": "reject-once", "kind": "reject_once", "name": "Deny" }
                            ]
                        }
                    }),
                );

                let perm_resp = read_json_line(&mut reader).expect("permission response");
                assert_eq!(perm_resp["id"], 99);
                if perm_resp["result"]["outcome"]["optionId"] == "allow-once" {
                    saw_allow_srv.store(true, Ordering::Release);
                }

                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": prompt_req["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );

                while read_json_line(&mut reader).is_some() {}
            }))
        });

        let (manager, rx) = AcpManager::with_auto_approve(
            AcpConfig {
                home_dir: None,
                binary_path: Some(PathBuf::from("/fake/agy")),
                app_data_dir: "antigravity".to_string(),
                disable_sandbox: false,
                agent_type: AgentType::Antigravity,
                starter: starter.clone(),
            },
            Some(Arc::clone(&auto_approve)),
        );

        manager
            .send_prompt(
                "sess-wf-auto".to_string(),
                "/ws/wf".to_string(),
                "run".to_string(),
            )
            .expect("send_prompt succeeds");

        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, AcpEvent::PermissionRequested(_)))
        );
        assert!(saw_allow.load(Ordering::Acquire));
        assert!(auto_approve.snapshot().sessions.is_empty());

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn acp_manager_supports_empty_prompt_with_image_and_fails_fast_on_missing_attachment() {
        use base64::Engine as _;

        use crate::attachments::{ATTACHMENT_KIND_UPLOAD, ResolvedPromptAttachment};
        use crate::models::PromptAttachment;

        // --- Fail-fast: missing attachment file errors synchronously ---
        let fail_starter = ScriptedAcpStarter::new(|_| Ok(Box::new(|_, _reader, _writer| {})));
        let (fail_manager, fail_rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: fail_starter.clone(),
        });

        let missing_dir = TempDir::new("missing-att");
        let missing_att = ResolvedPromptAttachment {
            attachment: PromptAttachment {
                id: "att-missing".to_string(),
                kind: ATTACHMENT_KIND_UPLOAD.to_string(),
                name: "gone.png".to_string(),
                rel_path: String::new(),
                mime_type: "image/png".to_string(),
                size_bytes: 12,
                is_image: true,
            },
            abs_path: missing_dir.path().join("gone.png"),
        };

        // start_session_with_options: Err before any subprocess spawn.
        let err = fail_manager
            .start_session_with_options(
                "/ws/att".to_string(),
                String::new(),
                StartSessionOptions {
                    attachments: vec![missing_att.clone()],
                    ..Default::default()
                },
            )
            .expect_err("missing attachment must fail synchronously");
        assert!(matches!(err, CoreError::Acp(_)));
        assert_eq!(fail_starter.start_count(), 0);
        assert!(matches!(fail_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));

        // send_prompt_with_options: Err before claiming active_turns / TurnStarted.
        let err = fail_manager
            .send_prompt_with_options(
                "sess-missing".to_string(),
                "/ws/att".to_string(),
                String::new(),
                SendPromptOptions {
                    attachments: vec![missing_att],
                    ..Default::default()
                },
            )
            .expect_err("missing attachment must fail synchronously");
        assert!(matches!(err, CoreError::Acp(_)));
        assert_eq!(fail_starter.start_count(), 0);
        assert!(matches!(fail_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));

        // active_turns was NOT claimed: a plain empty prompt still reports the
        // validation error rather than "already has an active turn".
        let err = fail_manager
            .send_prompt_with_options(
                "sess-missing".to_string(),
                "/ws/att".to_string(),
                String::new(),
                SendPromptOptions::default(),
            )
            .expect_err("empty prompt without attachments must fail");
        assert!(err.to_string().contains("prompt must not be empty"));

        fail_manager.shutdown();
        fail_starter.join_servers();

        // --- Happy path: image-only prompt sends text + image blocks ---
        let img_dir = TempDir::new("img-att");
        let png_path = img_dir.path().join("pixel.png");
        let png_bytes: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x01, 0x02, 0x03,
        ];
        fs::write(&png_path, png_bytes).expect("write png");
        let image_att = ResolvedPromptAttachment {
            attachment: PromptAttachment {
                id: "att-img".to_string(),
                kind: ATTACHMENT_KIND_UPLOAD.to_string(),
                name: "pixel.png".to_string(),
                rel_path: String::new(),
                mime_type: "image/png".to_string(),
                size_bytes: png_bytes.len() as i64,
                is_image: true,
            },
            abs_path: png_path,
        };
        let expected_meta = image_att.attachment.clone();

        let prompt_params = Arc::new(Mutex::new(Vec::<Value>::new()));
        let params_for_handler = Arc::clone(&prompt_params);
        let starter = ScriptedAcpStarter::new(move |_| {
            let params = Arc::clone(&params_for_handler);
            Ok(Box::new(move |_, mut reader, mut writer| {
                // initialize
                let init_req = read_json_line(&mut reader).expect("initialize req");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );
                // session/new
                let new_req = read_json_line(&mut reader).expect("session/new req");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": new_req["id"],
                        "result": { "sessionId": "sess-img" }
                    }),
                );
                // session/prompt turns (loop for the follow-up send_prompt)
                while let Some(req) = read_json_line(&mut reader) {
                    if req["method"] == "session/prompt" {
                        params
                            .lock()
                            .expect("params lock")
                            .push(req["params"].clone());
                        write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": { "stopReason": "end_turn" }
                            }),
                        );
                    }
                }
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: false,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });

        // Image-only start_session: empty display prompt is allowed.
        manager
            .start_session_with_options(
                "/ws/att".to_string(),
                String::new(),
                StartSessionOptions {
                    attachments: vec![image_att.clone()],
                    ..Default::default()
                },
            )
            .expect("image-only start_session dispatches");

        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        let created = events
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::SessionCreated { attachments, .. } => Some(attachments.clone()),
                _ => None,
            })
            .expect("SessionCreated emitted");
        assert_eq!(created, vec![expected_meta.clone()]);

        // Follow-up turn on the same session carries attachments on TurnStarted.
        manager
            .send_prompt_with_options(
                "sess-img".to_string(),
                "/ws/att".to_string(),
                String::new(),
                SendPromptOptions {
                    attachments: vec![image_att],
                    ..Default::default()
                },
            )
            .expect("image-only send_prompt dispatches");

        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        let turn_started = events
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::TurnStarted {
                    session_id,
                    attachments,
                    ..
                } if session_id == "sess-img" => Some(attachments.clone()),
                _ => None,
            })
            .expect("TurnStarted emitted");
        assert_eq!(turn_started, vec![expected_meta]);

        // Both session/prompt calls carried text + image blocks.
        let captured = prompt_params.lock().expect("params lock").clone();
        assert_eq!(captured.len(), 2);
        for params in &captured {
            let blocks = params["prompt"].as_array().expect("prompt blocks");
            assert_eq!(blocks.len(), 2);
            assert_eq!(blocks[0]["type"], "text");
            assert_eq!(
                blocks[0]["text"],
                crate::attachments::EMPTY_ATTACHMENT_PROMPT_FALLBACK
            );
            assert_eq!(blocks[1]["type"], "image");
            assert_eq!(blocks[1]["mimeType"], "image/png");
            assert_eq!(
                blocks[1]["data"],
                base64::engine::general_purpose::STANDARD.encode(png_bytes)
            );
        }

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn default_cline_config_uses_acp_args_and_expected_flags() {
        let temp = TempDir::new("default-cline-cfg");
        let bin_dir = temp.path().join(".local/bin");
        fs::create_dir_all(&bin_dir).expect("create bin dir");
        let cline_bin = bin_dir.join("cline");
        fs::write(&cline_bin, b"#!/bin/sh\nexit 0\n").expect("write fake cline");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&cline_bin, fs::Permissions::from_mode(0o755))
                .expect("set executable permission");
        }

        let cfg = AcpConfig::default_cline(Some(temp.path()));
        assert_eq!(cfg.binary_path, Some(cline_bin));
        assert_eq!(cfg.agent_type, AgentType::Cline);
        assert_eq!(cfg.acp_args(), vec!["--acp".to_string()]);
        assert!(!cfg.supports_images());
        assert!(cfg.forces_auto_approve_off());
        assert!(cfg.uses_config_option_model());
        assert_eq!(cfg.session_id_prefix(), Some("cline-"));

        let agy = AcpConfig::default_antigravity(Some(temp.path()));
        assert_eq!(agy.agent_type, AgentType::Antigravity);
        assert!(agy.supports_images());
        assert!(!agy.forces_auto_approve_off());
        assert_eq!(agy.session_id_prefix(), None);
    }

    #[test]
    fn cline_session_flow_forces_auto_approve_off_maps_ids_and_uses_config_option_model() {
        use crate::models::PromptAttachment;

        let seen_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_for_handler = Arc::clone(&seen_requests);
        let starter = ScriptedAcpStarter::new(move |_| {
            let seen = Arc::clone(&seen_for_handler);
            Ok(Box::new(move |_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("initialize req");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );
                let new_req = read_json_line(&mut reader).expect("session/new req");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": new_req["id"],
                        "result": {
                            "sessionId": "raw-1",
                            "models": {
                                "currentModelId": "m1",
                                "availableModels": [
                                    { "modelId": "m1", "name": "Model One" },
                                    { "modelId": "m2", "name": "Model Two" }
                                ]
                            }
                        }
                    }),
                );
                let auto_req = read_json_line(&mut reader).expect("auto_approve req");
                seen.lock().expect("seen").push(auto_req.clone());
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": auto_req["id"],
                        "result": {}
                    }),
                );
                let model_req = read_json_line(&mut reader).expect("model req");
                seen.lock().expect("seen").push(model_req.clone());
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": model_req["id"],
                        "result": {}
                    }),
                );
                let prompt_req = read_json_line(&mut reader).expect("prompt req");
                seen.lock().expect("seen").push(prompt_req.clone());
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": "raw-1",
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "content": { "type": "text", "text": "Hi from Cline" }
                            }
                        }
                    }),
                );
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 77,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "raw-1",
                            "toolCall": {
                                "toolCallId": "tc-1",
                                "kind": "run_command",
                                "title": "Run tests"
                            },
                            "options": [
                                { "optionId": "allow-1", "name": "Allow", "kind": "allow_once" },
                                { "optionId": "reject-1", "name": "Reject", "kind": "reject_once" }
                            ]
                        }
                    }),
                );
                while let Some(msg) = read_json_line(&mut reader) {
                    if msg.get("id") == Some(&json!(77)) {
                        assert_eq!(msg["result"]["outcome"]["optionId"], "allow-1");
                        break;
                    }
                }
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": prompt_req["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );
                while read_json_line(&mut reader).is_some() {}
            }))
        });

        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/cline")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::Cline,
            starter: starter.clone(),
        });

        let text_dir = TempDir::new("cline-text-att");
        let notes_path = text_dir.path().join("notes.txt");
        fs::write(&notes_path, "note body").expect("write notes");
        let notes_att = ResolvedPromptAttachment {
            attachment: PromptAttachment {
                id: "att-notes".to_string(),
                kind: crate::attachments::ATTACHMENT_KIND_UPLOAD.to_string(),
                name: "notes.txt".to_string(),
                rel_path: String::new(),
                mime_type: "text/plain".to_string(),
                size_bytes: 9,
                is_image: false,
            },
            abs_path: notes_path,
        };

        manager
            .start_session_with_options(
                "/ws/cline".to_string(),
                "hello cline".to_string(),
                StartSessionOptions {
                    model: Some("m2".to_string()),
                    attachments: vec![notes_att],
                    ..Default::default()
                },
            )
            .expect("start cline session");

        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });
        assert!(events.iter().any(|ev| matches!(
            ev,
            AcpEvent::SessionCreated { session_id, .. } if session_id == "cline-raw-1"
        )));
        assert!(events.iter().any(|ev| matches!(
            ev,
            AcpEvent::Update { session_id, text, .. }
                if session_id == "cline-raw-1" && text == "Hi from Cline"
        )));
        let perm = events
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.clone()),
                _ => None,
            })
            .expect("permission requested");
        assert_eq!(perm.session_id, "cline-raw-1");
        assert!(perm.id.starts_with("perm-cline-raw-1-"));
        assert!(manager.owns_permission(&perm.id));
        manager
            .decide_permission(&perm.id, true)
            .expect("allow permission");

        let done = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(done.iter().any(|ev| matches!(
            ev,
            AcpEvent::TurnCompleted { session_id, cancelled: false, error: None }
                if session_id == "cline-raw-1"
        )));

        let seen = seen_requests.lock().expect("seen").clone();
        assert_eq!(seen.len(), 3);
        let auto = &seen[0];
        assert_eq!(auto["method"], "session/set_config_option");
        assert_eq!(
            auto["params"],
            json!({ "sessionId": "raw-1", "configId": "auto_approve", "value": false })
        );
        let model = &seen[1];
        assert_eq!(model["method"], "session/set_config_option");
        assert_eq!(
            model["params"],
            json!({ "sessionId": "raw-1", "configId": "model", "value": "m2" })
        );
        let prompt = &seen[2];
        assert_eq!(prompt["method"], "session/prompt");
        assert_eq!(prompt["params"]["sessionId"], "raw-1");
        let blocks = prompt["params"]["prompt"].as_array().expect("blocks");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0]["type"], "text");
        let text = blocks[0]["text"].as_str().expect("text");
        assert!(text.contains("hello cline"));
        assert!(text.contains("note body"));

        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn cline_rejects_images_maps_missing_binary_auth_and_protocol_errors() {
        use crate::attachments::{ATTACHMENT_KIND_UPLOAD, ResolvedPromptAttachment};
        use crate::models::PromptAttachment;

        // Image rejection happens before any subprocess spawn.
        let starter = ScriptedAcpStarter::new(|_| Ok(Box::new(|_, _r, _w| {})));
        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/cline")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::Cline,
            starter: starter.clone(),
        });
        let img_att = ResolvedPromptAttachment {
            attachment: PromptAttachment {
                id: "att-img".to_string(),
                kind: ATTACHMENT_KIND_UPLOAD.to_string(),
                name: "pixel.png".to_string(),
                is_image: true,
                mime_type: "image/png".to_string(),
                ..PromptAttachment::default()
            },
            abs_path: PathBuf::from("/tmp/does-not-exist.png"),
        };
        let err = manager
            .start_session_with_options(
                "/ws/cline".to_string(),
                "look".to_string(),
                StartSessionOptions {
                    attachments: vec![img_att.clone()],
                    ..Default::default()
                },
            )
            .expect_err("cline rejects images");
        assert!(err.to_string().contains(CLINE_IMAGE_UNSUPPORTED_CODE));
        let err = manager
            .send_prompt_with_options(
                "cline-raw-1".to_string(),
                "/ws/cline".to_string(),
                "look".to_string(),
                SendPromptOptions {
                    attachments: vec![img_att],
                    ..Default::default()
                },
            )
            .expect_err("cline rejects images on prompt");
        assert!(err.to_string().contains(CLINE_IMAGE_UNSUPPORTED_CODE));
        assert_eq!(starter.start_count(), 0);
        assert!(rx.try_recv().is_err());
        manager.shutdown();
        starter.join_servers();

        // Missing binary maps to install instructions.
        let (missing, missing_rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: None,
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::Cline,
            starter: starter.clone(),
        });
        missing
            .start_session("/ws/cline".to_string(), "hi".to_string())
            .expect("dispatch");
        let ev = recv_until(&missing_rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        })
        .pop()
        .expect("event");
        match ev {
            AcpEvent::SessionCreateFailed { error, .. } => {
                assert!(error.contains("Cline CLI not found"), "{error}");
                assert!(error.contains("cline auth"), "{error}");
            }
            other => panic!("unexpected: {other:?}"),
        }
        missing.shutdown();

        // Initialize failure maps to incompatible protocol message.
        let proto_starter = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("init");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "error": { "code": -32600, "message": "bad protocol" }
                    }),
                );
            }))
        });
        let (proto_mgr, proto_rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/cline")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::Cline,
            starter: proto_starter.clone(),
        });
        proto_mgr
            .start_session("/ws/cline".to_string(), "hi".to_string())
            .expect("dispatch");
        let ev = recv_until(&proto_rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        })
        .pop()
        .expect("event");
        match ev {
            AcpEvent::SessionCreateFailed { error, .. } => {
                assert!(
                    error.contains(CLINE_INCOMPATIBLE_PROTOCOL_MESSAGE),
                    "{error}"
                );
            }
            other => panic!("unexpected: {other:?}"),
        }
        proto_mgr.shutdown();
        proto_starter.join_servers();

        // authRequired on session/new maps to the cline auth message.
        let auth_starter = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("init");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );
                let new_req = read_json_line(&mut reader).expect("new");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": new_req["id"],
                        "error": { "code": -32000, "message": "authRequired" }
                    }),
                );
            }))
        });
        let (auth_mgr, auth_rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/cline")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::Cline,
            starter: auth_starter.clone(),
        });
        auth_mgr
            .start_session("/ws/cline".to_string(), "hi".to_string())
            .expect("dispatch");
        let ev = recv_until(&auth_rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        })
        .pop()
        .expect("event");
        match ev {
            AcpEvent::SessionCreateFailed { error, .. } => {
                assert!(error.contains("Cline is not signed in"), "{error}");
            }
            other => panic!("unexpected: {other:?}"),
        }
        auth_mgr.shutdown();
        auth_starter.join_servers();
    }

    #[test]
    fn default_cursor_and_devin_configs_set_expected_flags() {
        let temp = TempDir::new("default-cd-cfg");
        let bin_dir = temp.path().join(".local/bin");
        fs::create_dir_all(&bin_dir).expect("create bin dir");
        let grok_bin = bin_dir.join("grok");
        let devin_bin = bin_dir.join("devin");
        for path in [&grok_bin, &devin_bin] {
            fs::write(path, b"#!/bin/sh\nexit 0\n").expect("write fake bin");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(0o755))
                    .expect("set executable permission");
            }
        }

        let cursor = AcpConfig::default_cursor(Some(temp.path()));
        assert_eq!(cursor.binary_path, Some(grok_bin));
        assert_eq!(cursor.agent_type, AgentType::Cursor);
        assert_eq!(
            cursor.acp_args(),
            vec!["agent".to_string(), "stdio".to_string()]
        );
        assert!(cursor.supports_images());
        assert!(!cursor.forces_auto_approve_off());
        assert!(cursor.uses_config_option_model());
        assert_eq!(cursor.session_id_prefix(), Some("cursor-"));
        assert_eq!(
            cursor.extra_env(),
            vec![("NO_OPEN_BROWSER".to_string(), "1".to_string())]
        );

        let devin = AcpConfig::default_devin(Some(temp.path()));
        assert_eq!(devin.binary_path, Some(devin_bin));
        assert_eq!(devin.agent_type, AgentType::Devin);
        assert_eq!(
            devin.acp_args(),
            vec![
                "acp".to_string(),
                "--process-model".to_string(),
                "in-process".to_string()
            ]
        );
        assert!(devin.supports_images());
        assert!(devin.uses_config_option_model());
        assert_eq!(devin.session_id_prefix(), Some("devin-"));
        assert!(devin.extra_env().is_empty());
    }

    #[test]
    fn cursor_and_devin_flows_map_prefixes_args_and_accept_images() {
        use crate::attachments::{ATTACHMENT_KIND_UPLOAD, ResolvedPromptAttachment};
        use crate::models::PromptAttachment;

        let img_dir = TempDir::new("cd-img-att");
        let png_path = img_dir.path().join("pixel.png");
        let png_bytes: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00];
        fs::write(&png_path, png_bytes).expect("write png");
        let image_att = ResolvedPromptAttachment {
            attachment: PromptAttachment {
                id: "att-img".to_string(),
                kind: ATTACHMENT_KIND_UPLOAD.to_string(),
                name: "pixel.png".to_string(),
                rel_path: String::new(),
                mime_type: "image/png".to_string(),
                size_bytes: png_bytes.len() as i64,
                is_image: true,
            },
            abs_path: png_path,
        };

        for (agent, binary, raw_id, app_id) in [
            (AgentType::Cursor, "/fake/grok", "raw-c1", "cursor-raw-c1"),
            (AgentType::Devin, "/fake/devin", "raw-d1", "devin-raw-d1"),
        ] {
            let seen_prompt: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
            let seen_for_handler = Arc::clone(&seen_prompt);
            let raw_id_owned = raw_id.to_string();
            let starter = ScriptedAcpStarter::new(move |_| {
                let seen = Arc::clone(&seen_for_handler);
                let raw_id = raw_id_owned.clone();
                Ok(Box::new(move |_, mut reader, mut writer| {
                    let init_req = read_json_line(&mut reader).expect("init");
                    write_json_line(
                        &mut writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": init_req["id"],
                            "result": { "protocolVersion": 1 }
                        }),
                    );
                    let new_req = read_json_line(&mut reader).expect("new");
                    write_json_line(
                        &mut writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": new_req["id"],
                            "result": { "sessionId": raw_id.clone() }
                        }),
                    );
                    let prompt_req = read_json_line(&mut reader).expect("prompt");
                    assert_eq!(prompt_req["method"], "session/prompt");
                    assert_eq!(prompt_req["params"]["sessionId"], raw_id.as_str());
                    seen.lock()
                        .expect("seen")
                        .push(prompt_req["params"].clone());
                    write_json_line(
                        &mut writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": prompt_req["id"],
                            "result": { "stopReason": "end_turn" }
                        }),
                    );
                    while read_json_line(&mut reader).is_some() {}
                }))
            });
            let (manager, rx) = AcpManager::new(AcpConfig {
                home_dir: None,
                binary_path: Some(PathBuf::from(binary)),
                app_data_dir: String::new(),
                disable_sandbox: true,
                agent_type: agent.clone(),
                starter: starter.clone(),
            });
            manager
                .start_session_with_options(
                    "/ws/cd".to_string(),
                    "look".to_string(),
                    StartSessionOptions {
                        attachments: vec![image_att.clone()],
                        ..Default::default()
                    },
                )
                .expect("start session with image");
            let events = recv_until(&rx, Duration::from_secs(3), |ev| {
                matches!(ev, AcpEvent::TurnCompleted { .. })
            });
            assert!(events.iter().any(|ev| matches!(
                ev,
                AcpEvent::SessionCreated { session_id, .. } if session_id == app_id
            )));
            let params = seen_prompt.lock().expect("seen").clone();
            assert_eq!(params.len(), 1);
            let blocks = params[0]["prompt"].as_array().expect("blocks");
            assert!(blocks.iter().any(|b| b["type"] == "image"), "{blocks:?}");
            let invocations = starter.invocations();
            let expected_args: Vec<String> = if agent == AgentType::Cursor {
                vec!["agent".to_string(), "stdio".to_string()]
            } else {
                vec![
                    "acp".to_string(),
                    "--process-model".to_string(),
                    "in-process".to_string(),
                ]
            };
            assert_eq!(invocations[0], (binary.to_string(), expected_args));
            manager.shutdown();
            starter.join_servers();
        }
    }

    #[test]
    fn cursor_and_devin_map_missing_binary_auth_and_incompatible_errors() {
        let idle = ScriptedAcpStarter::new(|_| Ok(Box::new(|_, _, _| {})));

        for (agent, missing_needle) in [
            (AgentType::Cursor, "Grok Build/Cursor CLI not found"),
            (AgentType::Devin, "Devin CLI not found"),
        ] {
            let (mgr, rx) = AcpManager::new(AcpConfig {
                home_dir: None,
                binary_path: None,
                app_data_dir: String::new(),
                disable_sandbox: true,
                agent_type: agent,
                starter: idle.clone(),
            });
            mgr.start_session("/ws/cd".to_string(), "hi".to_string())
                .expect("dispatch");
            let ev = recv_until(&rx, Duration::from_secs(3), |ev| {
                matches!(ev, AcpEvent::SessionCreateFailed { .. })
            })
            .pop()
            .expect("event");
            match ev {
                AcpEvent::SessionCreateFailed { error, .. } => {
                    assert!(error.contains(missing_needle), "{error}");
                }
                other => panic!("unexpected: {other:?}"),
            }
            mgr.shutdown();
        }

        // Cursor auth error during initialize.
        let cursor_auth = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("init");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "error": { "code": -32000, "message": "authRequired" }
                    }),
                );
            }))
        });
        let (mgr, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/grok")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::Cursor,
            starter: cursor_auth.clone(),
        });
        mgr.start_session("/ws/cd".to_string(), "hi".to_string())
            .expect("dispatch");
        let ev = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        })
        .pop()
        .expect("event");
        match ev {
            AcpEvent::SessionCreateFailed { error, .. } => {
                assert!(error.contains("Grok Build is not signed in"), "{error}");
                assert!(error.contains("grok login"), "{error}");
            }
            other => panic!("unexpected: {other:?}"),
        }
        mgr.shutdown();
        cursor_auth.join_servers();

        // Devin non-auth initialize error maps to incompatible protocol.
        let devin_bad = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("init");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "error": { "code": -32600, "message": "bad protocol" }
                    }),
                );
            }))
        });
        let (mgr, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/devin")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::Devin,
            starter: devin_bad.clone(),
        });
        mgr.start_session("/ws/cd".to_string(), "hi".to_string())
            .expect("dispatch");
        let ev = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        })
        .pop()
        .expect("event");
        match ev {
            AcpEvent::SessionCreateFailed { error, .. } => {
                assert!(error.contains("Devin CLI is not ACP-compatible"), "{error}");
            }
            other => panic!("unexpected: {other:?}"),
        }
        mgr.shutdown();
        devin_bad.join_servers();

        // Devin "please log in" on session/new maps to the auth message.
        let devin_auth = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("init");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );
                let new_req = read_json_line(&mut reader).expect("new");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": new_req["id"],
                        "error": { "code": -32000, "message": "please log in" }
                    }),
                );
            }))
        });
        let (mgr, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/devin")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::Devin,
            starter: devin_auth.clone(),
        });
        mgr.start_session("/ws/cd".to_string(), "hi".to_string())
            .expect("dispatch");
        let ev = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        })
        .pop()
        .expect("event");
        match ev {
            AcpEvent::SessionCreateFailed { error, .. } => {
                assert!(error.contains("Devin is not signed in"), "{error}");
                assert!(error.contains("devin auth login"), "{error}");
            }
            other => panic!("unexpected: {other:?}"),
        }
        mgr.shutdown();
        devin_auth.join_servers();
    }

    #[test]
    fn default_opencode_config_sets_expected_flags() {
        let temp = TempDir::new("default-oc-cfg");
        let bin_dir = temp.path().join(".local/bin");
        fs::create_dir_all(&bin_dir).expect("create bin dir");
        let opencode_bin = bin_dir.join("opencode");
        fs::write(&opencode_bin, b"#!/bin/sh\nexit 0\n").expect("write fake bin");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&opencode_bin, fs::Permissions::from_mode(0o755))
                .expect("set executable permission");
        }

        let opencode = AcpConfig::default_opencode(Some(temp.path()));
        assert_eq!(opencode.binary_path, Some(opencode_bin));
        assert_eq!(opencode.agent_type, AgentType::OpenCode);
        assert_eq!(opencode.acp_args(), vec!["acp".to_string()]);
        assert!(opencode.supports_images());
        assert!(!opencode.forces_auto_approve_off());
        assert!(opencode.uses_config_option_model());
        assert_eq!(opencode.session_id_prefix(), Some("opencode-"));
        assert!(opencode.extra_env().is_empty());
    }

    #[test]
    fn opencode_flow_maps_prefix_and_accepts_images() {
        use crate::attachments::{ATTACHMENT_KIND_UPLOAD, ResolvedPromptAttachment};
        use crate::models::PromptAttachment;

        let img_dir = TempDir::new("oc-img-att");
        let png_path = img_dir.path().join("pixel.png");
        let png_bytes: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00];
        fs::write(&png_path, png_bytes).expect("write png");
        let image_att = ResolvedPromptAttachment {
            attachment: PromptAttachment {
                id: "att-img".to_string(),
                kind: ATTACHMENT_KIND_UPLOAD.to_string(),
                name: "pixel.png".to_string(),
                rel_path: String::new(),
                mime_type: "image/png".to_string(),
                size_bytes: png_bytes.len() as i64,
                is_image: true,
            },
            abs_path: png_path,
        };
        let seen_prompt: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_for_handler = Arc::clone(&seen_prompt);
        let starter = ScriptedAcpStarter::new(move |_| {
            let seen = Arc::clone(&seen_for_handler);
            Ok(Box::new(move |_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("init");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );
                let new_req = read_json_line(&mut reader).expect("new");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": new_req["id"],
                        "result": { "sessionId": "raw-o1" }
                    }),
                );
                let prompt_req = read_json_line(&mut reader).expect("prompt");
                assert_eq!(prompt_req["method"], "session/prompt");
                assert_eq!(prompt_req["params"]["sessionId"], "raw-o1");
                seen.lock()
                    .expect("seen")
                    .push(prompt_req["params"].clone());
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": prompt_req["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );
                while read_json_line(&mut reader).is_some() {}
            }))
        });
        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/opencode")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::OpenCode,
            starter: starter.clone(),
        });
        manager
            .start_session_with_options(
                "/ws/oc".to_string(),
                "look".to_string(),
                StartSessionOptions {
                    attachments: vec![image_att],
                    ..Default::default()
                },
            )
            .expect("start session with image");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(events.iter().any(|ev| matches!(
            ev,
            AcpEvent::SessionCreated { session_id, .. } if session_id == "opencode-raw-o1"
        )));
        let params = seen_prompt.lock().expect("seen").clone();
        assert_eq!(params.len(), 1);
        let blocks = params[0]["prompt"].as_array().expect("blocks");
        assert!(blocks.iter().any(|b| b["type"] == "image"), "{blocks:?}");
        let invocations = starter.invocations();
        assert_eq!(
            invocations[0],
            ("/fake/opencode".to_string(), vec!["acp".to_string()])
        );
        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn opencode_maps_missing_binary_auth_and_incompatible_errors() {
        let idle = ScriptedAcpStarter::new(|_| Ok(Box::new(|_, _, _| {})));
        let (mgr, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: None,
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::OpenCode,
            starter: idle.clone(),
        });
        mgr.start_session("/ws/oc".to_string(), "hi".to_string())
            .expect("dispatch");
        let ev = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        })
        .pop()
        .expect("event");
        match ev {
            AcpEvent::SessionCreateFailed { error, .. } => {
                assert!(error.contains("OpenCode CLI not found"), "{error}");
            }
            other => panic!("unexpected: {other:?}"),
        }
        mgr.shutdown();

        // Auth error during initialize maps to the OpenCode auth message.
        let opencode_auth = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("init");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "error": { "code": -32000, "message": "Run `opencode auth login` first" }
                    }),
                );
            }))
        });
        let (mgr, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/opencode")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::OpenCode,
            starter: opencode_auth.clone(),
        });
        mgr.start_session("/ws/oc".to_string(), "hi".to_string())
            .expect("dispatch");
        let ev = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        })
        .pop()
        .expect("event");
        match ev {
            AcpEvent::SessionCreateFailed { error, .. } => {
                assert!(error.contains("OpenCode is not signed in"), "{error}");
                assert!(error.contains("opencode auth login"), "{error}");
            }
            other => panic!("unexpected: {other:?}"),
        }
        mgr.shutdown();
        opencode_auth.join_servers();

        // Non-auth initialize error maps to incompatible protocol.
        let opencode_bad = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("init");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "error": { "code": -32600, "message": "bad protocol" }
                    }),
                );
            }))
        });
        let (mgr, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/opencode")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::OpenCode,
            starter: opencode_bad.clone(),
        });
        mgr.start_session("/ws/oc".to_string(), "hi".to_string())
            .expect("dispatch");
        let ev = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        })
        .pop()
        .expect("event");
        match ev {
            AcpEvent::SessionCreateFailed { error, .. } => {
                assert!(
                    error.contains("OpenCode CLI is not ACP-compatible"),
                    "{error}"
                );
            }
            other => panic!("unexpected: {other:?}"),
        }
        mgr.shutdown();
        opencode_bad.join_servers();
    }

    #[test]
    fn opencode_model_uses_config_option_string() {
        let seen: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_for_handler = Arc::clone(&seen);
        let starter = ScriptedAcpStarter::new(move |_| {
            let seen = Arc::clone(&seen_for_handler);
            Ok(Box::new(move |_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("init");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );
                let new_req = read_json_line(&mut reader).expect("new");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": new_req["id"],
                        "result": { "sessionId": "raw-om" }
                    }),
                );
                while let Some(req) = read_json_line(&mut reader) {
                    seen.lock().expect("seen").push(req.clone());
                    match req["method"].as_str() {
                        Some("session/set_config_option") => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": {}
                            }),
                        ),
                        Some("session/prompt") => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": { "stopReason": "end_turn" }
                            }),
                        ),
                        _ => {}
                    }
                }
            }))
        });
        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/opencode")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::OpenCode,
            starter: starter.clone(),
        });
        manager
            .start_session_with_options(
                "/ws/om".to_string(),
                "hi".to_string(),
                StartSessionOptions {
                    model: Some("opencode/model-x".to_string()),
                    ..Default::default()
                },
            )
            .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, AcpEvent::TurnCompleted { error: None, .. }))
        );
        let seen = seen.lock().expect("seen").clone();
        let model_reqs: Vec<&Value> = seen
            .iter()
            .filter(|r| r["method"] == "session/set_config_option")
            .collect();
        assert_eq!(model_reqs.len(), 1);
        assert_eq!(model_reqs[0]["params"]["configId"], json!("model"));
        assert_eq!(model_reqs[0]["params"]["value"], json!("opencode/model-x"));
        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn cursor_model_option_retries_object_value_on_invalid_params() {
        let seen: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_for_handler = Arc::clone(&seen);
        let starter = ScriptedAcpStarter::new(move |_| {
            let seen = Arc::clone(&seen_for_handler);
            Ok(Box::new(move |_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("init");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );
                let new_req = read_json_line(&mut reader).expect("new");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": new_req["id"],
                        "result": { "sessionId": "raw-cm" }
                    }),
                );
                while let Some(req) = read_json_line(&mut reader) {
                    seen.lock().expect("seen").push(req.clone());
                    match req["method"].as_str() {
                        Some("session/set_config_option") => {
                            if req["params"]["value"].is_string() {
                                write_json_line(
                                    &mut writer,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "id": req["id"],
                                        "error": { "code": -32602, "message": "Invalid params" }
                                    }),
                                );
                            } else {
                                write_json_line(
                                    &mut writer,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "id": req["id"],
                                        "result": {}
                                    }),
                                );
                            }
                        }
                        Some("session/prompt") => {
                            write_json_line(
                                &mut writer,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": req["id"],
                                    "result": { "stopReason": "end_turn" }
                                }),
                            );
                        }
                        _ => {}
                    }
                }
            }))
        });
        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/grok")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::Cursor,
            starter: starter.clone(),
        });
        manager
            .start_session_with_options(
                "/ws/cm".to_string(),
                "hi".to_string(),
                StartSessionOptions {
                    model: Some("m2".to_string()),
                    ..Default::default()
                },
            )
            .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, AcpEvent::TurnCompleted { error: None, .. }))
        );
        let seen = seen.lock().expect("seen").clone();
        let model_reqs: Vec<&Value> = seen
            .iter()
            .filter(|r| r["method"] == "session/set_config_option")
            .collect();
        assert_eq!(model_reqs.len(), 2);
        assert_eq!(model_reqs[0]["params"]["value"], json!("m2"));
        assert_eq!(model_reqs[1]["params"]["value"], json!({ "value": "m2" }));
        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn devin_switches_unsafe_mode_before_prompt() {
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_for_handler = Arc::clone(&seen);
        let starter = ScriptedAcpStarter::new(move |_| {
            let seen = Arc::clone(&seen_for_handler);
            Ok(Box::new(move |_, mut reader, mut writer| {
                while let Some(req) = read_json_line(&mut reader) {
                    let method = req["method"].as_str().unwrap_or("").to_string();
                    seen.lock().expect("seen").push(method.clone());
                    match method.as_str() {
                        "initialize" => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": { "protocolVersion": 1 }
                            }),
                        ),
                        "session/new" => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": {
                                    "sessionId": "raw-dm",
                                    "modes": { "currentModeId": "smart" }
                                }
                            }),
                        ),
                        "session/set_mode" => {
                            assert_eq!(
                                req["params"],
                                json!({ "sessionId": "raw-dm", "modeId": "accept-edits" })
                            );
                            write_json_line(
                                &mut writer,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": req["id"],
                                    "result": {}
                                }),
                            );
                        }
                        "session/prompt" => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": { "stopReason": "end_turn" }
                            }),
                        ),
                        _ => {}
                    }
                }
            }))
        });
        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/devin")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::Devin,
            starter: starter.clone(),
        });
        manager
            .start_session("/ws/dm".to_string(), "hi".to_string())
            .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(events.iter().any(|ev| matches!(
            ev,
            AcpEvent::SessionCreated { session_id, .. } if session_id == "devin-raw-dm"
        )));
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, AcpEvent::TurnCompleted { error: None, .. }))
        );
        let seen = seen.lock().expect("seen").clone();
        let set_mode_idx = seen
            .iter()
            .position(|m| m == "session/set_mode")
            .expect("set_mode");
        let prompt_idx = seen
            .iter()
            .position(|m| m == "session/prompt")
            .expect("prompt");
        assert!(set_mode_idx < prompt_idx, "{seen:?}");
        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn devin_aborts_turn_when_mode_switch_fails() {
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_for_handler = Arc::clone(&seen);
        let starter = ScriptedAcpStarter::new(move |_| {
            let seen = Arc::clone(&seen_for_handler);
            Ok(Box::new(move |_, mut reader, mut writer| {
                while let Some(req) = read_json_line(&mut reader) {
                    let method = req["method"].as_str().unwrap_or("").to_string();
                    seen.lock().expect("seen").push(method.clone());
                    match method.as_str() {
                        "initialize" => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": { "protocolVersion": 1 }
                            }),
                        ),
                        "session/new" => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "result": {
                                    "sessionId": "raw-df",
                                    "modes": { "currentModeId": "bypass" }
                                }
                            }),
                        ),
                        "session/set_mode" => write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "error": { "code": -32602, "message": "unknown mode" }
                            }),
                        ),
                        _ => {}
                    }
                }
            }))
        });
        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/devin")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::Devin,
            starter: starter.clone(),
        });
        manager
            .start_session("/ws/df".to_string(), "hi".to_string())
            .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        });
        match events.last() {
            Some(AcpEvent::SessionCreateFailed { error, .. }) => {
                assert!(error.contains("Devin safe mode switch failed"), "{error}");
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, AcpEvent::SessionCreated { .. }))
        );
        manager.shutdown();
        starter.join_servers();
        let seen = seen.lock().expect("seen").clone();
        assert!(!seen.iter().any(|m| m == "session/prompt"), "{seen:?}");
    }

    #[test]
    fn antigravity_owns_session_excludes_codex_prefix() {
        let starter = ScriptedAcpStarter::new(|_| Ok(Box::new(|_, _reader, _writer| {})));
        let (manager, _rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: true,
            agent_type: AgentType::Antigravity,
            starter,
        });
        assert!(!manager.owns_session("codex-x"));
        assert!(manager.owns_session("agy-1"));
        manager.shutdown();
    }

    #[test]
    fn devin_declines_elicitation_without_stalling_turn() {
        let elicitation_result: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let elicitation_for_handler = Arc::clone(&elicitation_result);
        let starter = ScriptedAcpStarter::new(move |_| {
            let elicitation = Arc::clone(&elicitation_for_handler);
            Ok(Box::new(move |_, mut reader, mut writer| {
                let init_req = read_json_line(&mut reader).expect("init");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": init_req["id"],
                        "result": { "protocolVersion": 1 }
                    }),
                );
                let new_req = read_json_line(&mut reader).expect("new");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": new_req["id"],
                        "result": {
                            "sessionId": "raw-de",
                            "modes": { "currentModeId": "accept-edits" }
                        }
                    }),
                );
                let prompt_req = read_json_line(&mut reader).expect("prompt");
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": "raw-de",
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "content": { "type": "text", "text": "Need input" }
                            }
                        }
                    }),
                );
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 91,
                        "method": "elicitation/create",
                        "params": { "sessionId": "raw-de", "message": "Pick one" }
                    }),
                );
                while let Some(msg) = read_json_line(&mut reader) {
                    if msg.get("id") == Some(&json!(91)) {
                        *elicitation.lock().expect("elicitation") = Some(msg["result"].clone());
                        break;
                    }
                }
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": prompt_req["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                );
                while read_json_line(&mut reader).is_some() {}
            }))
        });
        let (manager, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/devin")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::Devin,
            starter: starter.clone(),
        });
        manager
            .start_session("/ws/de".to_string(), "hi".to_string())
            .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, AcpEvent::TurnCompleted { error: None, .. }))
        );
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, AcpEvent::PermissionRequested(_)))
        );
        assert_eq!(
            elicitation_result.lock().expect("elicitation").clone(),
            Some(json!({ "action": "decline" }))
        );
        manager.shutdown();
        starter.join_servers();
    }

    #[test]
    fn discover_models_covers_cursor_devin_and_cline_protocols() {
        // Cursor: calls cursor/list_available_models, never session/new.
        let cursor_methods = Arc::new(Mutex::new(Vec::<String>::new()));
        let cursor_seen = Arc::clone(&cursor_methods);
        let cursor_starter = ScriptedAcpStarter::new(move |_| {
            let seen = Arc::clone(&cursor_seen);
            Ok(Box::new(move |_, mut reader, mut writer| {
                while let Some(msg) = read_json_line(&mut reader) {
                    let method = msg["method"].as_str().unwrap_or("").to_string();
                    seen.lock().unwrap().push(method.clone());
                    let resp = match method.as_str() {
                        "initialize" => json!({ "protocolVersion": 1 }),
                        "cursor/list_available_models" => json!({
                            "models": [
                                { "value": "default", "name": "Auto" },
                                { "value": "grok-4", "name": "Grok 4" }
                            ]
                        }),
                        _ => json!({}),
                    };
                    write_json_line(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "id": msg["id"], "result": resp }),
                    );
                }
            }))
        });
        let (cursor_mgr, _rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/grok")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::Cursor,
            starter: cursor_starter.clone(),
        });
        let cursor_models = cursor_mgr
            .discover_models(Some("/ws"))
            .expect("cursor discover");
        assert_eq!(cursor_models.len(), 2);
        assert_eq!(cursor_models[0].id, "default");
        assert!(cursor_models[0].is_default);
        assert!(
            !cursor_methods
                .lock()
                .unwrap()
                .contains(&"session/new".to_string())
        );
        cursor_mgr.shutdown();
        cursor_starter.join_servers();

        // Devin: calls _cognition.ai/session/defaultConfigOptions, never session/new.
        let devin_methods = Arc::new(Mutex::new(Vec::<String>::new()));
        let devin_seen = Arc::clone(&devin_methods);
        let devin_starter = ScriptedAcpStarter::new(move |_| {
            let seen = Arc::clone(&devin_seen);
            Ok(Box::new(move |_, mut reader, mut writer| {
                while let Some(msg) = read_json_line(&mut reader) {
                    let method = msg["method"].as_str().unwrap_or("").to_string();
                    seen.lock().unwrap().push(method.clone());
                    let resp = match method.as_str() {
                        "initialize" => json!({ "protocolVersion": 1 }),
                        "_cognition.ai/session/defaultConfigOptions" => json!({
                            "configOptions": [{
                                "id": "primary",
                                "category": "model",
                                "currentValue": "devin/swe-2",
                                "options": [
                                    { "value": "devin/swe-2", "name": "SWE-2" },
                                    { "value": "devin/swe-1", "name": "SWE-1" }
                                ]
                            }]
                        }),
                        _ => json!({}),
                    };
                    write_json_line(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "id": msg["id"], "result": resp }),
                    );
                }
            }))
        });
        let (devin_mgr, _rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/devin")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::Devin,
            starter: devin_starter.clone(),
        });
        let devin_models = devin_mgr
            .discover_models(Some("/ws/de"))
            .expect("devin discover");
        assert_eq!(devin_models.len(), 2);
        assert_eq!(devin_models[0].provider, "devin");
        assert!(devin_models[0].is_default);
        assert!(
            !devin_methods
                .lock()
                .unwrap()
                .contains(&"session/new".to_string())
        );
        devin_mgr.shutdown();
        devin_starter.join_servers();

        // Cline: calls session/new and turns off auto_approve when enabled.
        let cline_calls = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let cline_seen = Arc::clone(&cline_calls);
        let cline_starter = ScriptedAcpStarter::new(move |_| {
            let seen = Arc::clone(&cline_seen);
            Ok(Box::new(move |_, mut reader, mut writer| {
                while let Some(msg) = read_json_line(&mut reader) {
                    let method = msg["method"].as_str().unwrap_or("").to_string();
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    seen.lock().unwrap().push((method.clone(), params));
                    let resp = match method.as_str() {
                        "initialize" => json!({ "protocolVersion": 1 }),
                        "session/new" => json!({
                            "sessionId": "cl-1",
                            "configOptions": [{ "id": "auto_approve", "currentValue": true }],
                            "models": {
                                "currentModelId": "anthropic/claude-sonnet",
                                "availableModels": [
                                    { "modelId": "anthropic/claude-sonnet", "name": "Claude Sonnet" }
                                ]
                            }
                        }),
                        _ => json!({}),
                    };
                    write_json_line(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "id": msg["id"], "result": resp }),
                    );
                }
            }))
        });
        let (cline_mgr, _rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/cline")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::Cline,
            starter: cline_starter.clone(),
        });
        let cline_models = cline_mgr
            .discover_models(Some("/ws/cl"))
            .expect("cline discover");
        assert_eq!(cline_models.len(), 1);
        assert_eq!(cline_models[0].id, "anthropic/claude-sonnet");
        assert!(cline_calls.lock().unwrap().iter().any(|(m, p)| {
            m == "session/set_config_option"
                && p["configId"] == "auto_approve"
                && p["value"] == false
        }));
        cline_mgr.shutdown();
        cline_starter.join_servers();
    }

    #[test]
    fn discover_models_detailed_returns_error_when_binary_missing() {
        let starter = ScriptedAcpStarter::new(|_| Ok(Box::new(|_, _, _| {})));
        let (mgr, _rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: None,
            app_data_dir: String::new(),
            disable_sandbox: true,
            agent_type: AgentType::Antigravity,
            starter,
        });
        let err = mgr.discover_models_detailed(Some("/ws")).unwrap_err();
        assert!(err.to_string().contains("CLI binary not found"));
        mgr.shutdown();
    }

    #[test]
    fn discover_models_detailed_falls_back_to_acp_session_new_without_emitting_session_created() {
        let starter = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                while let Some(msg) = read_json_line(&mut reader) {
                    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                    let resp = match method {
                        "initialize" => json!({ "protocolVersion": 1 }),
                        "session/new" => json!({
                            "sessionId": "probe-sid-1",
                            "models": {
                                "currentModelId": "gemini-4-neon-high",
                                "availableModels": [
                                    { "modelId": "gemini-4-neon-high", "name": "Gemini Neon (High)" }
                                ]
                            }
                        }),
                        _ => json!({}),
                    };
                    write_json_line(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "id": msg["id"], "result": resp }),
                    );
                }
            }))
        });
        let (mgr, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/nonexistent/fake-agy-for-probe")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: true,
            agent_type: AgentType::Antigravity,
            starter: starter.clone(),
        });
        let (models, source, probed_sid) = mgr
            .discover_models_detailed(Some("/ws"))
            .expect("fallback probe should succeed");
        assert_eq!(source, ModelDiscoverySource::AcpSessionProbe);
        assert_eq!(probed_sid.as_deref(), Some("probe-sid-1"));
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "gemini-4-neon-high");
        assert!(
            rx.try_recv().is_err(),
            "probe must not emit SessionCreated or any AcpEvent"
        );
        assert!(lock_unpoisoned(&mgr.inner.state).loaded_sessions.is_empty());
        mgr.shutdown();
        starter.join_servers();
    }

    #[test]
    fn stop_idle_process_closes_idle_proc_and_respawns_on_next_turn() {
        let starter = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                while let Some(msg) = read_json_line(&mut reader) {
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    match msg.get("method").and_then(Value::as_str) {
                        Some("initialize") => {
                            write_json_line(
                                &mut writer,
                                &json!({ "jsonrpc": "2.0", "id": id, "result": { "protocolVersion": 1 } }),
                            );
                        }
                        Some("session/new") | Some("session/load") => {
                            write_json_line(
                                &mut writer,
                                &json!({ "jsonrpc": "2.0", "id": id, "result": { "sessionId": "s-reap" } }),
                            );
                        }
                        Some("session/prompt") => {
                            write_json_line(
                                &mut writer,
                                &json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn" } }),
                            );
                        }
                        _ => {}
                    }
                }
            }))
        });
        let (mgr, rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/opencode")),
            app_data_dir: "opencode".to_string(),
            disable_sandbox: true,
            agent_type: AgentType::OpenCode,
            starter: starter.clone(),
        });
        assert!(!mgr.is_process_idle());
        assert!(!mgr.stop_idle_process().expect("stop without proc"));

        mgr.send_prompt("s-reap".to_string(), "/ws".to_string(), "hi".to_string())
            .expect("turn 1");
        while let Ok(ev) = rx.recv_timeout(Duration::from_secs(2)) {
            if matches!(ev, AcpEvent::TurnCompleted { .. }) {
                break;
            }
        }
        assert_eq!(starter.start_count(), 1);
        assert!(mgr.is_process_idle());
        assert!(mgr.stop_idle_process().expect("stop idle proc"));
        assert_eq!(mgr.process_pid(), None);
        assert!(!mgr.is_process_idle());
        assert_eq!(starter.shutdown_count(), 1);

        mgr.send_prompt(
            "s-reap".to_string(),
            "/ws".to_string(),
            "hi again".to_string(),
        )
        .expect("turn 2");
        while let Ok(ev) = rx.recv_timeout(Duration::from_secs(2)) {
            if matches!(ev, AcpEvent::TurnCompleted { .. }) {
                break;
            }
        }
        assert_eq!(starter.start_count(), 2);
        mgr.shutdown();
        starter.join_servers();
    }

    #[test]
    fn stop_idle_process_rejects_when_busy_and_reap_respects_timeout_and_guards() {
        let starter = ScriptedAcpStarter::new(|_| {
            Ok(Box::new(|_, mut reader, mut writer| {
                while let Some(msg) = read_json_line(&mut reader) {
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    if msg.get("method").and_then(Value::as_str) == Some("initialize") {
                        write_json_line(
                            &mut writer,
                            &json!({ "jsonrpc": "2.0", "id": id, "result": { "protocolVersion": 1 } }),
                        );
                    }
                }
            }))
        });
        let (mgr, _rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/opencode")),
            app_data_dir: "opencode".to_string(),
            disable_sandbox: true,
            agent_type: AgentType::OpenCode,
            starter: starter.clone(),
        });
        let proc = ensure_process(&mgr.inner, &AtomicBool::new(false)).expect("spawn proc");

        // Busy via active_turns.
        {
            let mut st = lock_unpoisoned(&mgr.inner.state);
            st.active_turns.insert(
                "s-busy".to_string(),
                ActiveTurn {
                    turn_id: 1,
                    cancel_flag: Arc::new(AtomicBool::new(false)),
                },
            );
        }
        assert!(!mgr.is_process_idle());
        assert!(mgr.stop_idle_process().is_err());
        assert!(!mgr.reap_idle_process(Duration::ZERO));

        // Clear active turn, verify closing_sessions blocks reap.
        {
            let mut st = lock_unpoisoned(&mgr.inner.state);
            st.active_turns.clear();
            st.closing_sessions.insert("s-closing".to_string());
        }
        assert!(!mgr.is_process_idle());
        assert!(!mgr.reap_idle_process(Duration::ZERO));

        // Clear closing_sessions, verify initializing_proc blocks reap.
        {
            let mut st = lock_unpoisoned(&mgr.inner.state);
            st.closing_sessions.clear();
            st.initializing_proc = Some(proc.clone());
        }
        assert!(!mgr.is_process_idle());
        assert!(!mgr.reap_idle_process(Duration::ZERO));

        // Now idle, but not past timeout.
        {
            let mut st = lock_unpoisoned(&mgr.inner.state);
            st.initializing_proc = None;
            st.last_activity_at = Some(Instant::now());
        }
        assert!(mgr.is_process_idle());
        assert!(!mgr.reap_idle_process(Duration::from_secs(60)));

        // Reap succeeds when idle past timeout.
        {
            let mut st = lock_unpoisoned(&mgr.inner.state);
            st.last_activity_at = Some(Instant::now() - Duration::from_secs(120));
        }
        assert!(mgr.reap_idle_process(Duration::from_secs(60)));
        assert!(!mgr.reap_idle_process(Duration::ZERO));
        assert_eq!(starter.shutdown_count(), 1);
        mgr.shutdown();
        starter.join_servers();
    }
}
