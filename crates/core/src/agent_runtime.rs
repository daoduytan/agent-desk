//! Multi-agent runtime facade: owns one [`AcpManager`] per enabled ACP agent,
//! fans their events into one stream, and routes commands by agent/session id.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::acp::{
    AcpConfig, AcpEvent, AcpManager, SendPromptOptions, StartSessionOptions, SubagentParentResolver,
};
use crate::agent_store::agent_type_from_session_id;
use crate::auto_approve::{AutoApproveConfig, AutoApproveManager};
use crate::codex::{CODEX_SESSION_PREFIX, CodexConfig, CodexManager};
use crate::coding_agents::{
    AgentDiscoveryStatus, INTEGRATED_CODING_AGENTS, ModelDiscoverySource, RefreshModelsResult,
};
use crate::model_catalog::AgentModelCatalog;
use crate::models::{AgentType, CoreError};
use crate::settings_store::SettingsStore;
use std::time::{SystemTime, UNIX_EPOCH};

const CLINE_SESSION_PREFIX: &str = "cline-";
const CURSOR_SESSION_PREFIX: &str = "cursor-";
const DEVIN_SESSION_PREFIX: &str = "devin-";
const OPENCODE_SESSION_PREFIX: &str = "opencode-";

/// Metadata identifying the active backend executing the current turn of a multi-agent session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTurnMeta {
    pub agent_type: AgentType,
    pub model: Option<String>,
    pub backend_session_id: String,
}

#[derive(Debug, Clone)]
struct PeerRoute {
    primary_id: String,
    agent_type: AgentType,
    #[allow(dead_code)]
    model: Option<String>,
}

struct RuntimeInner {
    antigravity: Arc<AcpManager>,
    cline: Option<Arc<AcpManager>>,
    cursor: Option<Arc<AcpManager>>,
    devin: Option<Arc<AcpManager>>,
    opencode: Option<Arc<AcpManager>>,
    codex: Option<Arc<CodexManager>>,
    models_catalog: Mutex<AgentModelCatalog>,
    discovery_statuses: Mutex<Vec<AgentDiscoveryStatus>>,
    model_refresh_mu: Mutex<()>,
    settings_store: Mutex<Option<Arc<SettingsStore>>>,
    peer_routes: Mutex<HashMap<String, PeerRoute>>,
    active_backend_by_primary: Mutex<HashMap<String, String>>,
    active_turn_meta_by_primary: Mutex<HashMap<String, ActiveTurnMeta>>,
    pending_peer_startups: Mutex<HashSet<String>>,
    cancelled_peer_startups: Mutex<HashSet<String>>,
    subscribers: Mutex<Vec<mpsc::Sender<AcpEvent>>>,
    forwarders: Mutex<Vec<JoinHandle<()>>>,
    shutting_down: AtomicBool,
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl RuntimeInner {
    fn emit_event(&self, event: AcpEvent) {
        let mut subs = lock_unpoisoned(&self.subscribers);
        subs.retain(|tx| tx.send(event.clone()).is_ok());
    }

    fn rewrite_peer_event(&self, event: AcpEvent) -> AcpEvent {
        let now_ms = now_epoch_ms();
        let peer_routes = lock_unpoisoned(&self.peer_routes);
        match event {
            AcpEvent::ModelsDiscovered {
                agent_type,
                session_id,
                models,
                current_model_id,
            } => {
                let route = session_id
                    .as_deref()
                    .and_then(|sid| peer_routes.get(sid))
                    .cloned();
                let effective_agent = agent_type
                    .or_else(|| session_id.as_deref().and_then(agent_type_from_session_id))
                    .or_else(|| route.as_ref().map(|r| r.agent_type.clone()))
                    .unwrap_or(AgentType::Antigravity);
                drop(peer_routes);
                if !models.is_empty() {
                    lock_unpoisoned(&self.models_catalog).set_models_for(
                        &effective_agent,
                        models.clone(),
                        current_model_id.as_deref(),
                        Some(now_ms),
                    );
                }
                let rewritten_sid = match (session_id, route) {
                    (Some(_), Some(r)) => Some(r.primary_id),
                    (other, _) => other,
                };
                if let (Some(sid), Some(cur)) =
                    (rewritten_sid.as_deref(), current_model_id.as_deref())
                {
                    let trimmed = cur.trim();
                    if !trimmed.is_empty()
                        && let Some(meta) =
                            lock_unpoisoned(&self.active_turn_meta_by_primary).get_mut(sid)
                        && meta.agent_type == effective_agent
                    {
                        meta.model = Some(trimmed.to_string());
                    }
                }
                AcpEvent::ModelsDiscovered {
                    agent_type: Some(effective_agent),
                    session_id: rewritten_sid,
                    models,
                    current_model_id,
                }
            }
            AcpEvent::TurnStarted {
                session_id,
                prompt,
                attachments,
            } => {
                let primary_id = peer_routes
                    .get(&session_id)
                    .map(|r| r.primary_id.clone())
                    .unwrap_or(session_id);
                AcpEvent::TurnStarted {
                    session_id: primary_id,
                    prompt,
                    attachments,
                }
            }
            AcpEvent::Update {
                session_id,
                kind,
                text,
                tool,
            } => {
                let primary_id = peer_routes
                    .get(&session_id)
                    .map(|r| r.primary_id.clone())
                    .unwrap_or(session_id);
                AcpEvent::Update {
                    session_id: primary_id,
                    kind,
                    text,
                    tool,
                }
            }
            AcpEvent::PermissionRequested(mut info) => {
                if let Some(route) = peer_routes.get(&info.session_id) {
                    info.session_id = route.primary_id.clone();
                }
                if let Some(parent_id) = info.parent_session_id.as_deref()
                    && let Some(route) = peer_routes.get(parent_id)
                {
                    info.parent_session_id = Some(route.primary_id.clone());
                }
                AcpEvent::PermissionRequested(info)
            }
            AcpEvent::PermissionResolved {
                perm_id,
                session_id,
            } => {
                let primary_id = peer_routes
                    .get(&session_id)
                    .map(|r| r.primary_id.clone())
                    .unwrap_or(session_id);
                AcpEvent::PermissionResolved {
                    perm_id,
                    session_id: primary_id,
                }
            }
            AcpEvent::TurnCompleted {
                session_id,
                cancelled,
                error,
            } => {
                let primary_id = peer_routes
                    .get(&session_id)
                    .map(|r| r.primary_id.clone())
                    .unwrap_or(session_id);
                AcpEvent::TurnCompleted {
                    session_id: primary_id,
                    cancelled,
                    error,
                }
            }
            other => other,
        }
    }

    fn handle_forwarded_event(&self, event: AcpEvent) {
        let rewritten = match event {
            AcpEvent::SessionCreated {
                session_id,
                workspace_path,
                project_name,
                prompt,
                attachments,
            } => {
                let primary_opt = lock_unpoisoned(&self.peer_routes)
                    .get(&session_id)
                    .map(|r| r.primary_id.clone());
                if let Some(primary_id) = primary_opt {
                    AcpEvent::TurnStarted {
                        session_id: primary_id,
                        prompt,
                        attachments,
                    }
                } else {
                    AcpEvent::SessionCreated {
                        session_id,
                        workspace_path,
                        project_name,
                        prompt,
                        attachments,
                    }
                }
            }
            other => self.rewrite_peer_event(other),
        };

        let event_sid = match &rewritten {
            AcpEvent::TurnStarted { session_id, .. }
            | AcpEvent::Update { session_id, .. }
            | AcpEvent::TurnCompleted { session_id, .. }
            | AcpEvent::ContextUsageUpdated { session_id, .. } => Some(session_id.clone()),
            AcpEvent::ModelsDiscovered {
                session_id: Some(session_id),
                ..
            } => Some(session_id.clone()),
            _ => None,
        };

        let turn_meta = event_sid.as_deref().and_then(|sid| {
            lock_unpoisoned(&self.active_turn_meta_by_primary)
                .get(sid)
                .cloned()
        });
        let store_opt = lock_unpoisoned(&self.settings_store).clone();
        if let Some(store) = store_opt.as_deref() {
            let now_ms = now_epoch_ms();
            match crate::handoff::record_multi_agent_acp_event(
                store,
                &rewritten,
                turn_meta.as_ref(),
                now_ms,
            ) {
                Ok(true) => {}
                Ok(false) => {
                    if let Err(err) =
                        crate::agent_store::record_agent_acp_event(store, &rewritten, now_ms)
                    {
                        eprintln!("[agent-desk] warning: failed to persist agent event: {err}");
                    }
                }
                Err(err) => {
                    eprintln!("[agent-desk] warning: failed to persist multi-agent event: {err}");
                }
            }
        }

        if let AcpEvent::TurnCompleted { ref session_id, .. } = rewritten {
            lock_unpoisoned(&self.active_backend_by_primary).remove(session_id);
            lock_unpoisoned(&self.active_turn_meta_by_primary).remove(session_id);
        }

        self.emit_event(rewritten);
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Snapshot of a currently running coding agent subprocess owned by [`AgentRuntime`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProcessInfo {
    pub agent_type: String,
    pub pid: u32,
    pub is_idle: bool,
}

/// Multi-agent ACP facade used by server, desktop, and workflow bridge.
pub struct AgentRuntime {
    inner: Arc<RuntimeInner>,
}

impl fmt::Debug for AgentRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentRuntime")
            .field("has_cline", &self.inner.cline.is_some())
            .field("has_cursor", &self.inner.cursor.is_some())
            .field("has_devin", &self.inner.devin.is_some())
            .field("has_opencode", &self.inner.opencode.is_some())
            .field("has_codex", &self.inner.codex.is_some())
            .field(
                "shutting_down",
                &self.inner.shutting_down.load(Ordering::Acquire),
            )
            .finish_non_exhaustive()
    }
}

impl AgentRuntime {
    /// Creates a runtime with only the Antigravity manager (same API surface as `AcpManager::new`).
    pub fn new(antigravity: AcpConfig) -> (Self, mpsc::Receiver<AcpEvent>) {
        Self::from_configs(antigravity, None, None)
    }

    /// Creates a runtime with only the Antigravity manager and an optional AutoApproveManager.
    pub fn with_auto_approve(
        antigravity: AcpConfig,
        auto_approve: Option<Arc<AutoApproveManager>>,
    ) -> (Self, mpsc::Receiver<AcpEvent>) {
        Self::from_configs(antigravity, None, auto_approve)
    }

    /// Creates a runtime from Antigravity and optional Cline configs.
    pub fn from_configs(
        antigravity_cfg: AcpConfig,
        cline_cfg: Option<AcpConfig>,
        auto_approve: Option<Arc<AutoApproveManager>>,
    ) -> (Self, mpsc::Receiver<AcpEvent>) {
        Self::from_all_configs(
            antigravity_cfg,
            cline_cfg,
            None,
            None,
            None,
            None,
            auto_approve,
        )
    }

    /// Creates a runtime from Antigravity and optional Cline/Cursor/Devin/OpenCode/Codex configs.
    #[allow(clippy::too_many_arguments)]
    pub fn from_all_configs(
        antigravity_cfg: AcpConfig,
        cline_cfg: Option<AcpConfig>,
        cursor_cfg: Option<AcpConfig>,
        devin_cfg: Option<AcpConfig>,
        opencode_cfg: Option<AcpConfig>,
        codex_cfg: Option<CodexConfig>,
        auto_approve: Option<Arc<AutoApproveManager>>,
    ) -> (Self, mpsc::Receiver<AcpEvent>) {
        let (antigravity, _ag_initial_rx) =
            AcpManager::with_auto_approve(antigravity_cfg, auto_approve.clone());
        let antigravity = Arc::new(antigravity);
        let mut build_manager = |cfg: AcpConfig| {
            let (mgr, _initial_rx) = AcpManager::with_auto_approve(cfg, auto_approve.clone());
            Arc::new(mgr)
        };
        let cline = cline_cfg.map(&mut build_manager);
        let cursor = cursor_cfg.map(&mut build_manager);
        let devin = devin_cfg.map(&mut build_manager);
        let opencode = opencode_cfg.map(build_manager);
        let codex = codex_cfg.map(|cfg| {
            let (mgr, _initial_rx) = CodexManager::with_auto_approve(cfg, auto_approve.clone());
            Arc::new(mgr)
        });
        Self::build(antigravity, cline, cursor, devin, opencode, codex)
    }

    /// Wraps an existing Antigravity manager (used by tests and legacy callers).
    pub fn from_manager(antigravity: Arc<AcpManager>) -> (Self, mpsc::Receiver<AcpEvent>) {
        Self::build(antigravity, None, None, None, None, None)
    }

    fn build(
        antigravity: Arc<AcpManager>,
        cline: Option<Arc<AcpManager>>,
        cursor: Option<Arc<AcpManager>>,
        devin: Option<Arc<AcpManager>>,
        opencode: Option<Arc<AcpManager>>,
        codex: Option<Arc<CodexManager>>,
    ) -> (Self, mpsc::Receiver<AcpEvent>) {
        let (event_tx, event_rx) = mpsc::channel();
        let initial_statuses = INTEGRATED_CODING_AGENTS
            .iter()
            .map(|agent| {
                let binary_path = match agent {
                    AgentType::Antigravity => antigravity
                        .binary_path()
                        .map(|p| p.to_string_lossy().into_owned()),
                    AgentType::Cline => cline
                        .as_ref()
                        .and_then(|m| m.binary_path())
                        .map(|p| p.to_string_lossy().into_owned()),
                    AgentType::Cursor => cursor
                        .as_ref()
                        .and_then(|m| m.binary_path())
                        .map(|p| p.to_string_lossy().into_owned()),
                    AgentType::Devin => devin
                        .as_ref()
                        .and_then(|m| m.binary_path())
                        .map(|p| p.to_string_lossy().into_owned()),
                    AgentType::OpenCode => opencode
                        .as_ref()
                        .and_then(|m| m.binary_path())
                        .map(|p| p.to_string_lossy().into_owned()),
                    AgentType::Codex => codex
                        .as_ref()
                        .and_then(|m| m.binary_path())
                        .map(|p| p.to_string_lossy().into_owned()),
                    AgentType::Other(_) => None,
                };
                AgentDiscoveryStatus::initial(agent.clone(), binary_path)
            })
            .collect();
        let inner = Arc::new(RuntimeInner {
            antigravity,
            cline,
            cursor,
            devin,
            opencode,
            codex,
            models_catalog: Mutex::new(AgentModelCatalog::default()),
            discovery_statuses: Mutex::new(initial_statuses),
            model_refresh_mu: Mutex::new(()),
            settings_store: Mutex::new(None),
            peer_routes: Mutex::new(HashMap::new()),
            active_backend_by_primary: Mutex::new(HashMap::new()),
            active_turn_meta_by_primary: Mutex::new(HashMap::new()),
            pending_peer_startups: Mutex::new(HashSet::new()),
            cancelled_peer_startups: Mutex::new(HashSet::new()),
            subscribers: Mutex::new(vec![event_tx]),
            forwarders: Mutex::new(Vec::new()),
            shutting_down: AtomicBool::new(false),
        });

        let weak = Arc::downgrade(&inner);
        let ag_rx = inner.antigravity.subscribe();
        let ag_handle = spawn_forwarder(weak.clone(), ag_rx);
        let mut handles = vec![ag_handle];
        if let Some(cline_mgr) = &inner.cline {
            handles.push(spawn_forwarder(weak.clone(), cline_mgr.subscribe()));
        }
        if let Some(cursor_mgr) = &inner.cursor {
            handles.push(spawn_forwarder(weak.clone(), cursor_mgr.subscribe()));
        }
        if let Some(devin_mgr) = &inner.devin {
            handles.push(spawn_forwarder(weak.clone(), devin_mgr.subscribe()));
        }
        if let Some(opencode_mgr) = &inner.opencode {
            handles.push(spawn_forwarder(weak.clone(), opencode_mgr.subscribe()));
        }
        if let Some(codex_mgr) = &inner.codex {
            handles.push(spawn_forwarder(weak, codex_mgr.subscribe()));
        }
        *lock_unpoisoned(&inner.forwarders) = handles;

        (Self { inner }, event_rx)
    }

    /// Subscribes an additional receiver to the combined event stream.
    ///
    /// Returns an immediately closed receiver when the runtime has shut down.
    pub fn subscribe(&self) -> mpsc::Receiver<AcpEvent> {
        let mut subs = lock_unpoisoned(&self.inner.subscribers);
        let (tx, rx) = mpsc::channel();
        if !self.inner.shutting_down.load(Ordering::Acquire) {
            subs.push(tx);
        }
        rx
    }

    /// Returns whether `agent` is enabled in this runtime (Antigravity is always enabled).
    pub fn has_agent(&self, agent: &AgentType) -> bool {
        match agent {
            AgentType::Antigravity => true,
            AgentType::Cline => self.inner.cline.is_some(),
            AgentType::Cursor => self.inner.cursor.is_some(),
            AgentType::Devin => self.inner.devin.is_some(),
            AgentType::OpenCode => self.inner.opencode.is_some(),
            AgentType::Codex => self.inner.codex.is_some(),
            AgentType::Other(_) => false,
        }
    }

    /// Returns the manager for `agent`, when that agent is enabled in this runtime.
    pub fn manager_for(&self, agent: &AgentType) -> Option<Arc<AcpManager>> {
        match agent {
            AgentType::Antigravity => Some(Arc::clone(&self.inner.antigravity)),
            AgentType::Cline => self.inner.cline.as_ref().map(Arc::clone),
            AgentType::Cursor => self.inner.cursor.as_ref().map(Arc::clone),
            AgentType::Devin => self.inner.devin.as_ref().map(Arc::clone),
            AgentType::OpenCode => self.inner.opencode.as_ref().map(Arc::clone),
            _ => None,
        }
    }

    /// Returns an ordered list of enabled managers with their agent type key.
    fn named_managers(&self) -> Vec<(&'static str, Arc<AcpManager>)> {
        let mut out = vec![("antigravity", Arc::clone(&self.inner.antigravity))];
        if let Some(cline) = &self.inner.cline {
            out.push(("cline", Arc::clone(cline)));
        }
        if let Some(cursor) = &self.inner.cursor {
            out.push(("cursor", Arc::clone(cursor)));
        }
        if let Some(devin) = &self.inner.devin {
            out.push(("devin", Arc::clone(devin)));
        }
        if let Some(opencode) = &self.inner.opencode {
            out.push(("opencode", Arc::clone(opencode)));
        }
        out
    }

    /// Returns metadata for all currently running coding agent subprocesses with known OS PIDs.
    pub fn running_process_infos(&self) -> Vec<AgentProcessInfo> {
        let mut out = Vec::new();
        for (agent_type, mgr) in self.named_managers() {
            if let Some(pid) = mgr.process_pid() {
                out.push(AgentProcessInfo {
                    agent_type: agent_type.to_string(),
                    pid,
                    is_idle: mgr.is_process_idle(),
                });
            }
        }
        if let Some(codex) = &self.inner.codex
            && let Some(pid) = codex.process_pid()
        {
            out.push(AgentProcessInfo {
                agent_type: "codex".to_string(),
                pid,
                is_idle: codex.is_process_idle(),
            });
        }
        out
    }

    /// Stops the idle subprocess matching `pid`, returning `Ok(false)` if no manager owns it.
    pub fn stop_idle_process_by_pid(&self, pid: u32) -> Result<bool, CoreError> {
        for (_agent_type, mgr) in self.named_managers() {
            if mgr.process_pid() == Some(pid) {
                return mgr.stop_idle_process();
            }
        }
        if let Some(codex) = &self.inner.codex
            && codex.process_pid() == Some(pid)
        {
            return codex.stop_idle_process();
        }
        Ok(false)
    }

    /// Reaps every subprocess that has been continuously idle for at least `max_idle`.
    pub fn reap_idle_processes(&self, max_idle: Duration) -> usize {
        let mut reaped = 0usize;
        for mgr in self.managers() {
            if mgr.reap_idle_process(max_idle) {
                reaped = reaped.saturating_add(1);
            }
        }
        if let Some(codex) = &self.inner.codex
            && codex.reap_idle_process(max_idle)
        {
            reaped = reaped.saturating_add(1);
        }
        reaped
    }

    /// Returns an ordered list of enabled managers (Antigravity, Cline, Cursor, Devin, OpenCode).
    fn managers(&self) -> Vec<Arc<AcpManager>> {
        let mut out = vec![Arc::clone(&self.inner.antigravity)];
        if let Some(cline) = &self.inner.cline {
            out.push(Arc::clone(cline));
        }
        if let Some(cursor) = &self.inner.cursor {
            out.push(Arc::clone(cursor));
        }
        if let Some(devin) = &self.inner.devin {
            out.push(Arc::clone(devin));
        }
        if let Some(opencode) = &self.inner.opencode {
            out.push(Arc::clone(opencode));
        }
        out
    }

    fn manager_for_session(&self, session_id: &str) -> Option<Arc<AcpManager>> {
        let id = session_id.trim();
        if id.starts_with(CLINE_SESSION_PREFIX) {
            self.inner.cline.as_ref().map(Arc::clone)
        } else if id.starts_with(CURSOR_SESSION_PREFIX) {
            self.inner.cursor.as_ref().map(Arc::clone)
        } else if id.starts_with(DEVIN_SESSION_PREFIX) {
            self.inner.devin.as_ref().map(Arc::clone)
        } else if id.starts_with(OPENCODE_SESSION_PREFIX) {
            self.inner.opencode.as_ref().map(Arc::clone)
        } else {
            Some(Arc::clone(&self.inner.antigravity))
        }
    }

    /// Sets the subagent resolver on the Antigravity manager only.
    pub fn set_subagent_resolver(&self, resolver: SubagentParentResolver) {
        self.inner.antigravity.set_subagent_resolver(resolver);
    }

    /// Validates and starts a new Antigravity session.
    pub fn start_session(&self, workspace_path: String, prompt: String) -> Result<(), CoreError> {
        self.inner.antigravity.start_session(workspace_path, prompt)
    }

    /// Validates and starts a new Antigravity session with a model override.
    pub fn start_session_with_model(
        &self,
        workspace_path: String,
        prompt: String,
        model: Option<String>,
    ) -> Result<(), CoreError> {
        self.inner
            .antigravity
            .start_session_with_model(workspace_path, prompt, model)
    }

    /// Validates and starts a new Antigravity session with full options.
    pub fn start_session_with_options(
        &self,
        workspace_path: String,
        prompt: String,
        options: StartSessionOptions,
    ) -> Result<(), CoreError> {
        self.inner
            .antigravity
            .start_session_with_options(workspace_path, prompt, options)
    }

    /// Validates and starts a new session for `agent`.
    pub fn start_session_for_agent(
        &self,
        agent: AgentType,
        workspace_path: String,
        prompt: String,
        options: StartSessionOptions,
    ) -> Result<(), CoreError> {
        if agent == AgentType::Codex {
            let mgr = self.inner.codex.as_ref().ok_or_else(|| {
                CoreError::Acp(format!("agent `{}` is not enabled", agent.as_str()))
            })?;
            return mgr.start_session_with_options(workspace_path, prompt, options);
        }
        let mgr = self
            .manager_for(&agent)
            .ok_or_else(|| CoreError::Acp(format!("agent `{}` is not enabled", agent.as_str())))?;
        mgr.start_session_with_options(workspace_path, prompt, options)
    }

    /// Sends a prompt to an Antigravity session.
    pub fn send_prompt(
        &self,
        session_id: String,
        workspace_path: String,
        prompt: String,
    ) -> Result<(), CoreError> {
        self.inner
            .antigravity
            .send_prompt(session_id, workspace_path, prompt)
    }

    /// Sends a prompt with a model override to an Antigravity session.
    pub fn send_prompt_with_model(
        &self,
        session_id: String,
        workspace_path: String,
        prompt: String,
        model: Option<String>,
    ) -> Result<(), CoreError> {
        self.inner
            .antigravity
            .send_prompt_with_model(session_id, workspace_path, prompt, model)
    }

    /// Sends a prompt with full options to an Antigravity session.
    pub fn send_prompt_with_options(
        &self,
        session_id: String,
        workspace_path: String,
        prompt: String,
        options: SendPromptOptions,
    ) -> Result<(), CoreError> {
        self.inner
            .antigravity
            .send_prompt_with_options(session_id, workspace_path, prompt, options)
    }

    /// Sends a prompt to a session owned by `agent`.
    pub fn send_prompt_for_agent(
        &self,
        agent: AgentType,
        session_id: String,
        workspace_path: String,
        prompt: String,
        options: SendPromptOptions,
    ) -> Result<(), CoreError> {
        if agent == AgentType::Codex {
            let mgr = self.inner.codex.as_ref().ok_or_else(|| {
                CoreError::Acp(format!("agent `{}` is not enabled", agent.as_str()))
            })?;
            return mgr.send_prompt_with_options(session_id, workspace_path, prompt, options);
        }
        let mgr = self
            .manager_for(&agent)
            .ok_or_else(|| CoreError::Acp(format!("agent `{}` is not enabled", agent.as_str())))?;
        mgr.send_prompt_with_options(session_id, workspace_path, prompt, options)
    }

    /// Attaches `state.db` for single-point synchronous ACP & multi-agent event persistence.
    pub fn attach_settings_store(&self, store: Arc<SettingsStore>) {
        *lock_unpoisoned(&self.inner.settings_store) = Some(store);
    }

    /// Registers `peer_id -> primary_id` so peer events rewrite onto `primary_id`.
    pub fn register_peer_route(
        &self,
        peer_id: &str,
        primary_id: &str,
        agent_type: AgentType,
        model: Option<String>,
    ) {
        let peer = peer_id.trim();
        let primary = primary_id.trim();
        if peer.is_empty() || primary.is_empty() || peer == primary {
            return;
        }
        lock_unpoisoned(&self.inner.peer_routes).insert(
            peer.to_string(),
            PeerRoute {
                primary_id: primary.to_string(),
                agent_type,
                model,
            },
        );
        lock_unpoisoned(&self.inner.active_backend_by_primary)
            .insert(primary.to_string(), peer.to_string());
    }

    /// Removes all peer routes and active turn metadata associated with `primary_id`.
    /// Returns the unregistered peer session IDs.
    pub fn unregister_primary_peers(&self, primary_id: &str) -> Vec<String> {
        let primary = primary_id.trim();
        let mut removed = Vec::new();
        lock_unpoisoned(&self.inner.peer_routes).retain(|peer_id, route| {
            if route.primary_id == primary {
                removed.push(peer_id.clone());
                false
            } else {
                true
            }
        });
        lock_unpoisoned(&self.inner.active_backend_by_primary).remove(primary);
        lock_unpoisoned(&self.inner.active_turn_meta_by_primary).remove(primary);
        lock_unpoisoned(&self.inner.pending_peer_startups).remove(primary);
        lock_unpoisoned(&self.inner.cancelled_peer_startups).remove(primary);
        removed
    }

    /// Records the active backend/agent/model metadata for `primary_id`'s current turn.
    pub fn set_active_turn_meta(&self, primary_id: &str, meta: ActiveTurnMeta) {
        let primary = primary_id.trim();
        if primary.is_empty() {
            return;
        }
        lock_unpoisoned(&self.inner.active_backend_by_primary)
            .insert(primary.to_string(), meta.backend_session_id.clone());
        lock_unpoisoned(&self.inner.active_turn_meta_by_primary).insert(primary.to_string(), meta);
    }

    /// Clears the active backend and turn metadata for `primary_id`.
    pub fn clear_active_turn_meta(&self, primary_id: &str) {
        let primary = primary_id.trim();
        lock_unpoisoned(&self.inner.active_backend_by_primary).remove(primary);
        lock_unpoisoned(&self.inner.active_turn_meta_by_primary).remove(primary);
    }

    /// Marks a lazy peer startup as in-flight for `primary_id`, preventing concurrent startups.
    pub fn begin_peer_startup(&self, primary_id: &str) -> Result<(), CoreError> {
        let primary = primary_id.trim();
        let mut pending = lock_unpoisoned(&self.inner.pending_peer_startups);
        if !pending.insert(primary.to_string()) {
            return Err(CoreError::Acp(format!(
                "peer startup already in progress for session `{primary}`"
            )));
        }
        lock_unpoisoned(&self.inner.cancelled_peer_startups).remove(primary);
        Ok(())
    }

    /// Completes a lazy peer startup for `primary_id` and returns `true` if cancellation was requested.
    pub fn finish_peer_startup(&self, primary_id: &str) -> bool {
        let primary = primary_id.trim();
        lock_unpoisoned(&self.inner.pending_peer_startups).remove(primary);
        lock_unpoisoned(&self.inner.cancelled_peer_startups).remove(primary)
    }

    /// Emits a synthetic event through the same persistence and subscriber pipeline as manager events.
    pub fn emit_synthetic_event(&self, event: AcpEvent) {
        self.inner.handle_forwarded_event(event);
    }

    /// Cancels the active turn for `session_id`, routing to the owning agent manager.
    pub fn cancel_session(&self, session_id: &str) -> Result<(), CoreError> {
        let sid = session_id.trim();
        if lock_unpoisoned(&self.inner.pending_peer_startups).contains(sid) {
            lock_unpoisoned(&self.inner.cancelled_peer_startups).insert(sid.to_string());
            return Ok(());
        }
        let target_sid = lock_unpoisoned(&self.inner.active_backend_by_primary)
            .get(sid)
            .cloned()
            .unwrap_or_else(|| sid.to_string());
        if target_sid.starts_with(CODEX_SESSION_PREFIX) {
            let Some(mgr) = &self.inner.codex else {
                return Err(CoreError::Acp(format!(
                    "agent for session `{target_sid}` is not enabled"
                )));
            };
            return mgr.cancel_session(&target_sid);
        }
        let Some(mgr) = self.manager_for_session(&target_sid) else {
            return Err(CoreError::Acp(format!(
                "agent for session `{target_sid}` is not enabled"
            )));
        };
        mgr.cancel_session(&target_sid)
    }

    /// Resolves a pending permission on whichever manager owns it.
    pub fn decide_permission(&self, perm_id: &str, allow: bool) -> Result<(), CoreError> {
        for mgr in self.managers() {
            if mgr.owns_permission(perm_id) {
                return mgr.decide_permission(perm_id, allow);
            }
        }
        if let Some(codex) = &self.inner.codex
            && codex.owns_permission(perm_id)
        {
            return codex.decide_permission(perm_id, allow);
        }
        // Preserve the standard "not found" error from the primary manager.
        self.inner.antigravity.decide_permission(perm_id, allow)
    }

    /// Invalidates an idle session on the owning manager.
    pub fn invalidate_idle_session(&self, session_id: &str) -> Result<(), CoreError> {
        if session_id.trim().starts_with(CODEX_SESSION_PREFIX) {
            let Some(mgr) = &self.inner.codex else {
                return Ok(());
            };
            return mgr.invalidate_idle_session(session_id);
        }
        let Some(mgr) = self.manager_for_session(session_id) else {
            return Ok(());
        };
        mgr.invalidate_idle_session(session_id)
    }

    /// Sweeps queued permissions across all enabled managers.
    pub fn sweep_auto_approve_pending(
        &self,
        cfg: &AutoApproveConfig,
        session_projects: &HashMap<String, String>,
    ) -> usize {
        let acp: usize = self
            .managers()
            .iter()
            .map(|mgr| mgr.sweep_auto_approve_pending(cfg, session_projects))
            .sum();
        let codex = self
            .inner
            .codex
            .as_ref()
            .map(|mgr| mgr.sweep_auto_approve_pending(cfg, session_projects))
            .unwrap_or(0);
        acp + codex
    }

    /// Returns a snapshot of the per-agent model catalog.
    pub fn models_catalog(&self) -> AgentModelCatalog {
        lock_unpoisoned(&self.inner.models_catalog).clone()
    }

    /// Seeds empty per-agent slices in the runtime catalog from cached `state.db` data.
    pub fn seed_models_catalog(&self, cached: AgentModelCatalog) {
        let mut catalog = lock_unpoisoned(&self.inner.models_catalog);
        catalog.seed_missing_from(cached);
        let updated_at_ms = catalog.updated_at_ms;
        let mut statuses = lock_unpoisoned(&self.inner.discovery_statuses);
        for status in statuses.iter_mut() {
            if status.source == ModelDiscoverySource::None
                && !catalog.models_for(&status.agent_type).is_empty()
            {
                status.source = ModelDiscoverySource::Cached;
                if status.updated_at_ms.is_none() {
                    status.updated_at_ms = updated_at_ms;
                }
            }
        }
    }

    /// Returns a snapshot of the latest per-agent binary and model discovery statuses.
    pub fn discovery_statuses(&self) -> Vec<AgentDiscoveryStatus> {
        lock_unpoisoned(&self.inner.discovery_statuses).clone()
    }

    /// Runs model discovery for a single agent, preserving prior cached entries on failure.
    pub fn refresh_models_for_agent(
        &self,
        agent: &AgentType,
        probe_workspace: Option<&str>,
    ) -> RefreshModelsResult {
        self.refresh_models_with_options(probe_workspace, Some(agent), None)
    }

    /// Runs model discovery across enabled agents (or a single `target_agent`), preserving
    /// prior cached entries on failure, recording per-agent error/source statuses, and
    /// tombstoning any Antigravity ACP `session/new` probe id in `state.db`.
    pub fn refresh_models_with_options(
        &self,
        probe_workspace: Option<&str>,
        target_agent: Option<&AgentType>,
        enabled_agents: Option<&HashSet<AgentType>>,
    ) -> RefreshModelsResult {
        let _guard = lock_unpoisoned(&self.inner.model_refresh_mu);
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return RefreshModelsResult {
                catalog: self.models_catalog(),
                statuses: self.discovery_statuses(),
            };
        }

        let should_probe = |agent: &AgentType| -> bool {
            if let Some(target) = target_agent {
                return target == agent;
            }
            enabled_agents.is_none_or(|set| set.contains(agent))
        };

        let probe_ag = should_probe(&AgentType::Antigravity);
        let probe_cline = should_probe(&AgentType::Cline);
        let probe_cursor = should_probe(&AgentType::Cursor);
        let probe_devin = should_probe(&AgentType::Devin);
        let probe_opencode = should_probe(&AgentType::OpenCode);
        let probe_codex = should_probe(&AgentType::Codex);

        let ag = probe_ag.then(|| Arc::clone(&self.inner.antigravity));
        let cline = probe_cline.then(|| self.inner.cline.clone()).flatten();
        let cursor = probe_cursor.then(|| self.inner.cursor.clone()).flatten();
        let devin = probe_devin.then(|| self.inner.devin.clone()).flatten();
        let opencode = probe_opencode
            .then(|| self.inner.opencode.clone())
            .flatten();
        let codex = probe_codex.then(|| self.inner.codex.clone()).flatten();

        let (ag_res, cline_res, cursor_res, devin_res, opencode_res, codex_res) =
            thread::scope(|scope| {
                let ag_h = ag
                    .map(|mgr| scope.spawn(move || mgr.discover_models_detailed(probe_workspace)));
                let cline_h = cline
                    .map(|mgr| scope.spawn(move || mgr.discover_models_detailed(probe_workspace)));
                let cursor_h = cursor
                    .map(|mgr| scope.spawn(move || mgr.discover_models_detailed(probe_workspace)));
                let devin_h = devin
                    .map(|mgr| scope.spawn(move || mgr.discover_models_detailed(probe_workspace)));
                let opencode_h = opencode
                    .map(|mgr| scope.spawn(move || mgr.discover_models_detailed(probe_workspace)));
                let codex_h = codex.map(|mgr| scope.spawn(move || mgr.discover_models_detailed()));

                (
                    ag_h.map(|h| {
                        h.join().unwrap_or_else(|_| {
                            Err(CoreError::Acp("discovery thread panicked".to_string()))
                        })
                    }),
                    cline_h.map(|h| {
                        h.join().unwrap_or_else(|_| {
                            Err(CoreError::Acp("discovery thread panicked".to_string()))
                        })
                    }),
                    cursor_h.map(|h| {
                        h.join().unwrap_or_else(|_| {
                            Err(CoreError::Acp("discovery thread panicked".to_string()))
                        })
                    }),
                    devin_h.map(|h| {
                        h.join().unwrap_or_else(|_| {
                            Err(CoreError::Acp("discovery thread panicked".to_string()))
                        })
                    }),
                    opencode_h.map(|h| {
                        h.join().unwrap_or_else(|_| {
                            Err(CoreError::Acp("discovery thread panicked".to_string()))
                        })
                    }),
                    codex_h.map(|h| {
                        h.join().unwrap_or_else(|_| {
                            Err(CoreError::Acp("discovery thread panicked".to_string()))
                        })
                    }),
                )
            });

        let now_ms = now_epoch_ms();
        let mut probed_ag_sid: Option<String> = None;
        let mut changed_events: Vec<AcpEvent> = Vec::new();
        let (catalog_snapshot, statuses_snapshot) = {
            let mut catalog = lock_unpoisoned(&self.inner.models_catalog);
            let mut statuses = lock_unpoisoned(&self.inner.discovery_statuses);

            let update_status = |statuses: &mut Vec<AgentDiscoveryStatus>,
                                 agent: &AgentType,
                                 source: Option<ModelDiscoverySource>,
                                 err: Option<String>,
                                 has_cached: bool| {
                if let Some(st) = statuses.iter_mut().find(|s| &s.agent_type == agent) {
                    if let Some(src) = source {
                        st.source = src;
                        st.last_error = None;
                        st.updated_at_ms = Some(now_ms);
                    } else {
                        st.last_error = err;
                        if has_cached && st.source == ModelDiscoverySource::None {
                            st.source = ModelDiscoverySource::Cached;
                        } else if !has_cached {
                            st.source = ModelDiscoverySource::None;
                        }
                    }
                }
            };

            if probe_ag && let Some(res) = ag_res {
                match res {
                    Ok((models, src, sid)) if !models.is_empty() => {
                        if src == ModelDiscoverySource::AcpSessionProbe {
                            probed_ag_sid = sid;
                        }
                        if catalog.merge_models_for(&AgentType::Antigravity, models, Some(now_ms)) {
                            let updated = catalog.models_for(&AgentType::Antigravity).to_vec();
                            let current_model_id =
                                catalog.default_model_id_for(&AgentType::Antigravity);
                            changed_events.push(AcpEvent::ModelsDiscovered {
                                agent_type: Some(AgentType::Antigravity),
                                session_id: None,
                                models: updated,
                                current_model_id,
                            });
                        }
                        update_status(
                            &mut statuses,
                            &AgentType::Antigravity,
                            Some(src),
                            None,
                            true,
                        );
                    }
                    Ok((_, src, sid)) => {
                        if src == ModelDiscoverySource::AcpSessionProbe {
                            probed_ag_sid = sid;
                        }
                        let has_cached = !catalog.models_for(&AgentType::Antigravity).is_empty();
                        update_status(
                            &mut statuses,
                            &AgentType::Antigravity,
                            None,
                            Some("No models returned".to_string()),
                            has_cached,
                        );
                    }
                    Err(err) => {
                        let has_cached = !catalog.models_for(&AgentType::Antigravity).is_empty();
                        update_status(
                            &mut statuses,
                            &AgentType::Antigravity,
                            None,
                            Some(err.to_string()),
                            has_cached,
                        );
                    }
                }
            }

            for (agent, was_probed, opt_res) in [
                (AgentType::Cline, probe_cline, cline_res),
                (AgentType::Cursor, probe_cursor, cursor_res),
                (AgentType::Devin, probe_devin, devin_res),
                (AgentType::OpenCode, probe_opencode, opencode_res),
            ] {
                if !was_probed {
                    continue;
                }
                let Some(res) = opt_res else {
                    let has_cached = !catalog.models_for(&agent).is_empty();
                    update_status(
                        &mut statuses,
                        &agent,
                        None,
                        Some("Agent manager is not enabled".to_string()),
                        has_cached,
                    );
                    continue;
                };
                match res {
                    Ok((models, src, _sid)) if !models.is_empty() => {
                        if catalog.set_models_for(&agent, models, None, Some(now_ms)) {
                            let updated = catalog.models_for(&agent).to_vec();
                            let current_model_id = catalog.default_model_id_for(&agent);
                            changed_events.push(AcpEvent::ModelsDiscovered {
                                agent_type: Some(agent.clone()),
                                session_id: None,
                                models: updated,
                                current_model_id,
                            });
                        }
                        update_status(&mut statuses, &agent, Some(src), None, true);
                    }
                    Ok(_) => {
                        let has_cached = !catalog.models_for(&agent).is_empty();
                        update_status(
                            &mut statuses,
                            &agent,
                            None,
                            Some("No models returned".to_string()),
                            has_cached,
                        );
                    }
                    Err(err) => {
                        let has_cached = !catalog.models_for(&agent).is_empty();
                        update_status(
                            &mut statuses,
                            &agent,
                            None,
                            Some(err.to_string()),
                            has_cached,
                        );
                    }
                }
            }

            if probe_codex {
                match codex_res {
                    Some(Ok((models, src))) if !models.is_empty() => {
                        if catalog.set_models_for(&AgentType::Codex, models, None, Some(now_ms)) {
                            let updated = catalog.models_for(&AgentType::Codex).to_vec();
                            let current_model_id = catalog.default_model_id_for(&AgentType::Codex);
                            changed_events.push(AcpEvent::ModelsDiscovered {
                                agent_type: Some(AgentType::Codex),
                                session_id: None,
                                models: updated,
                                current_model_id,
                            });
                        }
                        update_status(&mut statuses, &AgentType::Codex, Some(src), None, true);
                    }
                    Some(Ok(_)) => {
                        let has_cached = !catalog.models_for(&AgentType::Codex).is_empty();
                        update_status(
                            &mut statuses,
                            &AgentType::Codex,
                            None,
                            Some("No models returned".to_string()),
                            has_cached,
                        );
                    }
                    Some(Err(err)) => {
                        let has_cached = !catalog.models_for(&AgentType::Codex).is_empty();
                        update_status(
                            &mut statuses,
                            &AgentType::Codex,
                            None,
                            Some(err.to_string()),
                            has_cached,
                        );
                    }
                    None => {
                        let has_cached = !catalog.models_for(&AgentType::Codex).is_empty();
                        update_status(
                            &mut statuses,
                            &AgentType::Codex,
                            None,
                            Some("Codex manager is not enabled".to_string()),
                            has_cached,
                        );
                    }
                }
            }

            (catalog.clone(), statuses.clone())
        };

        if let Some(sid) = probed_ag_sid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Some(store) = lock_unpoisoned(&self.inner.settings_store).clone()
        {
            let payload = format!(r#"{{"deletedAt":{now_ms}}}"#);
            if let Err(err) = store.set_kv("deleted_session", sid, &payload) {
                eprintln!(
                    "[agent-desk] warning: failed to tombstone Antigravity probe session {sid}: {err}"
                );
            }
        }

        for ev in changed_events {
            self.inner.emit_event(ev);
        }
        RefreshModelsResult {
            catalog: catalog_snapshot,
            statuses: statuses_snapshot,
        }
    }

    /// Runs model discovery concurrently across all enabled agents, preserving prior
    /// cached entries for any agent whose refresh fails or returns empty, and emits
    /// `ModelsDiscovered` for each agent whose catalog changed.
    pub fn refresh_models(&self, probe_workspace: Option<&str>) -> AgentModelCatalog {
        self.refresh_models_with_options(probe_workspace, None, None)
            .catalog
    }

    /// Shuts down all managers, joins fan-in workers, and closes subscribers.
    pub fn shutdown(&self) {
        if self.inner.shutting_down.swap(true, Ordering::AcqRel) {
            return;
        }
        for mgr in self.managers() {
            mgr.shutdown();
        }
        if let Some(codex) = &self.inner.codex {
            codex.shutdown();
        }
        let handles = std::mem::take(&mut *lock_unpoisoned(&self.inner.forwarders));
        let current_tid = thread::current().id();
        for handle in handles {
            if handle.thread().id() != current_tid {
                let _ = handle.join();
            }
        }
        lock_unpoisoned(&self.inner.subscribers).clear();
    }
}

impl Drop for AgentRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn spawn_forwarder(inner: Weak<RuntimeInner>, rx: mpsc::Receiver<AcpEvent>) -> JoinHandle<()> {
    thread::Builder::new()
        .name("agent-runtime-fan-in".to_string())
        .spawn(move || {
            while let Ok(event) = rx.recv() {
                let Some(inner) = inner.upgrade() else {
                    break;
                };
                inner.handle_forwarded_event(event);
            }
        })
        .unwrap_or_else(|_| thread::spawn(|| {}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::{AcpStarter, AcpTransport};
    use crate::models::CoreError;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    struct FailingStarter {
        calls: Mutex<Vec<(String, Vec<String>)>>,
    }

    impl FailingStarter {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
            })
        }
        fn calls(&self) -> Vec<(String, Vec<String>)> {
            lock_unpoisoned(&self.calls).clone()
        }
    }

    impl AcpStarter for FailingStarter {
        fn start(&self, binary: &str, args: &[String]) -> Result<AcpTransport, CoreError> {
            lock_unpoisoned(&self.calls).push((binary.to_string(), args.to_vec()));
            Err(CoreError::Acp("simulated spawn failure".to_string()))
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
                "agent_desk_runtime_{label}_{}_{unique}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp dir");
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

    fn antigravity_cfg(starter: Arc<FailingStarter>) -> AcpConfig {
        AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: true,
            starter,
            agent_type: AgentType::Antigravity,
        }
    }

    fn cline_cfg(starter: Arc<FailingStarter>) -> AcpConfig {
        AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-cline")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter,
            agent_type: AgentType::Cline,
        }
    }

    fn cursor_cfg(starter: Arc<FailingStarter>) -> AcpConfig {
        AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/grok")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter,
            agent_type: AgentType::Cursor,
        }
    }

    fn devin_cfg(starter: Arc<FailingStarter>) -> AcpConfig {
        AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-devin")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter,
            agent_type: AgentType::Devin,
        }
    }

    fn opencode_cfg(starter: Arc<FailingStarter>) -> AcpConfig {
        AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-opencode")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter,
            agent_type: AgentType::OpenCode,
        }
    }

    fn codex_cfg(starter: Arc<FailingStarter>) -> crate::codex::CodexConfig {
        crate::codex::CodexConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-codex")),
            starter,
            decision_timeout: Duration::from_secs(5),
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
                panic!("timed out waiting for event; collected: {collected:?}");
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

    #[test]
    fn from_configs_routes_start_session_to_each_agent_and_fans_in_failed_events() {
        let temp = TempDir::new("route-start");
        let ag_starter = FailingStarter::new();
        let cline_starter = FailingStarter::new();
        let (runtime, rx) = AgentRuntime::from_configs(
            antigravity_cfg(ag_starter.clone()),
            Some(cline_cfg(cline_starter.clone())),
            None,
        );
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();

        runtime
            .start_session_for_agent(
                AgentType::Cline,
                ws.to_string_lossy().to_string(),
                "hello cline".to_string(),
                StartSessionOptions::default(),
            )
            .expect("dispatch accepted");

        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        });
        match &events[0] {
            AcpEvent::SessionCreateFailed { error, .. } => {
                assert!(error.contains("simulated spawn failure"), "{error}");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        // Cline starter was used with `--acp`.
        let calls = cline_starter.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "fake-cline");
        assert_eq!(calls[0].1, vec!["--acp".to_string()]);
        assert!(ag_starter.calls().is_empty());

        // Antigravity default facade uses the Antigravity starter and its args.
        runtime
            .start_session(ws.to_string_lossy().to_string(), "hi agy".to_string())
            .expect("dispatch accepted");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        });
        assert!(matches!(&events[0], AcpEvent::SessionCreateFailed { .. }));
        assert_eq!(ag_starter.calls().len(), 1);
        assert_eq!(ag_starter.calls()[0].0, "fake-agy");

        // Unsupported agent errors clearly.
        let err = runtime
            .start_session_for_agent(
                AgentType::Codex,
                ws.to_string_lossy().to_string(),
                "hi".to_string(),
                StartSessionOptions::default(),
            )
            .expect_err("unsupported agent");
        assert!(err.to_string().contains("not enabled"));

        runtime.shutdown();
        // subscribe() after shutdown yields a closed receiver.
        assert!(runtime.subscribe().recv().is_err());
    }

    #[test]
    fn cancel_and_permission_route_to_owning_manager_and_shutdown_closes_both() {
        let ag_starter = FailingStarter::new();
        let cline_starter = FailingStarter::new();
        let (runtime, rx) = AgentRuntime::from_configs(
            antigravity_cfg(ag_starter),
            Some(cline_cfg(cline_starter)),
            None,
        );

        // No active turn: both managers accept cancel on their own session ids.
        runtime.cancel_session("agy-1").expect("antigravity cancel");
        runtime.cancel_session("cline-abc").expect("cline cancel");

        // No pending permission: decide_permission returns the standard not-found error.
        let err = runtime
            .decide_permission("perm-missing", true)
            .expect_err("not found");
        assert!(err.to_string().contains("not found"));

        let other_rx = runtime.subscribe();
        runtime.shutdown();

        // Both fan-in forwarders stopped and all subscribers closed.
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_err());
        assert!(other_rx.recv_timeout(Duration::from_secs(2)).is_err());
    }

    #[test]
    fn from_all_configs_routes_start_for_cursor_and_devin() {
        let temp = TempDir::new("route-cd");
        let ag_starter = FailingStarter::new();
        let cursor_starter = FailingStarter::new();
        let devin_starter = FailingStarter::new();
        let (runtime, rx) = AgentRuntime::from_all_configs(
            antigravity_cfg(ag_starter.clone()),
            None,
            Some(cursor_cfg(cursor_starter.clone())),
            Some(devin_cfg(devin_starter.clone())),
            None,
            None,
            None,
        );
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_str = ws.to_string_lossy().to_string();

        for (agent, starter, binary, args) in [
            (
                AgentType::Cursor,
                cursor_starter.clone(),
                "/fake/grok",
                vec!["agent".to_string(), "stdio".to_string()],
            ),
            (
                AgentType::Devin,
                devin_starter.clone(),
                "fake-devin",
                vec![
                    "acp".to_string(),
                    "--process-model".to_string(),
                    "in-process".to_string(),
                ],
            ),
        ] {
            runtime
                .start_session_for_agent(
                    agent,
                    ws_str.clone(),
                    "hello".to_string(),
                    StartSessionOptions::default(),
                )
                .expect("dispatch accepted");
            let events = recv_until(&rx, Duration::from_secs(3), |ev| {
                matches!(ev, AcpEvent::SessionCreateFailed { .. })
            });
            assert!(matches!(&events[0], AcpEvent::SessionCreateFailed { .. }));
            let calls = starter.calls();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, binary);
            assert_eq!(calls[0].1, args);
        }
        assert!(ag_starter.calls().is_empty());
        runtime.shutdown();
    }

    #[test]
    fn cancel_routes_for_all_six_agents_and_disabled_errors() {
        let (runtime, rx) = AgentRuntime::from_all_configs(
            antigravity_cfg(FailingStarter::new()),
            Some(cline_cfg(FailingStarter::new())),
            Some(cursor_cfg(FailingStarter::new())),
            Some(devin_cfg(FailingStarter::new())),
            Some(opencode_cfg(FailingStarter::new())),
            Some(codex_cfg(FailingStarter::new())),
            None,
        );
        runtime.cancel_session("agy-1").expect("antigravity cancel");
        runtime.cancel_session("cline-abc").expect("cline cancel");
        runtime.cancel_session("cursor-abc").expect("cursor cancel");
        runtime.cancel_session("devin-abc").expect("devin cancel");
        runtime
            .cancel_session("opencode-abc")
            .expect("opencode cancel");
        runtime.cancel_session("codex-abc").expect("codex cancel");
        assert!(runtime.manager_for(&AgentType::Cursor).is_some());
        assert!(runtime.manager_for(&AgentType::Devin).is_some());
        assert!(runtime.manager_for(&AgentType::OpenCode).is_some());
        assert!(runtime.has_agent(&AgentType::Codex));
        runtime.shutdown();
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_err());

        // Two-agent runtime keeps Cursor/Devin/OpenCode/Codex disabled.
        let (legacy, _rx) = AgentRuntime::from_configs(
            antigravity_cfg(FailingStarter::new()),
            Some(cline_cfg(FailingStarter::new())),
            None,
        );
        let err = legacy
            .cancel_session("cursor-abc")
            .expect_err("cursor not enabled");
        assert!(err.to_string().contains("not enabled"));
        let err = legacy
            .cancel_session("devin-abc")
            .expect_err("devin not enabled");
        assert!(err.to_string().contains("not enabled"));
        let err = legacy
            .cancel_session("opencode-abc")
            .expect_err("opencode not enabled");
        assert!(err.to_string().contains("not enabled"));
        let err = legacy
            .cancel_session("codex-abc")
            .expect_err("codex not enabled");
        assert!(err.to_string().contains("not enabled"));
        let err = legacy
            .start_session_for_agent(
                AgentType::Cursor,
                "/tmp".to_string(),
                "hi".to_string(),
                StartSessionOptions::default(),
            )
            .expect_err("cursor not enabled");
        assert!(err.to_string().contains("not enabled"));
        let err = legacy
            .start_session_for_agent(
                AgentType::Codex,
                "/tmp".to_string(),
                "hi".to_string(),
                StartSessionOptions::default(),
            )
            .expect_err("codex not enabled");
        assert!(err.to_string().contains("not enabled"));
        assert!(!legacy.has_agent(&AgentType::Codex));
        legacy.shutdown();
    }

    #[test]
    fn from_all_configs_routes_start_for_codex() {
        let temp = TempDir::new("route-codex");
        let ag_starter = FailingStarter::new();
        let codex_starter = FailingStarter::new();
        let (runtime, rx) = AgentRuntime::from_all_configs(
            antigravity_cfg(ag_starter.clone()),
            None,
            None,
            None,
            None,
            Some(codex_cfg(codex_starter.clone())),
            None,
        );
        assert!(runtime.has_agent(&AgentType::Codex));
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        runtime
            .start_session_for_agent(
                AgentType::Codex,
                ws.to_string_lossy().to_string(),
                "hello codex".to_string(),
                StartSessionOptions::default(),
            )
            .expect("dispatch accepted");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        });
        match &events[0] {
            AcpEvent::SessionCreateFailed { error, .. } => {
                assert!(error.contains("simulated spawn failure"), "{error}");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        let calls = codex_starter.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "fake-codex");
        assert_eq!(
            calls[0].1,
            vec!["app-server".to_string(), "--stdio".to_string()]
        );
        assert!(ag_starter.calls().is_empty());
        runtime.shutdown();
    }

    #[test]
    fn from_all_configs_routes_start_for_opencode() {
        let temp = TempDir::new("route-oc");
        let ag_starter = FailingStarter::new();
        let opencode_starter = FailingStarter::new();
        let (runtime, rx) = AgentRuntime::from_all_configs(
            antigravity_cfg(ag_starter.clone()),
            None,
            None,
            None,
            Some(opencode_cfg(opencode_starter.clone())),
            None,
            None,
        );
        let ws = temp.path().join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        runtime
            .start_session_for_agent(
                AgentType::OpenCode,
                ws.to_string_lossy().to_string(),
                "hello opencode".to_string(),
                StartSessionOptions::default(),
            )
            .expect("dispatch accepted");
        let events = recv_until(&rx, Duration::from_secs(3), |ev| {
            matches!(ev, AcpEvent::SessionCreateFailed { .. })
        });
        assert!(matches!(&events[0], AcpEvent::SessionCreateFailed { .. }));
        let calls = opencode_starter.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "fake-opencode");
        assert_eq!(calls[0].1, vec!["acp".to_string()]);
        assert!(ag_starter.calls().is_empty());
        runtime.shutdown();
    }

    #[test]
    fn from_manager_wraps_existing_antigravity_only_runtime() {
        let temp = TempDir::new("from-manager");
        let starter = FailingStarter::new();
        let (mgr, _rx) = AcpManager::new(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: true,
            starter,
            agent_type: AgentType::Antigravity,
        });
        let (runtime, rx) = AgentRuntime::from_manager(Arc::new(mgr));
        let ws = temp.path().join("p");
        runtime
            .start_session(ws.to_string_lossy().to_string(), "hi".to_string())
            .unwrap();
        let ev = rx.recv_timeout(Duration::from_secs(3)).expect("event");
        assert!(matches!(ev, AcpEvent::SessionCreateFailed { .. }));
        // Cline is not enabled.
        let err = runtime
            .cancel_session("cline-abc")
            .expect_err("cline not enabled");
        assert!(err.to_string().contains("not enabled"));
        runtime.shutdown();
    }

    #[test]
    fn refresh_models_preserves_cached_slices_and_emits_agent_typed_events() {
        use crate::acp::AgentModelInfo;
        use std::collections::VecDeque;
        use std::io::{self, BufRead, BufReader, Read, Write};
        use std::sync::Condvar;

        struct PipeBuf {
            buf: VecDeque<u8>,
            closed: bool,
        }
        #[derive(Clone)]
        struct PipeEnd(Arc<(Mutex<PipeBuf>, Condvar)>);
        impl PipeEnd {
            fn pair() -> (Self, Self) {
                let shared = Arc::new((
                    Mutex::new(PipeBuf {
                        buf: VecDeque::new(),
                        closed: false,
                    }),
                    Condvar::new(),
                ));
                (Self(shared.clone()), Self(shared))
            }
        }
        impl Read for PipeEnd {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                let (m, cv) = &*self.0;
                let mut st = m.lock().unwrap();
                while st.buf.is_empty() && !st.closed {
                    st = cv.wait(st).unwrap();
                }
                let mut n = 0;
                while n < out.len() {
                    let Some(b) = st.buf.pop_front() else {
                        break;
                    };
                    out[n] = b;
                    n += 1;
                }
                Ok(n)
            }
        }
        impl Write for PipeEnd {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                let (m, cv) = &*self.0;
                let mut st = m.lock().unwrap();
                if st.closed {
                    return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
                }
                st.buf.extend(data);
                cv.notify_all();
                Ok(data.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        impl Drop for PipeEnd {
            fn drop(&mut self) {
                let (m, cv) = &*self.0;
                m.lock().unwrap().closed = true;
                cv.notify_all();
            }
        }

        struct ScriptedStarter {
            kind: &'static str,
        }
        impl AcpStarter for ScriptedStarter {
            fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
                let (c2s_r, c2s_w) = PipeEnd::pair();
                let (s2c_r, mut s2c_w) = PipeEnd::pair();
                let c2s_ctrl = c2s_w.0.clone();
                let s2c_ctrl = s2c_w.0.clone();
                let kind = self.kind;
                let handle = thread::spawn(move || {
                    let mut reader = BufReader::new(c2s_r);
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        let Ok(val) = serde_json::from_str::<serde_json::Value>(&line) else {
                            line.clear();
                            continue;
                        };
                        line.clear();
                        let method = val.get("method").and_then(|v| v.as_str()).unwrap_or("");
                        let Some(id) = val.get("id").cloned() else {
                            continue;
                        };
                        let resp = match (kind, method) {
                            (_, "initialize") => serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "protocolVersion": 1 }
                            }),
                            ("cursor", "cursor/list_available_models") => serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "models": [
                                        { "value": "default", "name": "Auto" },
                                        { "value": "grok-4", "name": "Grok 4" }
                                    ]
                                }
                            }),
                            ("codex", "model/list") => serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "data": [
                                        { "model": "gpt-5-codex", "displayName": "GPT-5 Codex", "isDefault": true }
                                    ]
                                }
                            }),
                            _ => serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32000, "message": "boom" }
                            }),
                        };
                        let mut raw = serde_json::to_vec(&resp).unwrap();
                        raw.push(b'\n');
                        if s2c_w.write_all(&raw).is_err() {
                            break;
                        }
                    }
                });
                Ok(AcpTransport {
                    stdin: Box::new(c2s_w),
                    stdout: Box::new(s2c_r),
                    stderr: None,
                    pid: None,
                    shutdown: Box::new(move || {
                        for ctrl in [c2s_ctrl, s2c_ctrl] {
                            let (m, cv) = &*ctrl;
                            m.lock().unwrap().closed = true;
                            cv.notify_all();
                        }
                        let _ = handle.join();
                    }),
                })
            }
        }

        let (runtime, rx) = AgentRuntime::from_all_configs(
            AcpConfig {
                home_dir: None,
                binary_path: None,
                app_data_dir: "antigravity".to_string(),
                disable_sandbox: true,
                starter: FailingStarter::new(),
                agent_type: AgentType::Antigravity,
            },
            Some(AcpConfig {
                home_dir: None,
                binary_path: Some(PathBuf::from("fake-cline")),
                app_data_dir: String::new(),
                disable_sandbox: true,
                starter: FailingStarter::new(),
                agent_type: AgentType::Cline,
            }),
            Some(AcpConfig {
                home_dir: None,
                binary_path: Some(PathBuf::from("fake-grok")),
                app_data_dir: String::new(),
                disable_sandbox: true,
                starter: Arc::new(ScriptedStarter { kind: "cursor" }),
                agent_type: AgentType::Cursor,
            }),
            None,
            None,
            Some(crate::codex::CodexConfig {
                home_dir: None,
                binary_path: Some(PathBuf::from("fake-codex")),
                starter: Arc::new(ScriptedStarter { kind: "codex" }),
                decision_timeout: Duration::from_secs(5),
            }),
            None,
        );

        let mut seed = AgentModelCatalog::default();
        seed.set_models_for(
            &AgentType::Antigravity,
            vec![AgentModelInfo {
                id: "agy-1".to_string(),
                name: "AGY 1".to_string(),
                provider: String::new(),
                is_default: true,
            }],
            None,
            Some(10),
        );
        seed.set_models_for(
            &AgentType::Cline,
            vec![AgentModelInfo {
                id: "cline-cached".to_string(),
                name: "Cline Cached".to_string(),
                provider: String::new(),
                is_default: true,
            }],
            None,
            Some(10),
        );
        runtime.seed_models_catalog(seed);

        let catalog = runtime.refresh_models(Some("/tmp/ws"));
        assert_eq!(catalog.antigravity.len(), 1);
        assert_eq!(catalog.antigravity[0].id, "agy-1");
        assert_eq!(catalog.cline.len(), 1);
        assert_eq!(catalog.cline[0].id, "cline-cached");
        assert_eq!(catalog.cursor.len(), 2);
        assert_eq!(catalog.cursor[0].id, "default");
        assert_eq!(catalog.codex.len(), 1);
        assert_eq!(catalog.codex[0].id, "gpt-5-codex");

        let mut seen_agents = Vec::new();
        while let Ok(ev) = rx.recv_timeout(Duration::from_millis(250)) {
            if let AcpEvent::ModelsDiscovered {
                agent_type: Some(agent),
                models,
                ..
            } = ev
                && !models.is_empty()
            {
                seen_agents.push(agent);
            }
        }
        assert!(seen_agents.contains(&AgentType::Cursor));
        assert!(seen_agents.contains(&AgentType::Codex));
        assert!(!seen_agents.contains(&AgentType::Antigravity));
        assert!(!seen_agents.contains(&AgentType::Cline));
        runtime.shutdown();
    }

    #[test]
    fn peer_event_rewriting_persists_once_and_routes_cancel_to_active_peer() {
        use crate::acp::{AcpUpdateKind, PendingPermissionInfo};
        use crate::handoff::{
            SessionAgentMeta, load_multi_agent_messages, save_session_agent_meta,
        };
        use crate::settings_store::SettingsStore;

        let dir = TempDir::new("peer-rewrite");
        let store = Arc::new(SettingsStore::open(dir.path().join("state.db")).unwrap());
        let starter = FailingStarter::new();
        let (runtime, rx) = AgentRuntime::from_all_configs(
            antigravity_cfg(Arc::clone(&starter)),
            None,
            None,
            None,
            None,
            Some(CodexConfig {
                home_dir: None,
                binary_path: Some(PathBuf::from("/fake/codex")),
                starter: Arc::clone(&starter) as Arc<dyn AcpStarter>,
                decision_timeout: Duration::from_secs(5),
            }),
            None,
        );
        runtime.attach_settings_store(Arc::clone(&store));

        let mut meta = SessionAgentMeta {
            primary_backend_agent: Some(AgentType::Antigravity),
            active_agent: Some(AgentType::Codex),
            model: "gpt-5".to_string(),
            updated_at_ms: 100,
            ..SessionAgentMeta::default()
        };
        meta.peer_sessions
            .insert("codex".to_string(), "codex-peer-99".to_string());
        save_session_agent_meta(&store, "agy-primary-99", &meta).unwrap();

        runtime.register_peer_route(
            "codex-peer-99",
            "agy-primary-99",
            AgentType::Codex,
            Some("gpt-5".to_string()),
        );
        runtime.set_active_turn_meta(
            "agy-primary-99",
            ActiveTurnMeta {
                agent_type: AgentType::Codex,
                model: Some("gpt-5".to_string()),
                backend_session_id: "codex-peer-99".to_string(),
            },
        );

        runtime.emit_synthetic_event(AcpEvent::SessionCreated {
            session_id: "codex-peer-99".to_string(),
            workspace_path: "/ws".to_string(),
            project_name: "ws".to_string(),
            prompt: "hello from peer".to_string(),
            attachments: Vec::new(),
        });
        runtime.emit_synthetic_event(AcpEvent::Update {
            session_id: "codex-peer-99".to_string(),
            kind: AcpUpdateKind::AgentMessageChunk,
            text: "chunk-1 ".to_string(),
            tool: None,
        });
        runtime.emit_synthetic_event(AcpEvent::Update {
            session_id: "codex-peer-99".to_string(),
            kind: AcpUpdateKind::AgentMessageChunk,
            text: "chunk-2".to_string(),
            tool: None,
        });
        runtime.emit_synthetic_event(AcpEvent::PermissionRequested(PendingPermissionInfo {
            id: "perm-99".to_string(),
            session_id: "codex-peer-99".to_string(),
            tool_name: "bash".to_string(),
            summary: "ls".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 200,
            questions: Vec::new(),
            parent_session_id: None,
            subagent_name: None,
        }));
        runtime.emit_synthetic_event(AcpEvent::ModelsDiscovered {
            agent_type: None,
            session_id: Some("codex-peer-99".to_string()),
            models: Vec::new(),
            current_model_id: Some("gpt-5.1".to_string()),
        });
        runtime.emit_synthetic_event(AcpEvent::TurnCompleted {
            session_id: "codex-peer-99".to_string(),
            cancelled: false,
            error: None,
        });

        let ev1 = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(
            matches!(ev1, AcpEvent::TurnStarted { ref session_id, .. } if session_id == "agy-primary-99")
        );
        let _ = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let _ = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let ev4 = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(
            matches!(ev4, AcpEvent::PermissionRequested(ref info) if info.session_id == "agy-primary-99")
        );
        let ev5 = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(matches!(
            ev5,
            AcpEvent::ModelsDiscovered {
                agent_type: Some(AgentType::Codex),
                session_id: Some(ref sid),
                ..
            } if sid == "agy-primary-99"
        ));
        let ev6 = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(
            matches!(ev6, AcpEvent::TurnCompleted { ref session_id, .. } if session_id == "agy-primary-99")
        );

        let ledger = load_multi_agent_messages(&store, "agy-primary-99");
        assert_eq!(ledger.len(), 2);
        assert_eq!(ledger[0].role, "user");
        assert_eq!(ledger[0].content, "hello from peer");
        assert_eq!(ledger[0].agent_type, Some(AgentType::Codex));
        assert_eq!(ledger[0].backend_session_id, "codex-peer-99");
        assert_eq!(ledger[1].role, "assistant");
        assert_eq!(ledger[1].content, "chunk-1 chunk-2");

        // Cancel during pending peer startup marks cancellation without error.
        runtime.begin_peer_startup("agy-primary-99").unwrap();
        runtime.cancel_session("agy-primary-99").unwrap();
        assert!(runtime.finish_peer_startup("agy-primary-99"));
        assert!(
            runtime
                .unregister_primary_peers("agy-primary-99")
                .contains(&"codex-peer-99".to_string())
        );
        runtime.shutdown();
    }

    #[test]
    fn refresh_models_with_options_records_errors_preserves_cache_and_tombstones_antigravity_probe()
    {
        use crate::acp::AcpTransport;
        use crate::acp::AgentModelInfo;
        use serde_json::{Value, json};
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;

        struct ProbeAcpStarter;
        impl AcpStarter for ProbeAcpStarter {
            fn start(&self, _bin: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
                let (client_sock, server_sock) =
                    UnixStream::pair().map_err(|e| CoreError::Acp(e.to_string()))?;
                let client_write = client_sock
                    .try_clone()
                    .map_err(|e| CoreError::Acp(e.to_string()))?;
                let server_write = server_sock
                    .try_clone()
                    .map_err(|e| CoreError::Acp(e.to_string()))?;
                thread::spawn(move || {
                    let mut reader = BufReader::new(server_sock);
                    let mut writer = server_write;
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
                                    continue;
                                };
                                let method =
                                    msg.get("method").and_then(Value::as_str).unwrap_or("");
                                let resp = match method {
                                    "initialize" => json!({ "protocolVersion": 1 }),
                                    "session/new" => json!({
                                        "sessionId": "probe-ag-1",
                                        "models": {
                                            "currentModelId": "gemini-4-neon-high",
                                            "availableModels": [
                                                { "modelId": "gemini-4-neon-high", "name": "Gemini Neon (High)" }
                                            ]
                                        }
                                    }),
                                    _ => json!({}),
                                };
                                let payload =
                                    json!({ "jsonrpc": "2.0", "id": msg["id"], "result": resp });
                                if writeln!(writer, "{payload}").is_err() || writer.flush().is_err()
                                {
                                    break;
                                }
                            }
                        }
                    }
                });
                let client_shutdown = client_sock
                    .try_clone()
                    .map_err(|e| CoreError::Acp(e.to_string()))?;
                Ok(AcpTransport {
                    stdin: Box::new(client_write),
                    stdout: Box::new(client_sock),
                    stderr: None,
                    pid: None,
                    shutdown: Box::new(move || {
                        let _ = client_shutdown.shutdown(std::net::Shutdown::Both);
                    }),
                })
            }
        }

        let dir = TempDir::new("refresh-detailed-tombstone");
        let store = Arc::new(SettingsStore::open(dir.path().join("state.db")).unwrap());
        let ag_cfg = AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/nonexistent/fake-agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: true,
            agent_type: AgentType::Antigravity,
            starter: Arc::new(ProbeAcpStarter),
        };
        let (runtime, _rx) =
            AgentRuntime::from_all_configs(ag_cfg, None, None, None, None, None, None);
        runtime.attach_settings_store(Arc::clone(&store));

        // Seed cached Codex models so failing refresh keeps them intact.
        let seed = AgentModelCatalog {
            codex: vec![AgentModelInfo {
                id: "gpt-5-cached".to_string(),
                name: "GPT-5 Cached".to_string(),
                provider: "openai".to_string(),
                is_default: true,
            }],
            ..Default::default()
        };
        runtime.seed_models_catalog(seed);

        let result = runtime.refresh_models_for_agent(&AgentType::Antigravity, Some("/tmp/ws"));
        assert_eq!(result.catalog.antigravity.len(), 1);
        assert_eq!(result.catalog.antigravity[0].id, "gemini-4-neon-high");
        assert_eq!(result.catalog.codex[0].id, "gpt-5-cached");
        let ag_status = result
            .statuses
            .iter()
            .find(|s| s.agent_type == AgentType::Antigravity)
            .expect("ag status");
        assert_eq!(ag_status.source, ModelDiscoverySource::AcpSessionProbe);
        assert!(ag_status.last_error.is_none());
        assert!(
            store
                .get_kv("deleted_session", "probe-ag-1")
                .unwrap()
                .is_some(),
            "Antigravity ACP probe session must be tombstoned"
        );

        let codex_refresh = runtime.refresh_models_for_agent(&AgentType::Codex, Some("/tmp/ws"));
        assert_eq!(codex_refresh.catalog.codex[0].id, "gpt-5-cached");
        let codex_status = codex_refresh
            .statuses
            .iter()
            .find(|s| s.agent_type == AgentType::Codex)
            .expect("codex status");
        assert!(codex_status.last_error.is_some());
        assert_eq!(codex_status.source, ModelDiscoverySource::Cached);

        runtime.shutdown();
    }

    #[test]
    fn runtime_running_process_infos_stop_by_pid_and_reap() {
        struct PidStarter {
            pid: u32,
        }

        impl AcpStarter for PidStarter {
            fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
                use std::io::{BufRead, BufReader, Write};
                let (c2s, s2c) = std::os::unix::net::UnixStream::pair().expect("pair 1");
                let (s2c_out, c2s_in) = std::os::unix::net::UnixStream::pair().expect("pair 2");
                let mut reader = BufReader::new(s2c);
                let mut writer = s2c_out;
                std::thread::spawn(move || {
                    let mut line = String::new();
                    while let Ok(n) = reader.read_line(&mut line) {
                        if n == 0 {
                            break;
                        }
                        if let Ok(msg) = serde_json::from_str::<serde_json::Value>(line.trim()) {
                            let id = msg.get("id").cloned().unwrap_or(serde_json::Value::Null);
                            let resp = match msg.get("method").and_then(|m| m.as_str()) {
                                Some("initialize") => serde_json::json!({ "protocolVersion": 1 }),
                                Some("session/new") | Some("session/load") => {
                                    serde_json::json!({ "sessionId": "s-1" })
                                }
                                Some("session/prompt") => {
                                    serde_json::json!({ "stopReason": "end_turn" })
                                }
                                _ => serde_json::json!({}),
                            };
                            let out = serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": resp
                            });
                            if writeln!(writer, "{out}").is_err() || writer.flush().is_err() {
                                break;
                            }
                        }
                        line.clear();
                    }
                });
                let c2s_shutdown = c2s.try_clone().expect("clone");
                let c2s_in_shutdown = c2s_in.try_clone().expect("clone");
                Ok(AcpTransport {
                    stdin: Box::new(c2s),
                    stdout: Box::new(c2s_in),
                    stderr: None,
                    pid: Some(self.pid),
                    shutdown: Box::new(move || {
                        let _ = c2s_shutdown.shutdown(std::net::Shutdown::Both);
                        let _ = c2s_in_shutdown.shutdown(std::net::Shutdown::Both);
                    }),
                })
            }
        }

        let ag_cfg = AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: true,
            agent_type: AgentType::Antigravity,
            starter: Arc::new(PidStarter { pid: 1001 }),
        };
        let opencode_cfg = AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-opencode")),
            app_data_dir: "opencode".to_string(),
            disable_sandbox: true,
            agent_type: AgentType::OpenCode,
            starter: Arc::new(PidStarter { pid: 1002 }),
        };
        let (runtime, rx) = AgentRuntime::from_all_configs(
            ag_cfg,
            None,
            None,
            None,
            Some(opencode_cfg),
            None,
            None,
        );

        runtime
            .send_prompt("ag-1".to_string(), "/ws".to_string(), "hi".to_string())
            .expect("ag turn");
        while let Ok(ev) = rx.recv_timeout(Duration::from_secs(2)) {
            if let AcpEvent::TurnCompleted {
                session_id, error, ..
            } = ev
            {
                assert!(
                    error.is_none(),
                    "opencode turn failed for {session_id}: {error:?}"
                );
                break;
            }
        }
        runtime
            .send_prompt_for_agent(
                AgentType::OpenCode,
                format!("{OPENCODE_SESSION_PREFIX}1"),
                "/ws".to_string(),
                "hi".to_string(),
                SendPromptOptions::default(),
            )
            .expect("opencode turn");
        while let Ok(ev) = rx.recv_timeout(Duration::from_secs(2)) {
            if let AcpEvent::TurnCompleted {
                session_id, error, ..
            } = ev
            {
                assert!(
                    error.is_none(),
                    "opencode turn failed for {session_id}: {error:?}"
                );
                break;
            }
        }

        let infos = runtime.running_process_infos();
        assert_eq!(infos.len(), 2, "got infos: {infos:?}");
        assert!(
            infos
                .iter()
                .any(|i| i.agent_type == "antigravity" && i.pid == 1001 && i.is_idle)
        );
        assert!(
            infos
                .iter()
                .any(|i| i.agent_type == "opencode" && i.pid == 1002 && i.is_idle)
        );

        assert!(!runtime.stop_idle_process_by_pid(9999).expect("unknown pid"));
        assert!(runtime.stop_idle_process_by_pid(1001).expect("stop 1001"));
        let remaining = runtime.running_process_infos();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].pid, 1002);

        assert_eq!(runtime.reap_idle_processes(Duration::ZERO), 1);
        assert!(runtime.running_process_infos().is_empty());

        runtime.shutdown();
    }
}
