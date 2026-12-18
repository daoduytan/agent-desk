//! Multi-agent runtime facade: owns one [`AcpManager`] per enabled ACP agent,
//! fans their events into one stream, and routes commands by agent/session id.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak, mpsc};
use std::thread::{self, JoinHandle};

use crate::acp::{
    AcpConfig, AcpEvent, AcpManager, SendPromptOptions, StartSessionOptions, SubagentParentResolver,
};
use crate::auto_approve::{AutoApproveConfig, AutoApproveManager};
use crate::codex::{CODEX_SESSION_PREFIX, CodexConfig, CodexManager};
use crate::models::{AgentType, CoreError};

const CLINE_SESSION_PREFIX: &str = "cline-";
const CURSOR_SESSION_PREFIX: &str = "cursor-";
const DEVIN_SESSION_PREFIX: &str = "devin-";
const OPENCODE_SESSION_PREFIX: &str = "opencode-";

struct RuntimeInner {
    antigravity: Arc<AcpManager>,
    cline: Option<Arc<AcpManager>>,
    cursor: Option<Arc<AcpManager>>,
    devin: Option<Arc<AcpManager>>,
    opencode: Option<Arc<AcpManager>>,
    codex: Option<Arc<CodexManager>>,
    subscribers: Mutex<Vec<mpsc::Sender<AcpEvent>>>,
    forwarders: Mutex<Vec<JoinHandle<()>>>,
    shutting_down: AtomicBool,
}

impl RuntimeInner {
    fn emit_event(&self, event: AcpEvent) {
        let mut subs = lock_unpoisoned(&self.subscribers);
        subs.retain(|tx| tx.send(event.clone()).is_ok());
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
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
        let inner = Arc::new(RuntimeInner {
            antigravity,
            cline,
            cursor,
            devin,
            opencode,
            codex,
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

    /// Cancels the active turn for `session_id`, routing to the owning agent manager.
    pub fn cancel_session(&self, session_id: &str) -> Result<(), CoreError> {
        if session_id.trim().starts_with(CODEX_SESSION_PREFIX) {
            let Some(mgr) = &self.inner.codex else {
                return Err(CoreError::Acp(format!(
                    "agent for session `{}` is not enabled",
                    session_id.trim()
                )));
            };
            return mgr.cancel_session(session_id);
        }
        let Some(mgr) = self.manager_for_session(session_id) else {
            return Err(CoreError::Acp(format!(
                "agent for session `{}` is not enabled",
                session_id.trim()
            )));
        };
        mgr.cancel_session(session_id)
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
                inner.emit_event(event);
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
            binary_path: Some(PathBuf::from("fake-agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: true,
            starter,
            agent_type: AgentType::Antigravity,
        }
    }

    fn cline_cfg(starter: Arc<FailingStarter>) -> AcpConfig {
        AcpConfig {
            binary_path: Some(PathBuf::from("fake-cline")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter,
            agent_type: AgentType::Cline,
        }
    }

    fn cursor_cfg(starter: Arc<FailingStarter>) -> AcpConfig {
        AcpConfig {
            binary_path: Some(PathBuf::from("/fake/grok")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter,
            agent_type: AgentType::Cursor,
        }
    }

    fn devin_cfg(starter: Arc<FailingStarter>) -> AcpConfig {
        AcpConfig {
            binary_path: Some(PathBuf::from("fake-devin")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter,
            agent_type: AgentType::Devin,
        }
    }

    fn opencode_cfg(starter: Arc<FailingStarter>) -> AcpConfig {
        AcpConfig {
            binary_path: Some(PathBuf::from("fake-opencode")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter,
            agent_type: AgentType::OpenCode,
        }
    }

    fn codex_cfg(starter: Arc<FailingStarter>) -> crate::codex::CodexConfig {
        crate::codex::CodexConfig {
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
}
