//! Session/turn coordinator for a shared lazy `codex app-server --stdio` process.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::client::{
    CODEX_AUTH_REQUIRED_MESSAGE, CODEX_INCOMPATIBLE_PROTOCOL_MESSAGE, CODEX_SESSION_PREFIX,
    CodexClient, CodexConfig, CodexExitHandler, CodexIncoming, CodexIncomingHandler,
};
use super::convert::{
    ApprovalKind, build_approval_response, build_turn_input, map_update_notification,
    parse_approval_request, parse_token_usage_notification, parse_turn_completed,
    thread_id_from_params,
};
use crate::acp::{
    AcpEvent, AgentModelInfo, PendingPermissionInfo, SendPromptOptions, StartSessionOptions,
};
use crate::attachments::ResolvedPromptAttachment;
use crate::auto_approve::{
    AutoApproveConfig, AutoApproveManager, AutoApproveVerdict, evaluate_auto_approve,
};
use crate::coding_agents::ModelDiscoverySource;
use crate::model_catalog::{
    DEFAULT_MODEL_DISCOVERY_TIMEOUT, default_codex_models_cache_path,
    parse_codex_models_list_response, read_cached_codex_models,
};
use crate::models::{AgentType, CoreError};
use crate::questions::{AskQuestionAnswer, AskQuestionItem};

const CODEX_INIT_TIMEOUT: Duration = Duration::from_secs(20);
const CODEX_RPC_TIMEOUT: Duration = Duration::from_secs(30);

struct ActiveTurn {
    thread_id: String,
    turn_id: Option<String>,
    cancel_flag: Arc<AtomicBool>,
}

struct PendingPermission {
    client: Arc<CodexClient>,
    req_id: Value,
    info: PendingPermissionInfo,
    kind: ApprovalKind,
    questions: Vec<AskQuestionItem>,
    raw_permissions: Value,
}

#[derive(Default)]
struct ManagerState {
    closed: bool,
    proc: Option<Arc<CodexClient>>,
    loaded_threads: HashSet<String>,
    active_turns: HashMap<String, ActiveTurn>,
    startup_cancels: HashMap<u64, Arc<AtomicBool>>,
    pending_permissions: HashMap<String, PendingPermission>,
    cached_models: Vec<AgentModelInfo>,
    session_projects: HashMap<String, String>,
    last_activity_at: Option<Instant>,
    worker_handles: Vec<JoinHandle<()>>,
}

fn is_state_idle(state: &ManagerState) -> bool {
    state.proc.is_some() && state.active_turns.is_empty() && state.pending_permissions.is_empty()
}

fn take_proc_for_idle_stop(state: &mut ManagerState) -> Option<Arc<CodexClient>> {
    state.loaded_threads.clear();
    state.session_projects.clear();
    state.last_activity_at = None;
    state.proc.take()
}

struct ManagerInner {
    cfg: CodexConfig,
    auto_approve: Option<Arc<AutoApproveManager>>,
    subscribers: Mutex<Vec<mpsc::Sender<AcpEvent>>>,
    init_mu: Mutex<()>,
    shutting_down: AtomicBool,
    next_seq: AtomicU64,
    state: Mutex<ManagerState>,
}

impl ManagerInner {
    fn emit_event(&self, event: AcpEvent) {
        let mut subs = lock_unpoisoned(&self.subscribers);
        subs.retain(|tx| tx.send(event.clone()).is_ok());
    }

    /// Ensures a live, initialized `codex app-server` process.
    fn ensure_process(
        self: &Arc<Self>,
        cancel_flag: Option<&AtomicBool>,
    ) -> Result<Arc<CodexClient>, CoreError> {
        let _init_guard = lock_unpoisoned(&self.init_mu);
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(CoreError::Acp("codex manager closed".to_string()));
        }
        if cancel_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
            return Err(CoreError::Acp("codex startup cancelled".to_string()));
        }
        {
            let state = lock_unpoisoned(&self.state);
            if state.closed {
                return Err(CoreError::Acp("codex manager closed".to_string()));
            }
            if let Some(proc) = &state.proc
                && !proc.is_closed()
            {
                return Ok(Arc::clone(proc));
            }
        }
        {
            let mut state = lock_unpoisoned(&self.state);
            state.proc = None;
            state.last_activity_at = None;
            state.loaded_threads.clear();
        }

        let client = Arc::new(CodexClient::spawn(&self.cfg)?);
        let weak_inner: Weak<ManagerInner> = Arc::downgrade(self);
        let weak_client = Arc::downgrade(&client);
        let incoming: CodexIncomingHandler = Arc::new(move |incoming| {
            let Some(inner) = weak_inner.upgrade() else {
                return;
            };
            let Some(client) = weak_client.upgrade() else {
                return;
            };
            inner.handle_incoming(&client, incoming);
        });
        client.set_incoming_handler(incoming);
        let weak_inner: Weak<ManagerInner> = Arc::downgrade(self);
        let weak_client = Arc::downgrade(&client);
        let exit: CodexExitHandler = Arc::new(move || {
            let Some(inner) = weak_inner.upgrade() else {
                return;
            };
            let Some(client) = weak_client.upgrade() else {
                return;
            };
            inner.handle_exit(&client);
        });
        client.set_exit_handler(exit);

        let init = client.call(
            "initialize",
            json!({
                "clientInfo": {
                    "name": "agent-desk",
                    "title": "Agent Desk",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "capabilities": { "experimentalApi": true },
            }),
            CODEX_INIT_TIMEOUT,
        );
        if let Err(err) = init {
            client.close();
            return Err(CoreError::Acp(map_codex_init_error(&err.to_string())));
        }
        if let Err(err) = client.notify("initialized", json!({})) {
            client.close();
            return Err(err);
        }
        {
            let mut state = lock_unpoisoned(&self.state);
            if state.closed || self.shutting_down.load(Ordering::Acquire) {
                drop(state);
                client.close();
                return Err(CoreError::Acp("codex manager closed".to_string()));
            }
            state.proc = Some(Arc::clone(&client));
            state.last_activity_at = Some(Instant::now());
        }
        Ok(client)
    }

    fn handle_incoming(self: &Arc<Self>, client: &Arc<CodexClient>, incoming: CodexIncoming) {
        match incoming {
            CodexIncoming::Notification { method, params } => {
                if method == "turn/completed" {
                    self.handle_turn_completed(&params);
                    return;
                }
                let Some(thread_id) = thread_id_from_params(&params) else {
                    return;
                };
                let session_id = format!("{CODEX_SESSION_PREFIX}{thread_id}");
                if method == "thread/tokenUsage/updated" {
                    if let Some(mut usage) = parse_token_usage_notification(&params, "") {
                        usage.updated_at_ms = Some(now_ms());
                        self.emit_event(AcpEvent::ContextUsageUpdated { session_id, usage });
                    }
                    return;
                }
                if let Some(event) = map_update_notification(&session_id, &method, &params) {
                    self.emit_event(event);
                }
            }
            CodexIncoming::ServerRequest { id, method, params } => {
                self.handle_server_request(client, id, method, params);
            }
        }
    }

    fn handle_server_request(
        self: &Arc<Self>,
        client: &Arc<CodexClient>,
        id: Value,
        method: String,
        params: Value,
    ) {
        let Some(thread_id) = thread_id_from_params(&params) else {
            let _ = client.respond_error(id, -32602, "missing threadId");
            return;
        };
        let session_id = format!("{CODEX_SESSION_PREFIX}{thread_id}");
        let perm_id = format!(
            "perm-codex-{}",
            self.next_seq.fetch_add(1, Ordering::Relaxed)
        );
        let Some(parsed) =
            parse_approval_request(&method, &params, &perm_id, &session_id, now_ms())
        else {
            let _ = client.respond_error(
                id,
                -32601,
                &format!("unhandled server request method: {method}"),
            );
            return;
        };

        if let Some(auto) = &self.auto_approve {
            let cfg = auto.effective_config();
            let project = lock_unpoisoned(&self.state)
                .session_projects
                .get(&session_id)
                .cloned();
            match evaluate_auto_approve(
                &cfg,
                &session_id,
                project.as_deref(),
                &parsed.info.tool_name,
                &parsed.info.questions,
            ) {
                AutoApproveVerdict::ApproveTool => {
                    let resp = build_approval_response(
                        &parsed.kind,
                        &parsed.raw_permissions,
                        &parsed.info.questions,
                        true,
                        None,
                    );
                    let _ = client.respond_result(id, resp);
                    return;
                }
                AutoApproveVerdict::ApproveAskQuestions(answers) => {
                    let resp = build_approval_response(
                        &parsed.kind,
                        &parsed.raw_permissions,
                        &parsed.info.questions,
                        true,
                        Some(&answers),
                    );
                    let _ = client.respond_result(id, resp);
                    return;
                }
                AutoApproveVerdict::Manual => {}
            }
        }

        {
            let mut state = lock_unpoisoned(&self.state);
            if state.closed || self.shutting_down.load(Ordering::Acquire) {
                drop(state);
                let _ = client.respond_error(id, -32000, "manager closed");
                return;
            }
            state.pending_permissions.insert(
                perm_id.clone(),
                PendingPermission {
                    client: Arc::clone(client),
                    req_id: id,
                    info: parsed.info.clone(),
                    kind: parsed.kind,
                    questions: parsed.info.questions.clone(),
                    raw_permissions: parsed.raw_permissions,
                },
            );
        }
        self.emit_event(AcpEvent::PermissionRequested(parsed.info));

        let timeout = self.cfg.decision_timeout;
        let weak = Arc::downgrade(self);
        let pid = perm_id.clone();
        let _ = thread::Builder::new()
            .name("codex-perm-timeout".to_string())
            .spawn(move || {
                thread::sleep(timeout);
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                let removed = lock_unpoisoned(&inner.state)
                    .pending_permissions
                    .remove(&pid);
                if let Some(perm) = removed {
                    let resp = build_approval_response(
                        &perm.kind,
                        &perm.raw_permissions,
                        &perm.questions,
                        false,
                        None,
                    );
                    if !perm.client.is_closed() {
                        let _ = perm.client.respond_result(perm.req_id.clone(), resp);
                    }
                    inner.emit_event(AcpEvent::PermissionResolved {
                        perm_id: pid,
                        session_id: perm.info.session_id.clone(),
                    });
                }
            });
    }

    fn handle_turn_completed(&self, params: &Value) {
        let Some(thread_id) = thread_id_from_params(params) else {
            return;
        };
        let session_id = format!("{CODEX_SESSION_PREFIX}{thread_id}");
        let (cancel_flag, info) = {
            let state = lock_unpoisoned(&self.state);
            let Some(turn) = state.active_turns.get(&session_id) else {
                return;
            };
            if let Some(expected) = &turn.turn_id {
                let actual = params
                    .get("turn")
                    .and_then(|t| t.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !actual.is_empty() && actual != expected {
                    return;
                }
            }
            (
                turn.cancel_flag.load(Ordering::Acquire),
                parse_turn_completed(params),
            )
        };
        let cancelled = info.cancelled || cancel_flag;
        self.finish_turn(&session_id, cancelled, info.error);
    }

    fn handle_exit(&self, client: &Arc<CodexClient>) {
        let (turns, pending) = {
            let mut state = lock_unpoisoned(&self.state);
            let is_current = state
                .proc
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, client));
            if !is_current {
                return;
            }
            state.proc = None;
            state.last_activity_at = None;
            state.loaded_threads.clear();
            let turns: Vec<(String, bool)> = state
                .active_turns
                .drain()
                .map(|(sid, turn)| (sid, turn.cancel_flag.load(Ordering::Acquire)))
                .collect();
            let pending: Vec<(String, PendingPermission)> =
                state.pending_permissions.drain().collect();
            (turns, pending)
        };
        decline_pending_permissions(&self.subscribers, pending);
        let tail = client.stderr_tail();
        let error = if tail.trim().is_empty() {
            "codex app-server stopped".to_string()
        } else {
            format!("codex app-server stopped: {}", tail.trim())
        };
        for (session_id, cancelled) in turns {
            self.emit_event(AcpEvent::TurnCompleted {
                session_id,
                cancelled,
                error: if cancelled { None } else { Some(error.clone()) },
            });
        }
    }

    fn finish_turn(&self, session_id: &str, cancelled: bool, error: Option<String>) {
        let pending = {
            let mut state = lock_unpoisoned(&self.state);
            state.active_turns.remove(session_id);
            state.last_activity_at = Some(Instant::now());
            let ids: Vec<String> = state
                .pending_permissions
                .iter()
                .filter(|(_, p)| p.info.session_id == session_id)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| state.pending_permissions.remove(&id).map(|p| (id, p)))
                .collect::<Vec<_>>()
        };
        decline_pending_permissions(&self.subscribers, pending);
        self.emit_event(AcpEvent::TurnCompleted {
            session_id: session_id.to_string(),
            cancelled,
            error,
        });
    }

    fn sweep_auto_approve_pending(
        &self,
        cfg: &AutoApproveConfig,
        session_projects: &HashMap<String, String>,
    ) -> usize {
        if self.shutting_down.load(Ordering::Acquire) {
            return 0;
        }
        let selected: Vec<(String, Option<Vec<AskQuestionAnswer>>)> = {
            let state = lock_unpoisoned(&self.state);
            if state.closed || self.shutting_down.load(Ordering::Acquire) {
                return 0;
            }
            let mut out = Vec::new();
            for (id, perm) in &state.pending_permissions {
                let sid = perm.info.effective_session_id();
                let project = session_projects
                    .get(sid)
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        state
                            .session_projects
                            .get(sid)
                            .map(String::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    });
                match evaluate_auto_approve(
                    cfg,
                    sid,
                    project,
                    &perm.info.tool_name,
                    &perm.questions,
                ) {
                    AutoApproveVerdict::ApproveTool => out.push((id.clone(), None)),
                    AutoApproveVerdict::ApproveAskQuestions(answers) => {
                        out.push((id.clone(), Some(answers)))
                    }
                    AutoApproveVerdict::Manual => {}
                }
            }
            out
        };
        if selected.is_empty() {
            return 0;
        }
        let mut count = 0usize;
        for (perm_id, answers) in selected {
            let removed = lock_unpoisoned(&self.state)
                .pending_permissions
                .remove(&perm_id);
            let Some(perm) = removed else {
                continue;
            };
            let resp = build_approval_response(
                &perm.kind,
                &perm.raw_permissions,
                &perm.questions,
                true,
                answers.as_deref(),
            );
            if !perm.client.is_closed() {
                let _ = perm.client.respond_result(perm.req_id.clone(), resp);
            }
            self.emit_event(AcpEvent::PermissionResolved {
                perm_id,
                session_id: perm.info.session_id.clone(),
            });
            count += 1;
        }
        count
    }
}

fn decline_pending_permissions(
    subscribers: &Mutex<Vec<mpsc::Sender<AcpEvent>>>,
    pending: Vec<(String, PendingPermission)>,
) {
    for (perm_id, perm) in pending {
        let resp = build_approval_response(
            &perm.kind,
            &perm.raw_permissions,
            &perm.questions,
            false,
            None,
        );
        if !perm.client.is_closed() {
            let _ = perm.client.respond_result(perm.req_id.clone(), resp);
        }
        let mut subs = lock_unpoisoned(subscribers);
        subs.retain(|tx| {
            tx.send(AcpEvent::PermissionResolved {
                perm_id: perm_id.clone(),
                session_id: perm.info.session_id.clone(),
            })
            .is_ok()
        });
    }
}

fn map_codex_init_error(detail: &str) -> String {
    let lower = detail.to_ascii_lowercase();
    let is_auth = ["login", "auth", "401", "unauthorized"]
        .iter()
        .any(|p| lower.contains(p));
    if is_auth {
        CODEX_AUTH_REQUIRED_MESSAGE.to_string()
    } else {
        format!("{CODEX_INCOMPATIBLE_PROTOCOL_MESSAGE}: {detail}")
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn project_name_from_workspace(workspace: &str) -> String {
    Path::new(workspace.trim())
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("workspace")
        .to_string()
}

fn attachment_metadata(items: &[ResolvedPromptAttachment]) -> Vec<crate::models::PromptAttachment> {
    items.iter().map(|item| item.attachment.clone()).collect()
}

fn parse_thread_id(session_id: &str) -> Result<String, CoreError> {
    let thread_id = session_id
        .trim()
        .strip_prefix(CODEX_SESSION_PREFIX)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Acp("session id must start with codex-".to_string()))?;
    Ok(thread_id.to_string())
}

fn spawn_worker(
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

/// Session and turn coordinator for the Codex app-server process.
pub struct CodexManager {
    inner: Arc<ManagerInner>,
}

impl std::fmt::Debug for CodexManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodexManager")
            .field(
                "shutting_down",
                &self.inner.shutting_down.load(Ordering::Acquire),
            )
            .finish_non_exhaustive()
    }
}

impl CodexManager {
    /// Creates a manager and its async event receiver.
    pub fn new(cfg: CodexConfig) -> (Self, mpsc::Receiver<AcpEvent>) {
        Self::with_auto_approve(cfg, None)
    }

    /// Creates a manager optionally wired to a shared [`AutoApproveManager`].
    pub fn with_auto_approve(
        cfg: CodexConfig,
        auto_approve: Option<Arc<AutoApproveManager>>,
    ) -> (Self, mpsc::Receiver<AcpEvent>) {
        let (tx, rx) = mpsc::channel();
        let inner = Arc::new(ManagerInner {
            cfg,
            auto_approve,
            subscribers: Mutex::new(vec![tx]),
            init_mu: Mutex::new(()),
            shutting_down: AtomicBool::new(false),
            next_seq: AtomicU64::new(1),
            state: Mutex::new(ManagerState::default()),
        });
        (Self { inner }, rx)
    }

    /// Subscribes an additional receiver to the event stream.
    pub fn subscribe(&self) -> mpsc::Receiver<AcpEvent> {
        let mut subs = lock_unpoisoned(&self.inner.subscribers);
        let (tx, rx) = mpsc::channel();
        if !self.inner.shutting_down.load(Ordering::Acquire) {
            subs.push(tx);
        }
        rx
    }

    /// Returns the agent type (`Codex`).
    pub fn agent_type(&self) -> AgentType {
        AgentType::Codex
    }

    /// Returns whether `session_id` belongs to Codex (`codex-` prefix).
    pub fn owns_session(&self, session_id: &str) -> bool {
        session_id.trim().starts_with(CODEX_SESSION_PREFIX)
    }

    /// Returns whether `perm_id` is currently pending on this manager.
    pub fn owns_permission(&self, perm_id: &str) -> bool {
        let pid = perm_id.trim();
        if pid.is_empty() {
            return false;
        }
        lock_unpoisoned(&self.inner.state)
            .pending_permissions
            .contains_key(pid)
    }

    /// Validates and starts a new Codex thread + turn.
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
            return Err(CoreError::Acp("codex manager closed".to_string()));
        }
        let effective_prompt = options
            .dispatched_prompt
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(prompt.as_str());
        let input = build_turn_input(effective_prompt, &options.attachments)?;

        let startup_id = self.inner.next_seq.fetch_add(1, Ordering::Relaxed);
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let worker_inner = Arc::clone(&self.inner);
        let mut state = lock_unpoisoned(&self.inner.state);
        if state.closed || self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(CoreError::Acp("codex manager closed".to_string()));
        }
        state
            .startup_cancels
            .insert(startup_id, Arc::clone(&cancel_flag));
        let cancel_for_worker = Arc::clone(&cancel_flag);
        let spawn_res = spawn_worker(&mut state, "codex-start-session", move || {
            run_start_session_worker(
                worker_inner,
                startup_id,
                trimmed_ws,
                prompt,
                options,
                input,
                cancel_for_worker,
            );
        });
        if let Err(err) = spawn_res {
            state.startup_cancels.remove(&startup_id);
            return Err(err);
        }
        Ok(())
    }

    /// Sends a prompt to an existing Codex session.
    pub fn send_prompt(
        &self,
        session_id: String,
        workspace_path: String,
        prompt: String,
    ) -> Result<(), CoreError> {
        self.send_prompt_with_model(session_id, workspace_path, prompt, None)
    }

    /// Sends a prompt with an optional model override.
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

    /// Sends a prompt with full options.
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
            return Err(CoreError::Acp("codex manager closed".to_string()));
        }
        let thread_id = parse_thread_id(&sid)?;
        let effective_prompt = options
            .dispatched_prompt
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(prompt.as_str());
        let input = build_turn_input(effective_prompt, &options.attachments)?;
        let trimmed_ws = workspace_path.trim().to_string();

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let worker_inner = Arc::clone(&self.inner);
        let mut state = lock_unpoisoned(&self.inner.state);
        if state.closed || self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(CoreError::Acp("codex manager closed".to_string()));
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
                thread_id: thread_id.clone(),
                turn_id: None,
                cancel_flag: Arc::clone(&cancel_flag),
            },
        );
        state.last_activity_at = Some(Instant::now());
        self.inner.emit_event(AcpEvent::TurnStarted {
            session_id: sid.clone(),
            prompt: prompt.clone(),
            attachments: attachment_metadata(&options.attachments),
        });

        let sid_for_worker = sid.clone();
        let cancel_for_worker = Arc::clone(&cancel_flag);
        let spawn_res = spawn_worker(&mut state, "codex-send-prompt", move || {
            run_send_prompt_worker(
                worker_inner,
                sid_for_worker,
                thread_id,
                trimmed_ws,
                options,
                input,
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

    /// Cancels the active turn for `session_id`.
    pub fn cancel_session(&self, session_id: &str) -> Result<(), CoreError> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Err(CoreError::Acp("session_id must not be empty".to_string()));
        }
        let (immediate, interrupt, pending) = {
            let mut state = lock_unpoisoned(&self.inner.state);
            if state.closed || self.inner.shutting_down.load(Ordering::Acquire) {
                return Err(CoreError::Acp("codex manager closed".to_string()));
            }
            let mut immediate = false;
            let mut interrupt = None;
            if let Some(turn) = state.active_turns.get(sid) {
                turn.cancel_flag.store(true, Ordering::Release);
                if let Some(turn_id) = &turn.turn_id {
                    interrupt = Some((turn.thread_id.clone(), turn_id.clone()));
                } else {
                    immediate = true;
                }
            }
            if immediate {
                state.active_turns.remove(sid);
            }
            let ids: Vec<String> = state
                .pending_permissions
                .iter()
                .filter(|(_, p)| p.info.session_id == sid)
                .map(|(id, _)| id.clone())
                .collect();
            let pending: Vec<(String, PendingPermission)> = ids
                .into_iter()
                .filter_map(|id| state.pending_permissions.remove(&id).map(|p| (id, p)))
                .collect();
            (immediate, interrupt, pending)
        };
        decline_pending_permissions(&self.inner.subscribers, pending);
        if immediate {
            self.inner.emit_event(AcpEvent::TurnCompleted {
                session_id: sid.to_string(),
                cancelled: true,
                error: None,
            });
            return Ok(());
        }
        if let Some((thread_id, turn_id)) = interrupt {
            let client = lock_unpoisoned(&self.inner.state).proc.clone();
            if let Some(client) = client
                && !client.is_closed()
            {
                let _ = client.notify(
                    "turn/interrupt",
                    json!({ "threadId": thread_id, "turnId": turn_id }),
                );
            }
        }
        Ok(())
    }

    /// Forgets a loaded thread so the next turn resumes it.
    pub fn invalidate_idle_session(&self, session_id: &str) -> Result<(), CoreError> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Err(CoreError::Acp("session_id must not be empty".to_string()));
        }
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(CoreError::Acp("codex manager closed".to_string()));
        }
        let thread_id = parse_thread_id(sid)?;
        let mut state = lock_unpoisoned(&self.inner.state);
        if state.active_turns.contains_key(sid) {
            return Err(CoreError::Acp(format!(
                "session `{sid}` already has an active turn"
            )));
        }
        if state
            .pending_permissions
            .values()
            .any(|p| p.info.session_id == sid)
        {
            return Err(CoreError::Acp(format!(
                "session `{sid}` has pending permissions"
            )));
        }
        state.loaded_threads.remove(&thread_id);
        Ok(())
    }

    /// Resolves a pending Codex permission.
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
                return Err(CoreError::Acp("codex manager closed".to_string()));
            }
            state.pending_permissions.remove(pid).ok_or_else(|| {
                CoreError::Acp(format!(
                    "codex permission `{pid}` not found or already resolved"
                ))
            })?
        };
        let resp = build_approval_response(
            &perm.kind,
            &perm.raw_permissions,
            &perm.questions,
            allow,
            None,
        );
        let write_res = if perm.client.is_closed() {
            Err(CoreError::Acp("codex app-server stopped".to_string()))
        } else {
            perm.client.respond_result(perm.req_id.clone(), resp)
        };
        self.inner.emit_event(AcpEvent::PermissionResolved {
            perm_id: pid.to_string(),
            session_id: perm.info.session_id.clone(),
        });
        write_res
    }

    /// Returns the resolved CLI binary path for Codex, if configured.
    pub fn binary_path(&self) -> Option<&Path> {
        self.inner.cfg.binary_path.as_deref()
    }

    /// Returns a copy of the latest discovered model catalog cached by this manager.
    pub fn cached_models(&self) -> Vec<AgentModelInfo> {
        lock_unpoisoned(&self.inner.state).cached_models.clone()
    }

    /// Queries live Codex models via `model/list`, falling back to `~/.codex/models_cache.json`.
    pub fn discover_models(&self) -> Result<Vec<AgentModelInfo>, CoreError> {
        self.discover_models_detailed().map(|(models, _)| models)
    }

    /// Queries live Codex models and reports the [`ModelDiscoverySource`].
    pub fn discover_models_detailed(
        &self,
    ) -> Result<(Vec<AgentModelInfo>, ModelDiscoverySource), CoreError> {
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(CoreError::Acp("codex manager closed".to_string()));
        }
        let mut live_err: Option<CoreError> = None;
        if self.inner.cfg.binary_path.is_some() {
            match self.inner.ensure_process(None) {
                Ok(client) => match client.call(
                    "model/list",
                    json!({ "limit": 100 }),
                    DEFAULT_MODEL_DISCOVERY_TIMEOUT,
                ) {
                    Ok(resp) => {
                        let models = parse_codex_models_list_response(&resp);
                        if !models.is_empty() {
                            lock_unpoisoned(&self.inner.state).cached_models = models.clone();
                            return Ok((models, ModelDiscoverySource::Rpc));
                        }
                    }
                    Err(err) => live_err = Some(err),
                },
                Err(err) => live_err = Some(err),
            }
        }
        if let Some(cache_path) =
            default_codex_models_cache_path(self.inner.cfg.home_dir.as_deref())
        {
            let cached_file = read_cached_codex_models(&cache_path);
            if !cached_file.is_empty() {
                lock_unpoisoned(&self.inner.state).cached_models = cached_file.clone();
                return Ok((cached_file, ModelDiscoverySource::CacheFile));
            }
        }
        if let Some(err) = live_err {
            return Err(err);
        }
        if self.inner.cfg.binary_path.is_none() {
            return Err(CoreError::Acp("CLI binary not found".to_string()));
        }
        Err(CoreError::Acp(
            "Codex model/list and models_cache.json returned no models".to_string(),
        ))
    }

    /// Sweeps pending Codex permissions and auto-approves eligible ones.
    pub fn sweep_auto_approve_pending(
        &self,
        cfg: &AutoApproveConfig,
        session_projects: &HashMap<String, String>,
    ) -> usize {
        self.inner.sweep_auto_approve_pending(cfg, session_projects)
    }

    /// Returns the OS PID of the currently running Codex subprocess, if any.
    pub fn process_pid(&self) -> Option<u32> {
        lock_unpoisoned(&self.inner.state)
            .proc
            .as_ref()
            .and_then(|c| c.pid())
    }

    /// Returns whether a Codex subprocess is running and completely idle.
    pub fn is_process_idle(&self) -> bool {
        let state = lock_unpoisoned(&self.inner.state);
        !state.closed && !self.inner.shutting_down.load(Ordering::Acquire) && is_state_idle(&state)
    }

    /// Closes the Codex subprocess if idle without closing the manager,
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
                return Err(CoreError::Acp("codex subprocess is busy".to_string()));
            }
            take_proc_for_idle_stop(&mut state)
        };
        if let Some(proc) = proc {
            proc.close();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Closes the Codex subprocess if it has been continuously idle for at least `max_idle`.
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
            take_proc_for_idle_stop(&mut state)
        };
        if let Some(proc) = proc {
            proc.close();
            true
        } else {
            false
        }
    }

    /// Shuts down the manager, subprocess, and workers.
    pub fn shutdown(&self) {
        if self.inner.shutting_down.swap(true, Ordering::AcqRel) {
            return;
        }
        let (proc, pending, workers) = {
            let mut state = lock_unpoisoned(&self.inner.state);
            state.closed = true;
            for flag in state.startup_cancels.values() {
                flag.store(true, Ordering::Release);
            }
            for turn in state.active_turns.values() {
                turn.cancel_flag.store(true, Ordering::Release);
            }
            state.startup_cancels.clear();
            state.loaded_threads.clear();
            state.active_turns.clear();
            let proc = state.proc.take();
            let pending: Vec<(String, PendingPermission)> =
                state.pending_permissions.drain().collect();
            let workers = std::mem::take(&mut state.worker_handles);
            (proc, pending, workers)
        };
        decline_pending_permissions(&self.inner.subscribers, pending);
        if let Some(proc) = proc {
            proc.close();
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

impl Drop for CodexManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_start_session_worker(
    inner: Arc<ManagerInner>,
    startup_id: u64,
    workspace_path: String,
    prompt: String,
    mut options: StartSessionOptions,
    input: Vec<Value>,
    cancel_flag: Arc<AtomicBool>,
) {
    let created = create_thread(
        &inner,
        &workspace_path,
        options.model.as_deref(),
        &cancel_flag,
    );
    {
        let mut state = lock_unpoisoned(&inner.state);
        state.startup_cancels.remove(&startup_id);
    }
    let (session_id, thread_id, active_model) = match created {
        Ok(tuple) => tuple,
        Err(err) => {
            let err_msg = if cancel_flag.load(Ordering::Acquire) {
                "codex startup cancelled".to_string()
            } else {
                err.to_string()
            };
            if let Some(cb) = options.on_create_failed.take() {
                cb(err_msg.clone());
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

    let project_name = project_name_from_workspace(&workspace_path);
    {
        let mut state = lock_unpoisoned(&inner.state);
        state.loaded_threads.insert(thread_id.clone());
        state
            .session_projects
            .insert(session_id.clone(), project_name.clone());
        state.active_turns.insert(
            session_id.clone(),
            ActiveTurn {
                thread_id: thread_id.clone(),
                turn_id: None,
                cancel_flag: Arc::clone(&cancel_flag),
            },
        );
    }
    if let Some(cb) = options.on_created.take() {
        cb(&session_id);
    }
    inner.emit_event(AcpEvent::SessionCreated {
        session_id: session_id.clone(),
        workspace_path,
        project_name,
        prompt,
        attachments: attachment_metadata(&options.attachments),
    });
    if let Some(model_id) = active_model {
        inner.emit_event(AcpEvent::ModelsDiscovered {
            agent_type: Some(AgentType::Codex),
            session_id: Some(session_id.clone()),
            models: Vec::new(),
            current_model_id: Some(model_id),
        });
    }

    if cancel_flag.load(Ordering::Acquire) {
        inner.finish_turn(&session_id, true, None);
        return;
    }
    if let Err(err) = start_turn(
        &inner,
        &session_id,
        &thread_id,
        options.model.as_deref(),
        &input,
        &cancel_flag,
    ) {
        let (cancelled, error) = if cancel_flag.load(Ordering::Acquire) {
            (true, None)
        } else {
            (false, Some(err.to_string()))
        };
        inner.finish_turn(&session_id, cancelled, error);
    }
}

fn create_thread(
    inner: &Arc<ManagerInner>,
    workspace_path: &str,
    model: Option<&str>,
    cancel_flag: &Arc<AtomicBool>,
) -> Result<(String, String, Option<String>), CoreError> {
    let client = inner.ensure_process(Some(cancel_flag))?;
    let mut params = json!({
        "cwd": workspace_path,
        "sandbox": "workspace-write",
        "approvalPolicy": "on-request",
    });
    let explicit_model = model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string);
    if let Some(model) = &explicit_model
        && let Some(obj) = params.as_object_mut()
    {
        obj.insert("model".to_string(), json!(model));
    }
    let response =
        client.call_with_cancel("thread/start", params, cancel_flag, CODEX_RPC_TIMEOUT)?;
    let thread_id = response
        .get("thread")
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Acp("codex thread/start returned no thread id".to_string()))?
        .to_string();
    let active_model = response
        .get("thread")
        .and_then(|t| t.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(explicit_model);
    let session_id = format!("{CODEX_SESSION_PREFIX}{thread_id}");
    Ok((session_id, thread_id, active_model))
}

fn start_turn(
    inner: &Arc<ManagerInner>,
    session_id: &str,
    thread_id: &str,
    model: Option<&str>,
    input: &[Value],
    cancel_flag: &Arc<AtomicBool>,
) -> Result<(), CoreError> {
    let client = lock_unpoisoned(&inner.state)
        .proc
        .clone()
        .ok_or_else(|| CoreError::Acp("codex manager closed".to_string()))?;
    let mut params = json!({
        "threadId": thread_id,
        "input": input,
    });
    if let Some(model) = model.map(str::trim).filter(|m| !m.is_empty())
        && let Some(obj) = params.as_object_mut()
    {
        obj.insert("model".to_string(), json!(model));
    }
    let response = client.call_with_cancel("turn/start", params, cancel_flag, CODEX_RPC_TIMEOUT)?;
    let turn_id = response
        .get("turn")
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let active = {
        let mut state = lock_unpoisoned(&inner.state);
        match state.active_turns.get_mut(session_id) {
            Some(turn) => {
                turn.turn_id = turn_id.clone();
                true
            }
            None => false,
        }
    };
    if !active && let Some(turn_id) = turn_id {
        let _ = client.notify(
            "turn/interrupt",
            json!({ "threadId": thread_id, "turnId": turn_id }),
        );
    }
    Ok(())
}

fn run_send_prompt_worker(
    inner: Arc<ManagerInner>,
    session_id: String,
    thread_id: String,
    workspace_path: String,
    options: SendPromptOptions,
    input: Vec<Value>,
    cancel_flag: Arc<AtomicBool>,
) {
    let result = send_prompt_inner(
        &inner,
        &thread_id,
        &workspace_path,
        &options,
        &input,
        &cancel_flag,
    );
    if let Err(err) = result {
        let (cancelled, error) = if cancel_flag.load(Ordering::Acquire) {
            (true, None)
        } else {
            (false, Some(err.to_string()))
        };
        inner.finish_turn(&session_id, cancelled, error);
    }
}

fn send_prompt_inner(
    inner: &Arc<ManagerInner>,
    thread_id: &str,
    workspace_path: &str,
    options: &SendPromptOptions,
    input: &[Value],
    cancel_flag: &Arc<AtomicBool>,
) -> Result<(), CoreError> {
    let client = inner.ensure_process(Some(cancel_flag))?;
    let loaded = lock_unpoisoned(&inner.state)
        .loaded_threads
        .contains(thread_id);
    let explicit_model = options
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string);
    let mut active_model: Option<String> = explicit_model.clone();
    if !loaded {
        let mut params = json!({
            "threadId": thread_id,
            "sandbox": "workspace-write",
            "approvalPolicy": "on-request",
        });
        if let Some(obj) = params.as_object_mut() {
            if !workspace_path.is_empty() {
                obj.insert("cwd".to_string(), json!(workspace_path));
            }
            if let Some(model) = &explicit_model {
                obj.insert("model".to_string(), json!(model));
            }
        }
        let resp =
            client.call_with_cancel("thread/resume", params, cancel_flag, CODEX_RPC_TIMEOUT)?;
        active_model = resp
            .get("thread")
            .and_then(|t| t.get("model"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(explicit_model);
        lock_unpoisoned(&inner.state)
            .loaded_threads
            .insert(thread_id.to_string());
    }
    let session_id = format!("{CODEX_SESSION_PREFIX}{thread_id}");
    if let Some(model_id) = active_model {
        inner.emit_event(AcpEvent::ModelsDiscovered {
            agent_type: Some(AgentType::Codex),
            session_id: Some(session_id.clone()),
            models: Vec::new(),
            current_model_id: Some(model_id),
        });
    }
    start_turn(
        inner,
        &session_id,
        thread_id,
        options.model.as_deref(),
        input,
        cancel_flag,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::{AcpStarter, AcpTransport, AcpUpdateKind};
    use crate::auto_approve::AutoApproveManager;
    use crate::codex::CODEX_MISSING_BINARY_MESSAGE;
    use std::collections::VecDeque;
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::path::{Path, PathBuf};
    use std::sync::Condvar;
    use std::time::Instant;

    // Minimal in-memory pipe + scripted starter for a fake codex app-server.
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
            let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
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
            let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
            while state.buf.is_empty() && !state.closed {
                state = cvar.wait(state).unwrap_or_else(|p| p.into_inner());
            }
            if state.buf.is_empty() {
                return Ok(0);
            }
            let count = out.len().min(state.buf.len());
            for byte in out.iter_mut().take(count) {
                *byte = state.buf.pop_front().expect("non-empty");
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
            let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
            if state.closed {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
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
            let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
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
        let mut raw = serde_json::to_vec(val).expect("json");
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
    type CallsLog = Arc<Mutex<Vec<(String, Value)>>>;

    struct ScriptedCodexStarter {
        starts: AtomicU64,
        calls: CallsLog,
        handler: Arc<dyn Fn(usize, CallsLog) -> Result<ServerHandler, CoreError> + Send + Sync>,
    }

    impl ScriptedCodexStarter {
        fn new(
            handler: impl Fn(usize, CallsLog) -> Result<ServerHandler, CoreError>
            + Send
            + Sync
            + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                starts: AtomicU64::new(0),
                calls: Arc::new(Mutex::new(Vec::new())),
                handler: Arc::new(handler),
            })
        }

        fn start_count(&self) -> u64 {
            self.starts.load(Ordering::Acquire)
        }

        fn calls(&self) -> Vec<(String, Value)> {
            self.calls.lock().unwrap_or_else(|p| p.into_inner()).clone()
        }
    }

    impl AcpStarter for ScriptedCodexStarter {
        fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
            let idx = self.starts.fetch_add(1, Ordering::AcqRel) as usize;
            let server_fn = (self.handler)(idx, Arc::clone(&self.calls))?;
            let (stdin_r, stdin_w, stdin_ctrl) = mem_pipe();
            let (stdout_r, stdout_w, stdout_ctrl) = mem_pipe();
            thread::spawn(move || {
                server_fn(idx, BufReader::new(stdin_r), stdout_w);
            });
            Ok(AcpTransport {
                stdin: Box::new(stdin_w),
                stdout: Box::new(stdout_r),
                stderr: None,
                pid: None,
                shutdown: Box::new(move || {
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
                panic!("timed out; collected: {collected:?}");
            }
            match rx.recv_timeout(remaining) {
                Ok(ev) => {
                    let done = pred(&ev);
                    collected.push(ev);
                    if done {
                        return collected;
                    }
                }
                Err(err) => panic!("channel error ({err:?}); collected: {collected:?}"),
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
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "agent_desk_codex_mgr_{label}_{}_{unique}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("temp dir");
            Self { path }
        }
        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn cfg_with(starter: Arc<ScriptedCodexStarter>) -> CodexConfig {
        CodexConfig {
            binary_path: Some(PathBuf::from("fake-codex")),
            home_dir: None,
            starter,
            decision_timeout: Duration::from_secs(5),
        }
    }

    fn cfg_with_timeout(starter: Arc<ScriptedCodexStarter>, timeout: Duration) -> CodexConfig {
        CodexConfig {
            binary_path: Some(PathBuf::from("fake-codex")),
            home_dir: None,
            starter,
            decision_timeout: timeout,
        }
    }

    /// Replies to standard handshake/thread/turn methods. Returns true if handled.
    fn standard_reply(method: &str, id: &Value, thread_id: &str, writer: &mut impl Write) -> bool {
        match method {
            "initialize" => {
                write_json_line(
                    writer,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": { "userAgent": "fake" } }),
                );
                true
            }
            "thread/start" | "thread/resume" => {
                write_json_line(
                    writer,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": { "thread": { "id": thread_id } } }),
                );
                true
            }
            "turn/start" => {
                write_json_line(
                    writer,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": { "turn": { "id": "turn-1" } } }),
                );
                true
            }
            _ => false,
        }
    }

    fn record(calls: &CallsLog, method: &str, params: &Value) {
        calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((method.to_string(), params.clone()));
    }

    fn method_count(calls: &[(String, Value)], method: &str) -> usize {
        calls.iter().filter(|(m, _)| m == method).count()
    }

    fn wait_for_call(starter: &ScriptedCodexStarter, method: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some((_, params)) = starter.calls().into_iter().find(|(m, _)| m == method) {
                return params;
            }
            if Instant::now() > deadline {
                panic!("timed out waiting for call {method}");
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn start_session_emits_created_streams_updates_and_completes() {
        let temp = TempDir::new("start-flow");
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let starter = ScriptedCodexStarter::new(|_idx, calls| {
            Ok(Box::new(move |_idx, reader, mut writer| {
                let mut reader = reader;
                while let Some(msg) = read_json_line(&mut reader) {
                    let Some(method) = msg.get("method").and_then(Value::as_str) else {
                        continue;
                    };
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    record(&calls, method, &params);
                    if method == "initialized" {
                        continue;
                    }
                    if standard_reply(method, &id, "th-1", &mut writer) && method == "turn/start" {
                        write_json_line(
                            &mut writer,
                            &json!({ "jsonrpc": "2.0", "method": "item/agentMessage/delta",
                                "params": { "threadId": "th-1", "delta": "Xin " } }),
                        );
                        write_json_line(
                            &mut writer,
                            &json!({ "jsonrpc": "2.0", "method": "item/agentMessage/delta",
                                "params": { "threadId": "th-1", "delta": "chào" } }),
                        );
                        write_json_line(
                            &mut writer,
                            &json!({ "jsonrpc": "2.0", "method": "turn/completed",
                                "params": { "threadId": "th-1",
                                    "turn": { "id": "turn-1", "status": "completed" } } }),
                        );
                    }
                }
            }))
        });
        let started = Arc::new(AtomicBool::new(false));
        let started_cb = Arc::clone(&started);
        let (mgr, rx) = CodexManager::new(cfg_with(starter.clone()));
        mgr.start_session_with_options(
            ws.display().to_string(),
            "hello codex".to_string(),
            StartSessionOptions {
                on_created: Some(Box::new(move |sid| {
                    assert_eq!(sid, "codex-th-1");
                    started_cb.store(true, Ordering::Release);
                })),
                ..Default::default()
            },
        )
        .expect("dispatch start");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(started.load(Ordering::Acquire));
        assert!(
            matches!(
                &events[0],
                AcpEvent::SessionCreated { session_id, workspace_path, project_name, prompt, .. }
                if session_id == "codex-th-1"
                    && workspace_path == &ws.display().to_string()
                    && project_name == "proj"
                    && prompt == "hello codex"
            ),
            "first event: {:?}",
            events[0]
        );
        assert!(events.contains(&AcpEvent::Update {
            session_id: "codex-th-1".to_string(),
            kind: AcpUpdateKind::AgentMessageChunk,
            text: "Xin ".to_string(),
            tool: None,
        }));
        assert!(events.contains(&AcpEvent::Update {
            session_id: "codex-th-1".to_string(),
            kind: AcpUpdateKind::AgentMessageChunk,
            text: "chào".to_string(),
            tool: None,
        }));
        assert_eq!(
            events.last(),
            Some(&AcpEvent::TurnCompleted {
                session_id: "codex-th-1".to_string(),
                cancelled: false,
                error: None,
            })
        );
        let calls = starter.calls();
        let thread_start = calls
            .iter()
            .find(|(m, _)| m == "thread/start")
            .map(|(_, p)| p.clone())
            .expect("thread/start called");
        assert_eq!(thread_start["sandbox"], "workspace-write");
        assert_eq!(thread_start["approvalPolicy"], "on-request");
        assert_eq!(thread_start["cwd"], ws.display().to_string());
        mgr.shutdown();
    }

    #[test]
    fn send_prompt_resumes_thread_when_not_loaded() {
        let temp = TempDir::new("resume");
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let starter = ScriptedCodexStarter::new(|_idx, calls| {
            Ok(Box::new(move |_idx, reader, mut writer| {
                let mut reader = reader;
                while let Some(msg) = read_json_line(&mut reader) {
                    let Some(method) = msg.get("method").and_then(Value::as_str) else {
                        continue;
                    };
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    record(&calls, method, &params);
                    if method == "initialized" {
                        continue;
                    }
                    if standard_reply(method, &id, "th-9", &mut writer) && method == "turn/start" {
                        write_json_line(
                            &mut writer,
                            &json!({ "jsonrpc": "2.0", "method": "turn/completed",
                                "params": { "threadId": "th-9",
                                    "turn": { "id": "turn-1", "status": "completed" } } }),
                        );
                    }
                }
            }))
        });
        let (mgr, rx) = CodexManager::new(cfg_with(starter.clone()));
        mgr.send_prompt(
            "codex-th-9".to_string(),
            ws.display().to_string(),
            "hi".to_string(),
        )
        .expect("dispatch prompt");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(matches!(
            &events[0],
            AcpEvent::TurnStarted { session_id, .. } if session_id == "codex-th-9"
        ));
        let calls = starter.calls();
        assert_eq!(method_count(&calls, "thread/start"), 0);
        let resume = calls
            .iter()
            .find(|(m, _)| m == "thread/resume")
            .map(|(_, p)| p.clone())
            .expect("thread/resume called");
        assert_eq!(resume["threadId"], "th-9");
        assert_eq!(
            calls
                .iter()
                .find(|(m, _)| m == "turn/start")
                .map(|(_, p)| p["threadId"].clone()),
            Some(json!("th-9"))
        );

        // Second prompt on the loaded thread must not resume again.
        mgr.send_prompt(
            "codex-th-9".to_string(),
            ws.display().to_string(),
            "second".to_string(),
        )
        .expect("dispatch second prompt");
        let _ = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        let calls = starter.calls();
        assert_eq!(method_count(&calls, "thread/resume"), 1);
        assert_eq!(method_count(&calls, "turn/start"), 2);
        mgr.shutdown();
    }

    #[test]
    fn cancel_session_interrupts_turn_and_completes_cancelled_once() {
        let temp = TempDir::new("cancel");
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let starter = ScriptedCodexStarter::new(|_idx, calls| {
            Ok(Box::new(move |_idx, reader, mut writer| {
                let mut reader = reader;
                while let Some(msg) = read_json_line(&mut reader) {
                    let Some(method) = msg.get("method").and_then(Value::as_str) else {
                        continue;
                    };
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    record(&calls, method, &params);
                    if method == "initialized" {
                        continue;
                    }
                    if method == "turn/interrupt" {
                        for _ in 0..2 {
                            write_json_line(
                                &mut writer,
                                &json!({ "jsonrpc": "2.0", "method": "turn/completed",
                                    "params": { "threadId": "th-1",
                                        "turn": { "id": "turn-1", "status": "interrupted" } } }),
                            );
                        }
                        continue;
                    }
                    standard_reply(method, &id, "th-1", &mut writer);
                }
            }))
        });
        let (mgr, rx) = CodexManager::new(cfg_with(starter.clone()));
        mgr.start_session_with_options(
            ws.display().to_string(),
            "hello".to_string(),
            StartSessionOptions::default(),
        )
        .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreated { .. })
        });
        assert_eq!(events.len(), 1);
        wait_for_call(&starter, "turn/start");
        // Give the worker a moment to store the returned turn id.
        thread::sleep(Duration::from_millis(50));
        mgr.cancel_session("codex-th-1").expect("cancel");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(events.iter().any(|ev| matches!(
            ev,
            AcpEvent::TurnCompleted { session_id, cancelled: true, error: None }
            if session_id == "codex-th-1"
        )));
        // No duplicate TurnCompleted after a second interrupted notification.
        thread::sleep(Duration::from_millis(80));
        assert!(
            rx.try_recv().is_err(),
            "unexpected extra event after cancel completion"
        );
        let calls = starter.calls();
        assert_eq!(method_count(&calls, "turn/interrupt"), 1);
        let interrupt = calls
            .iter()
            .find(|(m, _)| m == "turn/interrupt")
            .map(|(_, p)| p.clone())
            .unwrap();
        assert_eq!(interrupt["threadId"], "th-1");
        assert_eq!(interrupt["turnId"], "turn-1");
        mgr.shutdown();
    }

    #[test]
    fn start_session_maps_missing_binary_auth_and_incompatible_errors() {
        let temp = TempDir::new("errors");
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_str = ws.display().to_string();

        // Missing binary: starter is never called.
        let missing_starter = ScriptedCodexStarter::new(|_idx, _calls| {
            Err(CoreError::Acp("should not start".to_string()))
        });
        let (mgr, rx) = CodexManager::new(CodexConfig {
            binary_path: None,
            home_dir: None,
            starter: missing_starter.clone(),
            decision_timeout: Duration::from_secs(5),
        });
        mgr.start_session_with_options(ws_str.clone(), "hi".into(), StartSessionOptions::default())
            .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        });
        match &events[0] {
            AcpEvent::SessionCreateFailed { error, .. } => {
                assert!(error.contains(CODEX_MISSING_BINARY_MESSAGE), "{error}");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(missing_starter.start_count(), 0);
        mgr.shutdown();

        // Auth error during initialize.
        let auth_starter = ScriptedCodexStarter::new(|_idx, calls| {
            Ok(Box::new(move |_idx, reader, mut writer| {
                let mut reader = reader;
                while let Some(msg) = read_json_line(&mut reader) {
                    let Some(method) = msg.get("method").and_then(Value::as_str) else {
                        continue;
                    };
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    record(&calls, method, &params);
                    if method == "initialize" {
                        write_json_line(
                            &mut writer,
                            &json!({ "jsonrpc": "2.0", "id": id,
                                "error": { "code": -32000, "message": "Not logged in. Run codex login" } }),
                        );
                    }
                }
            }))
        });
        let (mgr, rx) = CodexManager::new(cfg_with(auth_starter.clone()));
        mgr.start_session_with_options(ws_str.clone(), "hi".into(), StartSessionOptions::default())
            .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        });
        match &events[0] {
            AcpEvent::SessionCreateFailed { error, .. } => {
                assert_eq!(error, CODEX_AUTH_REQUIRED_MESSAGE);
            }
            other => panic!("unexpected {other:?}"),
        }
        mgr.shutdown();

        // Non-auth initialize error.
        let bad_starter = ScriptedCodexStarter::new(|_idx, calls| {
            Ok(Box::new(move |_idx, reader, mut writer| {
                let mut reader = reader;
                while let Some(msg) = read_json_line(&mut reader) {
                    let Some(method) = msg.get("method").and_then(Value::as_str) else {
                        continue;
                    };
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    record(&calls, method, &params);
                    if method == "initialize" {
                        write_json_line(
                            &mut writer,
                            &json!({ "jsonrpc": "2.0", "id": id,
                                "error": { "code": -32600, "message": "boom" } }),
                        );
                    }
                }
            }))
        });
        let (mgr, rx) = CodexManager::new(cfg_with(bad_starter));
        mgr.start_session_with_options(ws_str.clone(), "hi".into(), StartSessionOptions::default())
            .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        });
        match &events[0] {
            AcpEvent::SessionCreateFailed { error, .. } => {
                assert!(
                    error.contains(CODEX_INCOMPATIBLE_PROTOCOL_MESSAGE),
                    "{error}"
                );
                assert!(error.contains("boom"), "{error}");
            }
            other => panic!("unexpected {other:?}"),
        }
        mgr.shutdown();

        // thread/start error → SessionCreateFailed.
        let thread_err_starter = ScriptedCodexStarter::new(|_idx, calls| {
            Ok(Box::new(move |_idx, reader, mut writer| {
                let mut reader = reader;
                while let Some(msg) = read_json_line(&mut reader) {
                    let Some(method) = msg.get("method").and_then(Value::as_str) else {
                        continue;
                    };
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    record(&calls, method, &params);
                    if method == "initialize" {
                        standard_reply(method, &id, "unused", &mut writer);
                    } else if method == "thread/start" {
                        write_json_line(
                            &mut writer,
                            &json!({ "jsonrpc": "2.0", "id": id,
                                "error": { "code": -32000, "message": "thread failed" } }),
                        );
                    }
                }
            }))
        });
        let (mgr, rx) = CodexManager::new(cfg_with(thread_err_starter));
        mgr.start_session_with_options(ws_str, "hi".into(), StartSessionOptions::default())
            .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        });
        match &events[0] {
            AcpEvent::SessionCreateFailed { error, .. } => {
                assert!(error.contains("thread failed"), "{error}");
            }
            other => panic!("unexpected {other:?}"),
        }
        mgr.shutdown();
    }

    #[test]
    fn turn_start_failure_completes_with_error() {
        let temp = TempDir::new("turn-fail");
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let starter = ScriptedCodexStarter::new(|_idx, calls| {
            Ok(Box::new(move |_idx, reader, mut writer| {
                let mut reader = reader;
                while let Some(msg) = read_json_line(&mut reader) {
                    let Some(method) = msg.get("method").and_then(Value::as_str) else {
                        continue;
                    };
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    record(&calls, method, &params);
                    if method == "initialize" || method == "thread/start" {
                        standard_reply(method, &id, "th-1", &mut writer);
                    } else if method == "turn/start" {
                        write_json_line(
                            &mut writer,
                            &json!({ "jsonrpc": "2.0", "id": id,
                                "error": { "code": -32000, "message": "turn failed" } }),
                        );
                    }
                }
            }))
        });
        let (mgr, rx) = CodexManager::new(cfg_with(starter));
        mgr.start_session_with_options(
            ws.display().to_string(),
            "hi".into(),
            StartSessionOptions::default(),
        )
        .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        match events.last().unwrap() {
            AcpEvent::TurnCompleted {
                cancelled: false,
                error: Some(error),
                ..
            } => assert!(error.contains("turn failed"), "{error}"),
            other => panic!("unexpected {other:?}"),
        }
        mgr.shutdown();
    }

    #[test]
    fn invalidate_idle_session_forgets_loaded_thread() {
        let temp = TempDir::new("invalidate");
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let starter = ScriptedCodexStarter::new(|_idx, calls| {
            Ok(Box::new(move |_idx, reader, mut writer| {
                let mut reader = reader;
                while let Some(msg) = read_json_line(&mut reader) {
                    let Some(method) = msg.get("method").and_then(Value::as_str) else {
                        continue;
                    };
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    record(&calls, method, &params);
                    if method == "initialized" {
                        continue;
                    }
                    if standard_reply(method, &id, "th-1", &mut writer) && method == "turn/start" {
                        write_json_line(
                            &mut writer,
                            &json!({ "jsonrpc": "2.0", "method": "turn/completed",
                                "params": { "threadId": "th-1",
                                    "turn": { "id": "turn-1", "status": "completed" } } }),
                        );
                    }
                }
            }))
        });
        let (mgr, rx) = CodexManager::new(cfg_with(starter.clone()));
        mgr.start_session_with_options(
            ws.display().to_string(),
            "hi".into(),
            StartSessionOptions::default(),
        )
        .expect("dispatch");
        let _ = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert_eq!(method_count(&starter.calls(), "thread/resume"), 0);
        mgr.invalidate_idle_session("codex-th-1")
            .expect("invalidate");
        mgr.send_prompt(
            "codex-th-1".to_string(),
            ws.display().to_string(),
            "again".into(),
        )
        .expect("dispatch");
        let _ = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        let calls = starter.calls();
        assert_eq!(method_count(&calls, "thread/resume"), 1);
        assert_eq!(method_count(&calls, "thread/start"), 1);
        mgr.shutdown();
    }

    #[test]
    fn process_exit_completes_active_turn_with_error() {
        let temp = TempDir::new("exit");
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let starter = ScriptedCodexStarter::new(|idx, calls| {
            Ok(Box::new(move |_idx, reader, mut writer| {
                let mut reader = reader;
                while let Some(msg) = read_json_line(&mut reader) {
                    let Some(method) = msg.get("method").and_then(Value::as_str) else {
                        continue;
                    };
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    record(&calls, method, &params);
                    if method == "initialized" {
                        continue;
                    }
                    if standard_reply(method, &id, "th-1", &mut writer) && method == "turn/start" {
                        if idx == 0 {
                            // Simulate crash after turn/start: drop writer.
                            return;
                        }
                        write_json_line(
                            &mut writer,
                            &json!({ "jsonrpc": "2.0", "method": "turn/completed",
                                "params": { "threadId": "th-1",
                                    "turn": { "id": "turn-1", "status": "completed" } } }),
                        );
                    }
                }
            }))
        });
        let (mgr, rx) = CodexManager::new(cfg_with(starter.clone()));
        mgr.start_session_with_options(
            ws.display().to_string(),
            "hi".into(),
            StartSessionOptions::default(),
        )
        .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        match events.last().unwrap() {
            AcpEvent::TurnCompleted {
                cancelled: false,
                error: Some(error),
                ..
            } => assert!(error.contains("codex app-server stopped"), "{error}"),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(starter.start_count(), 1);

        // Next prompt respawns the process and succeeds.
        mgr.send_prompt(
            "codex-th-1".to_string(),
            ws.display().to_string(),
            "again".into(),
        )
        .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert_eq!(
            events.last(),
            Some(&AcpEvent::TurnCompleted {
                session_id: "codex-th-1".to_string(),
                cancelled: false,
                error: None,
            })
        );
        assert_eq!(starter.start_count(), 2);
        mgr.shutdown();
    }

    #[test]
    fn shutdown_closes_process_and_subscribers() {
        let (mgr, rx) = CodexManager::new(cfg_with(ScriptedCodexStarter::new(|_idx, _calls| {
            Ok(Box::new(|_idx, _reader, _writer| {}))
        })));
        let other_rx = mgr.subscribe();
        assert_eq!(mgr.agent_type(), AgentType::Codex);
        assert!(mgr.owns_session("codex-th-1"));
        assert!(!mgr.owns_session("cline-1"));
        mgr.shutdown();
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_err());
        assert!(other_rx.recv_timeout(Duration::from_secs(2)).is_err());
    }

    /// Fake server that completes thread/start + turn/start, then emits a server
    /// request and records the client's response.
    fn approval_server(
        calls: CallsLog,
        responses: Arc<Mutex<Vec<Value>>>,
        request_id: i64,
        method: &'static str,
        params: Value,
        info: &'static str,
        after_approval_complete: bool,
    ) -> ServerHandler {
        Box::new(move |_idx, reader, mut writer| {
            let mut reader = reader;
            let mut sent_request = false;
            while let Some(msg) = read_json_line(&mut reader) {
                if let Some(m) = msg.get("method").and_then(Value::as_str) {
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    let p = msg.get("params").cloned().unwrap_or(Value::Null);
                    record(&calls, m, &p);
                    if m == "initialized" {
                        continue;
                    }
                    if m == "turn/interrupt" {
                        write_json_line(
                            &mut writer,
                            &json!({ "jsonrpc": "2.0", "method": "turn/completed",
                                "params": { "threadId": info,
                                    "turn": { "id": "turn-1", "status": "interrupted" } } }),
                        );
                        continue;
                    }
                    if standard_reply(m, &id, info, &mut writer)
                        && m == "turn/start"
                        && !sent_request
                    {
                        sent_request = true;
                        write_json_line(
                            &mut writer,
                            &json!({ "jsonrpc": "2.0", "id": request_id, "method": method, "params": params }),
                        );
                    }
                } else if msg.get("id").cloned() == Some(json!(request_id)) {
                    let result = msg.get("result").cloned().unwrap_or(Value::Null);
                    responses
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(result);
                    if after_approval_complete {
                        write_json_line(
                            &mut writer,
                            &json!({ "jsonrpc": "2.0", "method": "turn/completed",
                                "params": { "threadId": info,
                                    "turn": { "id": "turn-1", "status": "completed" } } }),
                        );
                    }
                }
            }
        })
    }

    #[test]
    fn approval_requests_emit_permission_and_decide_sends_mapped_response() {
        let temp = TempDir::new("approvals");
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();

        let cases: Vec<(&'static str, Value, &'static str, Value, Value)> = vec![
            (
                "item/commandExecution/requestApproval",
                json!({ "threadId": "th-1", "itemId": "i1", "command": "ls -la", "cwd": "/tmp", "reason": "list" }),
                "run_command",
                json!({ "decision": "accept" }),
                json!({ "decision": "decline" }),
            ),
            (
                "item/fileChange/requestApproval",
                json!({ "threadId": "th-1", "itemId": "i2", "grantRoot": "/tmp/repo", "reason": "edit" }),
                "file_change",
                json!({ "decision": "accept" }),
                json!({ "decision": "decline" }),
            ),
            (
                "item/permissions/requestApproval",
                json!({ "threadId": "th-1", "itemId": "i3", "cwd": "/tmp", "permissions": { "network": true }, "reason": "net" }),
                "request_permissions",
                json!({ "permissions": { "network": true }, "scope": "turn" }),
                json!({ "permissions": {}, "scope": "turn" }),
            ),
            (
                "item/tool/requestUserInput",
                json!({ "threadId": "th-1", "itemId": "i4", "isBlocking": true, "questions": [
                    { "id": "q1", "header": "DB", "question": "Which DB?", "options": [
                        { "label": "SQLite", "description": "local" }
                    ] }
                ] }),
                "ask_question",
                json!({ "answers": { "q1": { "answers": ["SQLite"] } } }),
                json!({ "answers": {} }),
            ),
        ];

        for (method, params, tool_name, allow_resp, deny_resp) in cases {
            let responses = Arc::new(Mutex::new(Vec::new()));
            let resp_for_server = Arc::clone(&responses);
            let params_for_server = params.clone();
            let starter = ScriptedCodexStarter::new(move |_idx, calls| {
                Ok(approval_server(
                    calls,
                    Arc::clone(&resp_for_server),
                    777,
                    method,
                    params_for_server.clone(),
                    "th-1",
                    true,
                ))
            });
            let (mgr, rx) = CodexManager::new(cfg_with(starter));
            mgr.start_session_with_options(
                ws.display().to_string(),
                "hi".into(),
                StartSessionOptions::default(),
            )
            .expect("dispatch");
            let events = recv_until(&rx, Duration::from_secs(3), |ev| {
                matches!(ev, AcpEvent::PermissionRequested(_))
            });
            let perm = events
                .iter()
                .find_map(|ev| match ev {
                    AcpEvent::PermissionRequested(info) => Some(info.clone()),
                    _ => None,
                })
                .expect("permission requested");
            assert_eq!(perm.tool_name, tool_name, "method {method}");
            assert_eq!(perm.session_id, "codex-th-1");
            if tool_name == "ask_question" {
                assert_eq!(perm.questions.len(), 1);
                assert_eq!(perm.summary, "Which DB?");
            }
            assert!(mgr.owns_permission(&perm.id));

            // Allow path.
            mgr.decide_permission(&perm.id, true).expect("allow");
            let deadline = Instant::now() + Duration::from_secs(3);
            while responses.lock().unwrap().is_empty() {
                assert!(Instant::now() < deadline, "no allow response recorded");
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(
                responses.lock().unwrap().remove(0),
                allow_resp,
                "allow payload for {method}"
            );
            let events = recv_until(&rx, Duration::from_secs(3), |ev| {
                matches!(ev, AcpEvent::PermissionResolved { .. })
            });
            assert!(events.iter().any(|e| matches!(
                e,
                AcpEvent::PermissionResolved { perm_id, session_id }
                if perm_id == &perm.id && session_id == "codex-th-1"
            )));
            // Turn completed after approval.
            let _ = recv_until(&rx, Duration::from_secs(3), |ev| {
                matches!(ev, AcpEvent::TurnCompleted { .. })
            });
            mgr.shutdown();

            // Deny path.
            let responses = Arc::new(Mutex::new(Vec::new()));
            let resp_for_server = Arc::clone(&responses);
            let params_for_server = params.clone();
            let starter = ScriptedCodexStarter::new(move |_idx, calls| {
                Ok(approval_server(
                    calls,
                    Arc::clone(&resp_for_server),
                    778,
                    method,
                    params_for_server.clone(),
                    "th-1",
                    false,
                ))
            });
            let (mgr, rx) = CodexManager::new(cfg_with(starter));
            mgr.send_prompt(
                "codex-th-1".to_string(),
                ws.display().to_string(),
                "hi".into(),
            )
            .expect("dispatch");
            let events = recv_until(&rx, Duration::from_secs(3), |ev| {
                matches!(ev, AcpEvent::PermissionRequested(_))
            });
            let perm = events
                .iter()
                .find_map(|ev| match ev {
                    AcpEvent::PermissionRequested(info) => Some(info.clone()),
                    _ => None,
                })
                .unwrap();
            mgr.decide_permission(&perm.id, false).expect("deny");
            let deadline = Instant::now() + Duration::from_secs(3);
            while responses.lock().unwrap().is_empty() {
                assert!(Instant::now() < deadline, "no deny response recorded");
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(
                responses.lock().unwrap().remove(0),
                deny_resp,
                "deny payload for {method}"
            );
            mgr.shutdown();
        }
    }

    #[test]
    fn deny_and_timeout_decline_pending_codex_permissions() {
        let temp = TempDir::new("timeout");
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let responses = Arc::new(Mutex::new(Vec::new()));
        let resp_for_server = Arc::clone(&responses);
        let starter = ScriptedCodexStarter::new(move |_idx, calls| {
            Ok(approval_server(
                calls,
                Arc::clone(&resp_for_server),
                900,
                "item/commandExecution/requestApproval",
                json!({ "threadId": "th-1", "itemId": "i1", "command": "sleep 1" }),
                "th-1",
                false,
            ))
        });
        let (mgr, rx) = CodexManager::new(cfg_with_timeout(starter, Duration::from_millis(120)));
        mgr.start_session_with_options(
            ws.display().to_string(),
            "hi".into(),
            StartSessionOptions::default(),
        )
        .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });
        let perm_id = events
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.id.clone()),
                _ => None,
            })
            .unwrap();
        let _ = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionResolved { .. })
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        while responses.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "no timeout response recorded");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            responses.lock().unwrap().remove(0),
            json!({ "decision": "decline" })
        );
        assert!(!mgr.owns_permission(&perm_id));
        mgr.shutdown();
    }

    #[test]
    fn auto_approve_resolves_codex_permission_without_emitting_card() {
        let temp = TempDir::new("auto-approve");
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let responses = Arc::new(Mutex::new(Vec::new()));
        let resp_for_server = Arc::clone(&responses);
        let starter = ScriptedCodexStarter::new(move |_idx, calls| {
            Ok(approval_server(
                calls,
                Arc::clone(&resp_for_server),
                901,
                "item/commandExecution/requestApproval",
                json!({ "threadId": "th-1", "itemId": "i1", "command": "ls" }),
                "th-1",
                true,
            ))
        });
        let auto = Arc::new(AutoApproveManager::new(AutoApproveConfig {
            global: true,
            ..Default::default()
        }));
        let (mgr, rx) = CodexManager::with_auto_approve(cfg_with(starter), Some(auto));
        mgr.start_session_with_options(
            ws.display().to_string(),
            "hi".into(),
            StartSessionOptions::default(),
        )
        .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, AcpEvent::PermissionRequested(_))),
            "auto-approved request must not emit a card: {events:?}"
        );
        assert_eq!(
            responses.lock().unwrap().remove(0),
            json!({ "decision": "accept" })
        );
        mgr.shutdown();

        // Ask question with recommended option auto-approves with that label;
        // without recommended option it falls back to a manual card.
        let responses = Arc::new(Mutex::new(Vec::new()));
        let resp_for_server = Arc::clone(&responses);
        let starter = ScriptedCodexStarter::new(move |_idx, calls| {
            Ok(approval_server(
                calls,
                Arc::clone(&resp_for_server),
                902,
                "item/tool/requestUserInput",
                json!({ "threadId": "th-1", "itemId": "i2", "isBlocking": true, "questions": [
                    { "id": "q1", "header": "DB", "question": "Which DB?", "options": [
                        { "label": "(Recommended) SQLite" },
                        { "label": "Postgres" }
                    ] }
                ] }),
                "th-1",
                true,
            ))
        });
        let auto = Arc::new(AutoApproveManager::new(AutoApproveConfig {
            global: true,
            ..Default::default()
        }));
        let (mgr, rx) = CodexManager::with_auto_approve(cfg_with(starter), Some(auto));
        mgr.send_prompt(
            "codex-th-1".to_string(),
            ws.display().to_string(),
            "hi".into(),
        )
        .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, AcpEvent::PermissionRequested(_)))
        );
        assert_eq!(
            responses.lock().unwrap().remove(0),
            json!({ "answers": { "q1": { "answers": ["(Recommended) SQLite"] } } })
        );
        mgr.shutdown();

        // No recommended option → manual card emitted.
        let responses = Arc::new(Mutex::new(Vec::new()));
        let resp_for_server = Arc::clone(&responses);
        let starter = ScriptedCodexStarter::new(move |_idx, calls| {
            Ok(approval_server(
                calls,
                Arc::clone(&resp_for_server),
                903,
                "item/tool/requestUserInput",
                json!({ "threadId": "th-1", "itemId": "i3", "isBlocking": true, "questions": [
                    { "id": "q1", "header": "DB", "question": "Which DB?", "options": [
                        { "label": "SQLite" },
                        { "label": "Postgres" }
                    ] }
                ] }),
                "th-1",
                false,
            ))
        });
        let auto = Arc::new(AutoApproveManager::new(AutoApproveConfig {
            global: true,
            ..Default::default()
        }));
        let (mgr, rx) = CodexManager::with_auto_approve(cfg_with(starter), Some(auto));
        mgr.send_prompt(
            "codex-th-1".to_string(),
            ws.display().to_string(),
            "hi".into(),
        )
        .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, AcpEvent::PermissionRequested(_)))
        );
        mgr.shutdown();
    }

    #[test]
    fn sweep_auto_approve_pending_resolves_waiting_codex_permissions() {
        let temp = TempDir::new("sweep");
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let responses = Arc::new(Mutex::new(Vec::new()));
        let resp_for_server = Arc::clone(&responses);
        let starter = ScriptedCodexStarter::new(move |_idx, calls| {
            Ok(approval_server(
                calls,
                Arc::clone(&resp_for_server),
                905,
                "item/commandExecution/requestApproval",
                json!({ "threadId": "th-1", "itemId": "i1", "command": "ls" }),
                "th-1",
                false,
            ))
        });
        let (mgr, rx) = CodexManager::new(cfg_with(starter));
        mgr.send_prompt(
            "codex-th-1".to_string(),
            ws.display().to_string(),
            "hi".into(),
        )
        .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });
        let perm_id = events
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.id.clone()),
                _ => None,
            })
            .unwrap();
        let cfg = AutoApproveConfig {
            global: true,
            ..Default::default()
        };
        let count = mgr.sweep_auto_approve_pending(&cfg, &HashMap::new());
        assert_eq!(count, 1);
        assert!(!mgr.owns_permission(&perm_id));
        let deadline = Instant::now() + Duration::from_secs(3);
        while responses.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            responses.lock().unwrap().remove(0),
            json!({ "decision": "accept" })
        );
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionResolved { .. })
        });
        assert!(events.iter().any(|ev| matches!(
            ev,
            AcpEvent::PermissionResolved { perm_id: id, .. } if id == &perm_id
        )));
        mgr.shutdown();
    }

    #[test]
    fn cancel_and_shutdown_decline_pending_codex_permissions() {
        let temp = TempDir::new("cancel-perm");
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let responses = Arc::new(Mutex::new(Vec::new()));
        let resp_for_server = Arc::clone(&responses);
        let starter = ScriptedCodexStarter::new(move |_idx, calls| {
            Ok(approval_server(
                calls,
                Arc::clone(&resp_for_server),
                906,
                "item/tool/requestUserInput",
                json!({ "threadId": "th-1", "itemId": "i1", "isBlocking": true, "questions": [
                    { "id": "q1", "header": "Q", "question": "Proceed?", "options": [] }
                ] }),
                "th-1",
                false,
            ))
        });
        let (mgr, rx) = CodexManager::new(cfg_with(starter));
        mgr.send_prompt(
            "codex-th-1".to_string(),
            ws.display().to_string(),
            "hi".into(),
        )
        .expect("dispatch");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::PermissionRequested(_))
        });
        let perm_id = events
            .iter()
            .find_map(|ev| match ev {
                AcpEvent::PermissionRequested(info) => Some(info.id.clone()),
                _ => None,
            })
            .unwrap();
        mgr.cancel_session("codex-th-1").expect("cancel");
        let deadline = Instant::now() + Duration::from_secs(3);
        while responses.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "no declined response recorded");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            responses.lock().unwrap().remove(0),
            json!({ "answers": {} })
        );
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(events.iter().any(
            |ev| matches!(ev, AcpEvent::PermissionResolved { perm_id: id, .. } if id == &perm_id)
        ));
        mgr.shutdown();
    }

    #[test]
    fn discover_models_uses_model_list_and_falls_back_to_cache_file() {
        let live_starter = ScriptedCodexStarter::new(|_idx, calls| {
            Ok(Box::new(move |_idx, mut reader, mut writer| {
                while let Some(msg) = read_json_line(&mut reader) {
                    let method = msg["method"].as_str().unwrap_or("");
                    if let Some(id) = msg.get("id") {
                        calls.lock().unwrap().push((
                            method.to_string(),
                            msg.get("params").cloned().unwrap_or(Value::Null),
                        ));
                        match method {
                            "initialize" => write_json_line(
                                &mut writer,
                                &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                            ),
                            "model/list" => write_json_line(
                                &mut writer,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "data": [
                                            { "model": "gpt-5-codex", "displayName": "GPT-5 Codex", "isDefault": true },
                                            { "model": "hidden", "hidden": true }
                                        ]
                                    }
                                }),
                            ),
                            _ => write_json_line(
                                &mut writer,
                                &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                            ),
                        }
                    }
                }
            }))
        });
        let (mgr, _rx) = CodexManager::new(cfg_with(live_starter));
        let models = mgr.discover_models().expect("live discover");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "gpt-5-codex");
        assert_eq!(models[0].provider, "openai");
        assert!(models[0].is_default);
        mgr.shutdown();

        // Fallback to ~/.codex/models_cache.json when RPC fails.
        let temp = TempDir::new("codex-cache-fallback");
        let codex_dir = temp.path().join(".codex");
        std::fs::create_dir_all(&codex_dir).unwrap();
        std::fs::write(
            codex_dir.join("models_cache.json"),
            json!({
                "models": [
                    { "slug": "o3-mini", "display_name": "o3 Mini", "visibility": "list", "priority": 2 },
                    { "slug": "gpt-5-cached", "display_name": "GPT-5 Cached", "visibility": "list", "priority": 1 }
                ]
            })
            .to_string(),
        )
        .unwrap();
        let failing_starter = ScriptedCodexStarter::new(|_idx, _calls| {
            Err(CoreError::Acp("rpc unavailable".to_string()))
        });
        let (fallback_mgr, _rx) = CodexManager::new(CodexConfig {
            binary_path: Some(PathBuf::from("fake-codex")),
            home_dir: Some(temp.path().to_path_buf()),
            starter: failing_starter,
            decision_timeout: Duration::from_secs(5),
        });
        let cached = fallback_mgr.discover_models().expect("fallback discover");
        assert_eq!(cached.len(), 2);
        assert_eq!(cached[0].id, "gpt-5-cached");
        assert!(cached[0].is_default);
        fallback_mgr.shutdown();
    }

    #[test]
    fn start_and_resume_emit_models_discovered_for_codex_session_model() {
        let temp = TempDir::new("codex-model-ev");
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_str = ws.display().to_string();

        let starter = ScriptedCodexStarter::new(|_idx, _calls| {
            Ok(Box::new(move |_idx, mut reader, mut writer| {
                while let Some(msg) = read_json_line(&mut reader) {
                    let method = msg["method"].as_str().unwrap_or("");
                    if let Some(id) = msg.get("id") {
                        match method {
                            "initialize" => write_json_line(
                                &mut writer,
                                &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                            ),
                            "thread/start" => write_json_line(
                                &mut writer,
                                &json!({ "jsonrpc": "2.0", "id": id, "result": { "thread": { "id": "t-m1", "model": "gpt-5-codex" } } }),
                            ),
                            "thread/resume" => write_json_line(
                                &mut writer,
                                &json!({ "jsonrpc": "2.0", "id": id, "result": { "thread": { "id": "t-m2", "model": "gpt-5-mini" } } }),
                            ),
                            "turn/start" => {
                                let th = msg["params"]["threadId"]
                                    .as_str()
                                    .unwrap_or("t-m1")
                                    .to_string();
                                write_json_line(
                                    &mut writer,
                                    &json!({ "jsonrpc": "2.0", "id": id, "result": { "turn": { "id": "turn-1" } } }),
                                );
                                write_json_line(
                                    &mut writer,
                                    &json!({ "jsonrpc": "2.0", "method": "turn/completed", "params": { "threadId": th, "turn": { "id": "turn-1", "status": "completed" } } }),
                                );
                            }
                            _ => {}
                        }
                    }
                }
            }))
        });
        let (mgr, rx) = CodexManager::new(cfg_with(starter));
        mgr.start_session_with_options(ws_str.clone(), "hi".into(), StartSessionOptions::default())
            .expect("start");
        let evs = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(evs.contains(&AcpEvent::ModelsDiscovered {
            agent_type: Some(AgentType::Codex),
            session_id: Some("codex-t-m1".to_string()),
            models: Vec::new(),
            current_model_id: Some("gpt-5-codex".to_string()),
        }));

        mgr.send_prompt("codex-t-m2".to_string(), ws_str, "resume".into())
            .expect("resume");
        let evs2 = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::TurnCompleted { .. })
        });
        assert!(evs2.contains(&AcpEvent::ModelsDiscovered {
            agent_type: Some(AgentType::Codex),
            session_id: Some("codex-t-m2".to_string()),
            models: Vec::new(),
            current_model_id: Some("gpt-5-mini".to_string()),
        }));
        mgr.shutdown();
    }

    #[test]
    fn discover_models_detailed_reports_missing_binary_and_cache_file() {
        struct SpawnFailStarter;
        impl AcpStarter for SpawnFailStarter {
            fn start(&self, _bin: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
                Err(CoreError::Acp("spawn failed".to_string()))
            }
        }

        let home = TempDir::new("codex-detailed-models");
        let (missing_mgr, _rx) = CodexManager::new(CodexConfig {
            binary_path: None,
            home_dir: Some(home.path().to_path_buf()),
            decision_timeout: Duration::from_secs(5),
            starter: Arc::new(SpawnFailStarter),
        });
        let err = missing_mgr.discover_models_detailed().unwrap_err();
        assert!(err.to_string().contains("CLI binary not found"));
        missing_mgr.shutdown();

        let codex_dir = home.path().join(".codex");
        std::fs::create_dir_all(&codex_dir).expect("mkdir .codex");
        std::fs::write(
            codex_dir.join("models_cache.json"),
            r#"{"models":[{"slug":"gpt-5-cache","display_name":"GPT-5 Cache","visibility":"list","priority":1}]}"#,
        )
        .expect("write cache");
        let (cache_mgr, _rx) = CodexManager::new(CodexConfig {
            binary_path: Some(PathBuf::from("/fake/codex")),
            home_dir: Some(home.path().to_path_buf()),
            decision_timeout: Duration::from_secs(5),
            starter: Arc::new(SpawnFailStarter),
        });
        let (models, source) = cache_mgr
            .discover_models_detailed()
            .expect("cache fallback should succeed");
        assert_eq!(source, ModelDiscoverySource::CacheFile);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "gpt-5-cache");
        cache_mgr.shutdown();
    }

    #[test]
    fn stop_idle_process_closes_idle_codex_proc_and_respawns() {
        let starter = ScriptedCodexStarter::new(|_, _| {
            Ok(Box::new(|_, mut reader, mut writer| {
                while let Some(msg) = read_json_line(&mut reader) {
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    match msg.get("method").and_then(Value::as_str) {
                        Some("initialize") => {
                            write_json_line(
                                &mut writer,
                                &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                            );
                        }
                        Some("thread/start") | Some("thread/resume") => {
                            write_json_line(
                                &mut writer,
                                &json!({ "jsonrpc": "2.0", "id": id, "result": { "thread": { "id": "th-1" } } }),
                            );
                        }
                        Some("turn/start") => {
                            write_json_line(
                                &mut writer,
                                &json!({ "jsonrpc": "2.0", "id": id, "result": { "turn": { "id": "t-1" } } }),
                            );
                            write_json_line(
                                &mut writer,
                                &json!({ "jsonrpc": "2.0", "method": "turn/completed", "params": { "threadId": "th-1", "turn": { "id": "t-1", "status": "completed" } } }),
                            );
                        }
                        _ => {}
                    }
                }
            }))
        });
        let (mgr, rx) = CodexManager::new(CodexConfig {
            binary_path: Some(PathBuf::from("/fake/codex")),
            home_dir: None,
            decision_timeout: Duration::from_secs(5),
            starter: starter.clone(),
        });
        assert!(!mgr.is_process_idle());
        assert!(!mgr.stop_idle_process().expect("stop without proc"));

        mgr.send_prompt(
            "codex-th-1".to_string(),
            "/ws".to_string(),
            "hi".to_string(),
        )
        .expect("turn 1");
        while let Ok(ev) = rx.recv_timeout(Duration::from_secs(2)) {
            if matches!(ev, AcpEvent::TurnCompleted { .. }) {
                break;
            }
        }
        assert!(mgr.is_process_idle());
        assert!(mgr.stop_idle_process().expect("stop idle codex"));
        assert!(!mgr.is_process_idle());
        assert!(lock_unpoisoned(&mgr.inner.state).loaded_threads.is_empty());

        mgr.send_prompt(
            "codex-th-1".to_string(),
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
    }

    #[test]
    fn stop_idle_process_and_reap_skip_when_codex_busy() {
        let starter = ScriptedCodexStarter::new(|_, _| {
            Ok(Box::new(|_, mut reader, mut writer| {
                while let Some(msg) = read_json_line(&mut reader) {
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    if msg.get("method").and_then(Value::as_str) == Some("initialize") {
                        write_json_line(
                            &mut writer,
                            &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                        );
                    }
                }
            }))
        });
        let (mgr, _rx) = CodexManager::new(CodexConfig {
            binary_path: Some(PathBuf::from("/fake/codex")),
            home_dir: None,
            decision_timeout: Duration::from_secs(5),
            starter: starter.clone(),
        });
        let _client = mgr
            .inner
            .ensure_process(Some(&AtomicBool::new(false)))
            .expect("spawn");
        {
            let mut st = lock_unpoisoned(&mgr.inner.state);
            st.active_turns.insert(
                "codex-th-busy".to_string(),
                ActiveTurn {
                    thread_id: "th-busy".to_string(),
                    turn_id: Some("t-1".to_string()),
                    cancel_flag: Arc::new(AtomicBool::new(false)),
                },
            );
        }
        assert!(!mgr.is_process_idle());
        assert!(mgr.stop_idle_process().is_err());
        assert!(!mgr.reap_idle_process(Duration::ZERO));

        {
            let mut st = lock_unpoisoned(&mgr.inner.state);
            st.active_turns.clear();
            st.last_activity_at = Some(Instant::now() - Duration::from_secs(120));
        }
        assert!(mgr.is_process_idle());
        assert!(!mgr.reap_idle_process(Duration::from_secs(300)));
        assert!(mgr.reap_idle_process(Duration::from_secs(60)));
        assert!(!mgr.reap_idle_process(Duration::ZERO));
        mgr.shutdown();
    }
}
