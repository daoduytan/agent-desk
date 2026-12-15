use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use agent_desk_core::acp::PendingPermissionInfo;
use agent_desk_core::auto_approve::{AutoApproveConfig, AutoApproveVerdict, evaluate_auto_approve};
use agent_desk_core::questions::{AskQuestionAnswer, AskQuestionItem};
use agent_desk_core::settings_store::SettingsStore;
use tokio::sync::oneshot;

pub const HOOK_PERM_ID_PREFIX: &str = "hook-perm-";
pub const DEFAULT_HOOK_DECISION_TIMEOUT: Duration = Duration::from_secs(580);

/// Decision sent back to a waiting `POST /hook/PreToolUse` handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookDecision {
    pub allow: bool,
    pub reason: Option<String>,
    pub answers: Option<Vec<AskQuestionAnswer>>,
}

impl HookDecision {
    /// Creates a simple allow/deny decision with no custom reason or structured answers.
    pub fn simple(allow: bool) -> Self {
        Self {
            allow,
            reason: None,
            answers: None,
        }
    }
}

#[derive(Debug)]
struct HookPendingEntry {
    info: PendingPermissionInfo,
    project_name: Option<String>,
    tx: oneshot::Sender<HookDecision>,
}

/// Coordinates pending Antigravity IDE hook permission requests and the Remote Intercept toggle.
#[derive(Debug)]
pub struct HookBridge {
    pending: Mutex<HashMap<String, HookPendingEntry>>,
    next_id: AtomicU64,
    remote_intercept: AtomicBool,
    remote_intercept_mu: Mutex<()>,
    decision_timeout: Duration,
}

impl HookBridge {
    /// Creates a new [`HookBridge`] with [`DEFAULT_HOOK_DECISION_TIMEOUT`].
    pub fn new(remote_intercept: bool) -> Self {
        Self::with_timeout(remote_intercept, DEFAULT_HOOK_DECISION_TIMEOUT)
    }

    /// Creates a new [`HookBridge`] with a custom decision timeout (useful in tests).
    pub fn with_timeout(remote_intercept: bool, decision_timeout: Duration) -> Self {
        Self {
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            remote_intercept: AtomicBool::new(remote_intercept),
            remote_intercept_mu: Mutex::new(()),
            decision_timeout,
        }
    }

    /// Returns the configured maximum wait duration for a pending hook permission decision.
    pub fn decision_timeout(&self) -> Duration {
        self.decision_timeout
    }

    /// Returns whether remote interception of IDE `PreToolUse` hooks is currently enabled.
    pub fn is_remote_intercept(&self) -> bool {
        self.remote_intercept.load(Ordering::Acquire)
    }

    /// Serializes persistence and in-memory update of `remote_intercept`, updating memory only
    /// after `store.set_remote_intercept(enabled)` succeeds.
    pub fn set_remote_intercept_persisted(
        &self,
        enabled: bool,
        store: Option<&SettingsStore>,
    ) -> Result<bool, String> {
        let _guard = self
            .remote_intercept_mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(store) = store {
            store
                .set_remote_intercept(enabled)
                .map_err(|err| format!("failed to persist remote_intercept setting: {err}"))?;
        }
        self.remote_intercept.store(enabled, Ordering::Release);
        Ok(enabled)
    }

    /// Registers a new pending hook permission and returns its metadata plus a oneshot receiver.
    #[allow(clippy::too_many_arguments)]
    pub fn register_permission(
        &self,
        session_id: String,
        parent_session_id: Option<String>,
        subagent_name: Option<String>,
        project_name: Option<String>,
        tool_name: String,
        summary: String,
        args_json: String,
        questions: Vec<AskQuestionItem>,
        created_at_ms: i64,
    ) -> (PendingPermissionInfo, oneshot::Receiver<HookDecision>) {
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        let id = format!("{HOOK_PERM_ID_PREFIX}{seq}");
        let normalized_project = project_name
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty());
        let normalized_parent = parent_session_id
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty());
        let normalized_subagent = subagent_name
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty());
        let info = PendingPermissionInfo {
            id: id.clone(),
            session_id,
            tool_name,
            summary,
            args_json,
            created_at_ms,
            questions,
            parent_session_id: normalized_parent,
            subagent_name: normalized_subagent,
        };
        let (tx, rx) = oneshot::channel();
        let mut pending = self.lock_pending();
        pending.insert(
            id,
            HookPendingEntry {
                info: info.clone(),
                project_name: normalized_project,
                tx,
            },
        );
        (info, rx)
    }

    /// Resolves a pending hook permission with a full [`HookDecision`] (including answers/reason).
    pub fn decide_with_answers(
        &self,
        perm_id: &str,
        decision: HookDecision,
    ) -> Option<PendingPermissionInfo> {
        let entry = {
            let mut pending = self.lock_pending();
            pending.remove(perm_id)?
        };
        let _ = entry.tx.send(decision);
        Some(entry.info)
    }

    /// Resolves a pending hook permission by sending `allow` to the waiting HTTP handler.
    pub fn decide(&self, perm_id: &str, allow: bool) -> Option<PendingPermissionInfo> {
        self.decide_with_answers(perm_id, HookDecision::simple(allow))
    }

    /// Evaluates queued hook permissions against `cfg` and immediately resolves eligible ones.
    pub fn sweep_auto_approve_pending(
        &self,
        cfg: &AutoApproveConfig,
        session_projects: &HashMap<String, String>,
    ) -> Vec<PendingPermissionInfo> {
        let to_resolve: Vec<(HookPendingEntry, HookDecision)> = {
            let mut pending = self.lock_pending();
            let mut matched: Vec<(String, HookDecision)> = Vec::new();
            for (perm_id, entry) in pending.iter() {
                let effective_sid = entry.info.effective_session_id();
                let project_name = session_projects
                    .get(effective_sid)
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        session_projects
                            .get(&entry.info.session_id)
                            .map(String::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })
                    .or(entry.project_name.as_deref());
                match evaluate_auto_approve(
                    cfg,
                    effective_sid,
                    project_name,
                    &entry.info.tool_name,
                    &entry.info.questions,
                ) {
                    AutoApproveVerdict::Manual => {}
                    AutoApproveVerdict::ApproveTool => {
                        matched.push((
                            perm_id.clone(),
                            HookDecision {
                                allow: true,
                                reason: Some("Auto-approved by Agent Desk".to_string()),
                                answers: None,
                            },
                        ));
                    }
                    AutoApproveVerdict::ApproveAskQuestions(answers) => {
                        matched.push((
                            perm_id.clone(),
                            HookDecision {
                                allow: true,
                                reason: Some("Auto-approved (recommended)".to_string()),
                                answers: Some(answers),
                            },
                        ));
                    }
                }
            }
            matched.sort_by(|a, b| a.0.cmp(&b.0));

            let mut drained = Vec::with_capacity(matched.len());
            for (perm_id, decision) in matched {
                if let Some(entry) = pending.remove(&perm_id) {
                    drained.push((entry, decision));
                }
            }
            drained
        };

        let mut resolved = Vec::with_capacity(to_resolve.len());
        for (entry, decision) in to_resolve {
            let _ = entry.tx.send(decision);
            resolved.push(entry.info);
        }
        resolved
    }

    /// Denies all pending hook permissions belonging to `session_id` (directly or via `parent_session_id`).
    pub fn deny_all_for_session(
        &self,
        session_id: &str,
        reason: &str,
    ) -> Vec<PendingPermissionInfo> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Vec::new();
        }
        let normalized_reason = {
            let trimmed = reason.trim();
            if trimmed.is_empty() {
                "Denied by user".to_string()
            } else {
                trimmed.to_string()
            }
        };
        let to_deny: Vec<HookPendingEntry> = {
            let mut pending = self.lock_pending();
            let mut matching_ids: Vec<String> = pending
                .iter()
                .filter(|(_, entry)| entry.info.belongs_to_session(sid))
                .map(|(perm_id, _)| perm_id.clone())
                .collect();
            matching_ids.sort();
            matching_ids
                .into_iter()
                .filter_map(|perm_id| pending.remove(&perm_id))
                .collect()
        };

        let mut denied = Vec::with_capacity(to_deny.len());
        for entry in to_deny {
            let _ = entry.tx.send(HookDecision {
                allow: false,
                reason: Some(normalized_reason.clone()),
                answers: None,
            });
            denied.push(entry.info);
        }
        denied
    }

    /// Cancels and removes a pending hook permission (idempotent), dropping its oneshot sender.
    pub fn cancel_pending(&self, perm_id: &str) -> Option<PendingPermissionInfo> {
        let entry = {
            let mut pending = self.lock_pending();
            pending.remove(perm_id)?
        };
        Some(entry.info)
    }

    /// Returns `true` when at least one pending hook permission belongs to `session_id`.
    pub fn has_pending_for_session(&self, session_id: &str) -> bool {
        let sid = session_id.trim();
        if sid.is_empty() {
            return false;
        }
        self.lock_pending()
            .values()
            .any(|entry| entry.info.belongs_to_session(sid))
    }

    fn lock_pending(&self) -> MutexGuard<'_, HashMap<String, HookPendingEntry>> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDb {
        dir: PathBuf,
    }

    impl TempDb {
        fn new(label: &str) -> (Self, SettingsStore) {
            let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-hook-bridge-test-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let store = SettingsStore::open(dir.join("state.db")).expect("open test settings db");
            (Self { dir }, store)
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn constructors_expose_remote_intercept_and_decision_timeout() {
        let default_bridge = HookBridge::new(false);
        assert!(!default_bridge.is_remote_intercept());
        assert_eq!(
            default_bridge.decision_timeout(),
            DEFAULT_HOOK_DECISION_TIMEOUT
        );

        let custom_bridge = HookBridge::with_timeout(true, Duration::from_secs(12));
        assert!(custom_bridge.is_remote_intercept());
        assert_eq!(custom_bridge.decision_timeout(), Duration::from_secs(12));
    }

    #[tokio::test]
    async fn register_permission_and_decide_delivers_decision_once() {
        let bridge = HookBridge::new(true);
        let (info1, rx1) = bridge.register_permission(
            "sess-1".to_string(),
            None,
            None,
            Some("ProjectA".to_string()),
            "run_command".to_string(),
            "cargo test".to_string(),
            r#"{"BypassSandbox":true}"#.to_string(),
            Vec::new(),
            1_700_000_000_000,
        );
        let (info2, rx2) = bridge.register_permission(
            "sess-2".to_string(),
            None,
            None,
            None,
            "ask_question".to_string(),
            "Proceed?".to_string(),
            "{}".to_string(),
            Vec::new(),
            1_700_000_001_000,
        );

        assert!(info1.id.starts_with(HOOK_PERM_ID_PREFIX));
        assert!(info2.id.starts_with(HOOK_PERM_ID_PREFIX));
        assert_ne!(info1.id, info2.id);
        assert_eq!(info1.session_id, "sess-1");
        assert_eq!(info1.tool_name, "run_command");
        assert_eq!(info1.summary, "cargo test");
        assert_eq!(info1.args_json, r#"{"BypassSandbox":true}"#);
        assert_eq!(info1.created_at_ms, 1_700_000_000_000);

        let decided1 = bridge.decide(&info1.id, true);
        assert_eq!(decided1, Some(info1.clone()));
        assert_eq!(rx1.await.unwrap(), HookDecision::simple(true));

        // Second decision for same id returns None.
        assert_eq!(bridge.decide(&info1.id, false), None);

        let decided2 = bridge.decide(&info2.id, false);
        assert_eq!(decided2, Some(info2));
        assert_eq!(rx2.await.unwrap(), HookDecision::simple(false));
    }

    #[tokio::test]
    async fn decide_with_answers_delivers_reason_and_structured_answers() {
        use agent_desk_core::questions::{AskQuestionAnswer, AskQuestionItem};

        let bridge = HookBridge::new(true);
        let questions = vec![
            AskQuestionItem {
                question: "Pick DB?".to_string(),
                options: vec!["SQLite".to_string(), "Postgres".to_string()],
                is_multi_select: false,
            },
            AskQuestionItem {
                question: "Modules?".to_string(),
                options: vec!["Push".to_string(), "Diff".to_string()],
                is_multi_select: true,
            },
        ];
        let (info, rx) = bridge.register_permission(
            "sess-ask".to_string(),
            None,
            None,
            Some("Agent-Desk".to_string()),
            "ask_question".to_string(),
            "Pick DB?".to_string(),
            "{}".to_string(),
            questions.clone(),
            1_700_000_002_000,
        );
        assert_eq!(info.questions, questions);

        let answers = vec![
            AskQuestionAnswer {
                question: "Pick DB?".to_string(),
                selected_options: vec!["SQLite".to_string()],
                custom_text: String::new(),
                skipped: false,
            },
            AskQuestionAnswer {
                question: "Modules?".to_string(),
                selected_options: vec!["Push".to_string(), "Diff".to_string()],
                custom_text: "with tests".to_string(),
                skipped: false,
            },
        ];
        let expected = HookDecision {
            allow: true,
            reason: Some("Answered".to_string()),
            answers: Some(answers),
        };
        assert_eq!(
            bridge.decide_with_answers(&info.id, expected.clone()),
            Some(info.clone())
        );
        assert_eq!(rx.await.unwrap(), expected);
        assert_eq!(
            bridge.decide_with_answers(&info.id, HookDecision::simple(false)),
            None
        );
    }

    #[tokio::test]
    async fn sweep_auto_approve_pending_resolves_tools_and_recommended_asks() {
        use agent_desk_core::auto_approve::{AutoApproveConfig, AutoApproveScope};
        use agent_desk_core::questions::{AskQuestionAnswer, AskQuestionItem};

        let bridge = HookBridge::new(true);
        let (p_tool, rx_tool) = bridge.register_permission(
            "s-proj".to_string(),
            None,
            None,
            Some("Alpha".to_string()),
            "run_command".to_string(),
            "git push".to_string(),
            "{}".to_string(),
            Vec::new(),
            100,
        );
        let (p_ask_rec, rx_ask_rec) = bridge.register_permission(
            "s-proj".to_string(),
            None,
            None,
            Some("Alpha".to_string()),
            "ask_question".to_string(),
            "Choose?".to_string(),
            "{}".to_string(),
            vec![
                AskQuestionItem {
                    question: "Choose?".to_string(),
                    options: vec!["(Recommended) Fast".to_string(), "Slow".to_string()],
                    is_multi_select: false,
                },
                AskQuestionItem {
                    question: "Storage?".to_string(),
                    options: vec!["Memory".to_string(), "(Đề xuất) SQLite".to_string()],
                    is_multi_select: false,
                },
            ],
            101,
        );
        let (p_ask_manual, mut rx_ask_manual) = bridge.register_permission(
            "s-proj".to_string(),
            None,
            None,
            Some("Alpha".to_string()),
            "ask_question".to_string(),
            "Manual?".to_string(),
            "{}".to_string(),
            vec![AskQuestionItem {
                question: "Manual?".to_string(),
                options: vec!["Opt A".to_string(), "Opt B".to_string()],
                is_multi_select: false,
            }],
            102,
        );
        let (p_override, rx_override) = bridge.register_permission(
            "s-ext".to_string(),
            None,
            None,
            None,
            "run_command".to_string(),
            "cargo test".to_string(),
            "{}".to_string(),
            Vec::new(),
            103,
        );
        let (p_other, mut rx_other) = bridge.register_permission(
            "s-other".to_string(),
            None,
            None,
            Some("Beta".to_string()),
            "run_command".to_string(),
            "ls".to_string(),
            "{}".to_string(),
            Vec::new(),
            104,
        );

        let mut cfg = AutoApproveConfig::default();
        cfg.apply_scope_change(AutoApproveScope::Project, Some("alpha"), true)
            .unwrap();
        let session_projects = HashMap::from([("s-ext".to_string(), "Alpha".to_string())]);

        let resolved = bridge.sweep_auto_approve_pending(&cfg, &session_projects);
        let resolved_ids: Vec<&str> = resolved.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(resolved.len(), 3);
        assert!(resolved_ids.contains(&p_tool.id.as_str()));
        assert!(resolved_ids.contains(&p_ask_rec.id.as_str()));
        assert!(resolved_ids.contains(&p_override.id.as_str()));

        assert_eq!(
            rx_tool.await.unwrap(),
            HookDecision {
                allow: true,
                reason: Some("Auto-approved by Agent Desk".to_string()),
                answers: None,
            }
        );
        assert_eq!(
            rx_override.await.unwrap(),
            HookDecision {
                allow: true,
                reason: Some("Auto-approved by Agent Desk".to_string()),
                answers: None,
            }
        );
        assert_eq!(
            rx_ask_rec.await.unwrap(),
            HookDecision {
                allow: true,
                reason: Some("Auto-approved (recommended)".to_string()),
                answers: Some(vec![
                    AskQuestionAnswer {
                        question: "Choose?".to_string(),
                        selected_options: vec!["(Recommended) Fast".to_string()],
                        custom_text: String::new(),
                        skipped: false,
                    },
                    AskQuestionAnswer {
                        question: "Storage?".to_string(),
                        selected_options: vec!["(Đề xuất) SQLite".to_string()],
                        custom_text: String::new(),
                        skipped: false,
                    },
                ]),
            }
        );

        // Non-recommended ask_question and unmatched project stay pending.
        assert!(rx_ask_manual.try_recv().is_err());
        assert!(rx_other.try_recv().is_err());
        assert_eq!(bridge.decide(&p_ask_manual.id, false), Some(p_ask_manual));
        assert_eq!(bridge.decide(&p_other.id, true), Some(p_other));
    }

    #[tokio::test]
    async fn cancel_pending_is_idempotent_and_closes_receiver() {
        let bridge = HookBridge::new(true);
        let (info, rx) = bridge.register_permission(
            "sess-cancel".to_string(),
            None,
            None,
            None,
            "run_command".to_string(),
            "rm -rf /tmp/demo".to_string(),
            "{}".to_string(),
            Vec::new(),
            1234,
        );

        assert_eq!(bridge.cancel_pending(&info.id), Some(info.clone()));
        assert_eq!(bridge.cancel_pending(&info.id), None);
        assert_eq!(bridge.decide(&info.id, true), None);
        assert!(rx.await.is_err());
    }

    #[test]
    fn has_pending_for_session_tracks_registered_and_resolved_entries() {
        let bridge = HookBridge::new(true);
        assert!(!bridge.has_pending_for_session("sess-1"));
        assert!(!bridge.has_pending_for_session("  "));

        let (info, _rx) = bridge.register_permission(
            "sess-1".to_string(),
            None,
            None,
            None,
            "run_command".to_string(),
            "ls".to_string(),
            "{}".to_string(),
            Vec::new(),
            100,
        );
        assert!(bridge.has_pending_for_session("sess-1"));
        assert!(!bridge.has_pending_for_session("sess-2"));

        bridge.decide(&info.id, true);
        assert!(!bridge.has_pending_for_session("sess-1"));
    }

    #[test]
    fn set_remote_intercept_persisted_updates_store_and_memory() {
        let (_tmp, store) = TempDb::new("remote-intercept");
        let bridge = HookBridge::new(false);
        assert!(!bridge.is_remote_intercept());

        assert!(
            bridge
                .set_remote_intercept_persisted(true, Some(&store))
                .unwrap()
        );
        assert!(bridge.is_remote_intercept());
        assert!(store.get_remote_intercept().unwrap());

        assert!(
            !bridge
                .set_remote_intercept_persisted(false, Some(&store))
                .unwrap()
        );
        assert!(!bridge.is_remote_intercept());
        assert!(!store.get_remote_intercept().unwrap());

        // Works without a store as well.
        assert!(bridge.set_remote_intercept_persisted(true, None).unwrap());
        assert!(bridge.is_remote_intercept());
    }

    #[tokio::test]
    async fn deny_all_for_session_rejects_direct_and_child_subagent_permissions() {
        let bridge = HookBridge::new(true);
        let (p_direct, rx_direct) = bridge.register_permission(
            "p-1".to_string(),
            None,
            None,
            Some("ProjA".to_string()),
            "run_command".to_string(),
            "ls".to_string(),
            "{}".to_string(),
            Vec::new(),
            100,
        );
        let (p_child, rx_child) = bridge.register_permission(
            "sub-1".to_string(),
            Some("p-1".to_string()),
            Some("Code Auditor".to_string()),
            Some("ProjA".to_string()),
            "run_command".to_string(),
            "cargo check".to_string(),
            "{}".to_string(),
            Vec::new(),
            101,
        );
        let (p_other, mut rx_other) = bridge.register_permission(
            "p-2".to_string(),
            None,
            None,
            Some("ProjB".to_string()),
            "run_command".to_string(),
            "pwd".to_string(),
            "{}".to_string(),
            Vec::new(),
            102,
        );

        assert!(bridge.has_pending_for_session("p-1"));
        assert!(bridge.has_pending_for_session("sub-1"));
        assert!(bridge.has_pending_for_session("p-2"));

        let denied = bridge.deny_all_for_session("p-1", "Stopped by user");
        let denied_ids: Vec<&str> = denied.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(denied.len(), 2);
        assert!(denied_ids.contains(&p_direct.id.as_str()));
        assert!(denied_ids.contains(&p_child.id.as_str()));

        assert_eq!(
            rx_direct.await.unwrap(),
            HookDecision {
                allow: false,
                reason: Some("Stopped by user".to_string()),
                answers: None,
            }
        );
        assert_eq!(
            rx_child.await.unwrap(),
            HookDecision {
                allow: false,
                reason: Some("Stopped by user".to_string()),
                answers: None,
            }
        );
        assert!(rx_other.try_recv().is_err());
        assert!(!bridge.has_pending_for_session("p-1"));
        assert!(!bridge.has_pending_for_session("sub-1"));
        assert!(bridge.has_pending_for_session("p-2"));

        assert_eq!(bridge.decide(&p_other.id, true), Some(p_other));
    }

    #[tokio::test]
    async fn sweep_auto_approve_pending_resolves_subagent_by_parent_session_and_project() {
        use agent_desk_core::auto_approve::{AutoApproveConfig, AutoApproveScope};

        let bridge = HookBridge::new(true);
        let (p_sess_sub, rx_sess_sub) = bridge.register_permission(
            "sub-sess".to_string(),
            Some("parent-sess".to_string()),
            Some("Researcher".to_string()),
            None,
            "run_command".to_string(),
            "rg foo".to_string(),
            "{}".to_string(),
            Vec::new(),
            200,
        );
        let (p_proj_sub, rx_proj_sub) = bridge.register_permission(
            "sub-proj".to_string(),
            Some("parent-proj".to_string()),
            Some("Builder".to_string()),
            None,
            "run_command".to_string(),
            "cargo test".to_string(),
            "{}".to_string(),
            Vec::new(),
            201,
        );

        let mut cfg = AutoApproveConfig::default();
        cfg.apply_scope_change(AutoApproveScope::Session, Some("parent-sess"), true)
            .unwrap();
        cfg.apply_scope_change(AutoApproveScope::Project, Some("alpha"), true)
            .unwrap();
        let session_projects = HashMap::from([("parent-proj".to_string(), "Alpha".to_string())]);

        let resolved = bridge.sweep_auto_approve_pending(&cfg, &session_projects);
        let resolved_ids: Vec<&str> = resolved.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(resolved.len(), 2);
        assert!(resolved_ids.contains(&p_sess_sub.id.as_str()));
        assert!(resolved_ids.contains(&p_proj_sub.id.as_str()));
        assert_eq!(
            rx_sess_sub.await.unwrap().reason.as_deref(),
            Some("Auto-approved by Agent Desk")
        );
        assert_eq!(
            rx_proj_sub.await.unwrap().reason.as_deref(),
            Some("Auto-approved by Agent Desk")
        );
    }
}
