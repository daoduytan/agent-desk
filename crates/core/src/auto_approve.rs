use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use crate::questions::{AskQuestionAnswer, AskQuestionItem, is_ask_tool, is_recommended_option};
use crate::settings_store::SettingsStore;

/// Granularity scope at which auto-approve can be enabled or disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AutoApproveScope {
    Global,
    Project,
    Session,
}

/// Persisted 3-tier auto-approve configuration (`global` OR `projects` OR `sessions`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoApproveConfig {
    #[serde(default)]
    pub global: bool,
    #[serde(default)]
    pub projects: BTreeMap<String, bool>,
    #[serde(default)]
    pub sessions: BTreeMap<String, bool>,
}

/// Normalizes a project name for case-insensitive lookup in [`AutoApproveConfig::projects`].
pub fn normalize_project_key(name: &str) -> String {
    name.trim().to_lowercase()
}

fn normalize_session_key(id: &str) -> String {
    id.trim().to_string()
}

fn sanitize_scope_map(
    entries: &BTreeMap<String, bool>,
    normalize: fn(&str) -> String,
) -> BTreeMap<String, bool> {
    let mut clean = BTreeMap::new();
    for (key, &enabled) in entries {
        if enabled {
            let norm = normalize(key);
            if !norm.is_empty() {
                clean.insert(norm, true);
            }
        }
    }
    clean
}

fn is_entry_enabled(
    entries: &BTreeMap<String, bool>,
    normalized_key: &str,
    normalize: fn(&str) -> String,
) -> bool {
    if normalized_key.is_empty() {
        return false;
    }
    match entries.get(normalized_key) {
        Some(&enabled) => enabled,
        None => entries
            .iter()
            .any(|(k, &enabled)| enabled && normalize(k) == normalized_key),
    }
}

fn update_scope_map(
    entries: &mut BTreeMap<String, bool>,
    normalized_key: String,
    enabled: bool,
    normalize: fn(&str) -> String,
) {
    entries.retain(|k, _| normalize(k) != normalized_key);
    if enabled {
        entries.insert(normalized_key, true);
    }
}

impl AutoApproveConfig {
    /// Returns a clean copy retaining only `true` entries with normalized/trimmed non-empty keys.
    pub fn sanitized(&self) -> Self {
        Self {
            global: self.global,
            projects: sanitize_scope_map(&self.projects, normalize_project_key),
            sessions: sanitize_scope_map(&self.sessions, normalize_session_key),
        }
    }

    /// Returns `true` when any matching scope (`Session`, `Project`, or `Global`) is enabled.
    pub fn is_scope_active(&self, session_id: &str, project_name: Option<&str>) -> bool {
        self.active_source(session_id, project_name).is_some()
    }

    /// Returns the most specific active scope (`Session` -> `Project` -> `Global`).
    pub fn active_source(
        &self,
        session_id: &str,
        project_name: Option<&str>,
    ) -> Option<AutoApproveScope> {
        let sid = normalize_session_key(session_id);
        if is_entry_enabled(&self.sessions, &sid, normalize_session_key) {
            return Some(AutoApproveScope::Session);
        }
        if let Some(proj) = project_name {
            let proj_key = normalize_project_key(proj);
            if is_entry_enabled(&self.projects, &proj_key, normalize_project_key) {
                return Some(AutoApproveScope::Project);
            }
        }
        if self.global {
            return Some(AutoApproveScope::Global);
        }
        None
    }

    /// Applies an enable/disable update to `scope` (`target` required for `Project`/`Session`).
    pub fn apply_scope_change(
        &mut self,
        scope: AutoApproveScope,
        target: Option<&str>,
        enabled: bool,
    ) -> Result<(), String> {
        match scope {
            AutoApproveScope::Global => {
                self.global = enabled;
                Ok(())
            }
            AutoApproveScope::Project => {
                let key = target.map(normalize_project_key).unwrap_or_default();
                if key.is_empty() {
                    return Err(
                        "project name is required for project auto-approve scope".to_string()
                    );
                }
                update_scope_map(&mut self.projects, key, enabled, normalize_project_key);
                Ok(())
            }
            AutoApproveScope::Session => {
                let key = target.map(normalize_session_key).unwrap_or_default();
                if key.is_empty() {
                    return Err("session id is required for session auto-approve scope".to_string());
                }
                update_scope_map(&mut self.sessions, key, enabled, normalize_session_key);
                Ok(())
            }
        }
    }
}

/// Selects the first recommended option for every question when all questions have one.
pub fn select_recommended_ask_answers(
    questions: &[AskQuestionItem],
) -> Option<Vec<AskQuestionAnswer>> {
    if questions.is_empty() {
        return None;
    }

    let mut answers = Vec::with_capacity(questions.len());
    for item in questions {
        let matched = item
            .options
            .iter()
            .map(|opt| opt.trim())
            .find(|opt| !opt.is_empty() && is_recommended_option(opt))?;
        answers.push(AskQuestionAnswer {
            question: item.question.trim().to_string(),
            selected_options: vec![matched.to_string()],
            custom_text: String::new(),
            skipped: false,
        });
    }

    Some(answers)
}

/// Outcome of evaluating auto-approve eligibility for an incoming tool permission request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoApproveVerdict {
    Manual,
    ApproveTool,
    ApproveAskQuestions(Vec<AskQuestionAnswer>),
}

/// Evaluates whether a tool call should be manually reviewed or auto-approved.
pub fn evaluate_auto_approve(
    cfg: &AutoApproveConfig,
    session_id: &str,
    project_name: Option<&str>,
    tool_name: &str,
    questions: &[AskQuestionItem],
) -> AutoApproveVerdict {
    if !cfg.is_scope_active(session_id, project_name) {
        return AutoApproveVerdict::Manual;
    }
    if is_ask_tool(tool_name) {
        return match select_recommended_ask_answers(questions) {
            Some(answers) => AutoApproveVerdict::ApproveAskQuestions(answers),
            None => AutoApproveVerdict::Manual,
        };
    }
    AutoApproveVerdict::ApproveTool
}

/// Thread-safe callback providing transient auto-approved session IDs (for example from active
/// workflow runs) without persisting them into [`AutoApproveConfig`].
pub type DynamicSessionProvider = Arc<dyn Fn() -> HashSet<String> + Send + Sync>;

/// Thread-safe coordinator guarding [`AutoApproveConfig`] updates and atomic SQLite persistence.
pub struct AutoApproveManager {
    inner: Mutex<AutoApproveConfig>,
    dynamic_provider: Mutex<Option<DynamicSessionProvider>>,
}

impl fmt::Debug for AutoApproveManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let has_dynamic_provider = self
            .dynamic_provider
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some();
        f.debug_struct("AutoApproveManager")
            .field("inner", &self.inner)
            .field("has_dynamic_provider", &has_dynamic_provider)
            .finish()
    }
}

impl AutoApproveManager {
    /// Creates a new manager initialized with `initial`.
    pub fn new(initial: AutoApproveConfig) -> Self {
        Self {
            inner: Mutex::new(initial),
            dynamic_provider: Mutex::new(None),
        }
    }

    /// Registers a provider supplying transient auto-approved session IDs at evaluation time.
    pub fn set_dynamic_session_provider(&self, provider: DynamicSessionProvider) {
        let mut guard = self
            .dynamic_provider
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(provider);
    }

    /// Returns a cloned snapshot of the persisted auto-approve configuration (excluding transient
    /// dynamic workflow sessions).
    pub fn snapshot(&self) -> AutoApproveConfig {
        self.lock_inner().clone()
    }

    /// Returns the persisted snapshot merged with any dynamic session IDs from the registered
    /// provider, acquiring and releasing `inner` before reading or invoking `dynamic_provider`.
    pub fn effective_config(&self) -> AutoApproveConfig {
        let mut cfg = self.snapshot();
        let provider = self
            .dynamic_provider
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(provider) = provider {
            for raw_sid in provider() {
                let sid = normalize_session_key(&raw_sid);
                if !sid.is_empty() {
                    cfg.sessions.insert(sid, true);
                }
            }
        }
        cfg
    }

    /// Returns whether auto-approve is active for `(session_id, project_name)`.
    pub fn is_scope_active(&self, session_id: &str, project_name: Option<&str>) -> bool {
        self.lock_inner().is_scope_active(session_id, project_name)
    }

    /// Applies a scope update under a single lock, persisting to `store` before
    /// updating in-memory state.
    pub fn set_scope_persisted(
        &self,
        scope: AutoApproveScope,
        target: Option<&str>,
        enabled: bool,
        store: Option<&SettingsStore>,
    ) -> Result<AutoApproveConfig, String> {
        let mut guard = self.lock_inner();
        let mut next = guard.clone();
        next.apply_scope_change(scope, target, enabled)?;
        if let Some(settings_store) = store {
            settings_store
                .set_auto_approve_config(&next)
                .map_err(|err| format!("failed to persist auto-approve config: {err}"))?;
        }
        *guard = next.clone();
        Ok(next)
    }

    fn lock_inner(&self) -> MutexGuard<'_, AutoApproveConfig> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_store::SettingsStore;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-auto-approve-test-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            Self { path: dir }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn auto_approve_scope_and_config_serde_camel_case_and_defaults() {
        assert_eq!(
            serde_json::to_string(&AutoApproveScope::Global).unwrap(),
            r#""global""#
        );
        assert_eq!(
            serde_json::to_string(&AutoApproveScope::Project).unwrap(),
            r#""project""#
        );
        assert_eq!(
            serde_json::to_string(&AutoApproveScope::Session).unwrap(),
            r#""session""#
        );

        let cfg: AutoApproveConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(cfg, AutoApproveConfig::default());
    }

    #[test]
    fn normalize_project_key_and_sanitized_filter_empty_and_false_entries() {
        assert_eq!(normalize_project_key("  Agent-Desk  "), "agent-desk");
        assert_eq!(normalize_project_key("   "), "");

        let raw = AutoApproveConfig {
            global: true,
            projects: BTreeMap::from([
                ("  MyProj ".to_string(), true),
                ("disabled".to_string(), false),
                ("   ".to_string(), true),
            ]),
            sessions: BTreeMap::from([
                (" sess-1 ".to_string(), true),
                ("sess-off".to_string(), false),
                ("".to_string(), true),
            ]),
        };
        let clean = raw.sanitized();
        assert!(clean.global);
        assert_eq!(
            clean.projects,
            BTreeMap::from([("myproj".to_string(), true)])
        );
        assert_eq!(
            clean.sessions,
            BTreeMap::from([("sess-1".to_string(), true)])
        );
    }

    #[test]
    fn is_scope_active_and_active_source_follow_additive_or_and_priority() {
        let mut cfg = AutoApproveConfig::default();
        assert!(!cfg.is_scope_active("s1", Some("App")));
        assert_eq!(cfg.active_source("s1", Some("App")), None);

        cfg.global = true;
        assert!(cfg.is_scope_active("s1", Some("App")));
        assert_eq!(
            cfg.active_source("s1", Some("App")),
            Some(AutoApproveScope::Global)
        );

        cfg.projects.insert("app".to_string(), true);
        assert_eq!(
            cfg.active_source("s1", Some("  APP  ")),
            Some(AutoApproveScope::Project)
        );

        cfg.sessions.insert("s1".to_string(), true);
        assert_eq!(
            cfg.active_source(" s1 ", Some("App")),
            Some(AutoApproveScope::Session)
        );

        cfg.global = false;
        assert!(cfg.is_scope_active("s1", None));
        assert!(cfg.is_scope_active("s2", Some("App")));
        assert!(!cfg.is_scope_active("s2", Some("Other")));
    }

    #[test]
    fn apply_scope_change_inserts_true_deletes_on_false_and_validates_target() {
        let mut cfg = AutoApproveConfig::default();
        assert!(
            cfg.apply_scope_change(AutoApproveScope::Project, None, true)
                .is_err()
        );
        assert!(
            cfg.apply_scope_change(AutoApproveScope::Project, Some("   "), true)
                .is_err()
        );
        assert!(
            cfg.apply_scope_change(AutoApproveScope::Session, None, false)
                .is_err()
        );
        assert!(
            cfg.apply_scope_change(AutoApproveScope::Session, Some(""), true)
                .is_err()
        );

        cfg.apply_scope_change(AutoApproveScope::Global, None, true)
            .unwrap();
        assert!(cfg.global);

        cfg.apply_scope_change(AutoApproveScope::Project, Some(" Agent-Desk "), true)
            .unwrap();
        assert_eq!(cfg.projects.get("agent-desk"), Some(&true));

        cfg.apply_scope_change(AutoApproveScope::Project, Some("AGENT-DESK"), false)
            .unwrap();
        assert!(!cfg.projects.contains_key("agent-desk"));

        cfg.apply_scope_change(AutoApproveScope::Session, Some(" s-1 "), true)
            .unwrap();
        assert_eq!(cfg.sessions.get("s-1"), Some(&true));

        cfg.apply_scope_change(AutoApproveScope::Session, Some("s-1"), false)
            .unwrap();
        assert!(!cfg.sessions.contains_key("s-1"));
    }

    #[test]
    fn select_recommended_ask_answers_requires_all_questions_to_have_recommended_option() {
        assert_eq!(select_recommended_ask_answers(&[]), None);

        let missing_one = vec![
            AskQuestionItem {
                question: "Q1?".to_string(),
                options: vec!["(Recommended) A".to_string(), "B".to_string()],
                is_multi_select: false,
            },
            AskQuestionItem {
                question: "Q2?".to_string(),
                options: vec!["X".to_string(), "Y".to_string()],
                is_multi_select: false,
            },
        ];
        assert_eq!(select_recommended_ask_answers(&missing_one), None);

        let all_matched = vec![
            AskQuestionItem {
                question: " Q1? ".to_string(),
                options: vec![
                    "Plain".to_string(),
                    "  (Recommended) First  ".to_string(),
                    "(Recommended) Second".to_string(),
                ],
                is_multi_select: false,
            },
            AskQuestionItem {
                question: "Q2?".to_string(),
                options: vec!["(Đề xuất) Giữ WAL".to_string(), "Khác".to_string()],
                is_multi_select: true,
            },
        ];
        assert_eq!(
            select_recommended_ask_answers(&all_matched),
            Some(vec![
                AskQuestionAnswer {
                    question: "Q1?".to_string(),
                    selected_options: vec!["(Recommended) First".to_string()],
                    custom_text: String::new(),
                    skipped: false,
                },
                AskQuestionAnswer {
                    question: "Q2?".to_string(),
                    selected_options: vec!["(Đề xuất) Giữ WAL".to_string()],
                    custom_text: String::new(),
                    skipped: false,
                },
            ])
        );
    }

    #[test]
    fn evaluate_auto_approve_distinguishes_manual_tool_and_ask_questions() {
        let inactive = AutoApproveConfig::default();
        assert_eq!(
            evaluate_auto_approve(&inactive, "s1", Some("p1"), "run_command", &[]),
            AutoApproveVerdict::Manual
        );

        let mut active = AutoApproveConfig::default();
        active
            .apply_scope_change(AutoApproveScope::Project, Some("p1"), true)
            .unwrap();

        assert_eq!(
            evaluate_auto_approve(&active, "s1", Some("P1"), "run_command", &[]),
            AutoApproveVerdict::ApproveTool
        );

        let ask_no_rec = vec![AskQuestionItem {
            question: "Pick?".to_string(),
            options: vec!["A".to_string(), "B".to_string()],
            is_multi_select: false,
        }];
        assert_eq!(
            evaluate_auto_approve(&active, "s1", Some("p1"), "ask_question", &ask_no_rec),
            AutoApproveVerdict::Manual
        );

        let ask_with_rec = vec![AskQuestionItem {
            question: "Pick?".to_string(),
            options: vec!["(Khuyên dùng) A".to_string(), "B".to_string()],
            is_multi_select: false,
        }];
        assert_eq!(
            evaluate_auto_approve(&active, "s1", Some("p1"), "user_question", &ask_with_rec),
            AutoApproveVerdict::ApproveAskQuestions(vec![AskQuestionAnswer {
                question: "Pick?".to_string(),
                selected_options: vec!["(Khuyên dùng) A".to_string()],
                custom_text: String::new(),
                skipped: false,
            }])
        );
    }

    #[test]
    fn auto_approve_manager_persists_and_rolls_back_on_sqlite_failure() {
        let dir = TempDir::new("manager-persist");
        let db_path = dir.path.join("state.db");
        let store = SettingsStore::open(db_path.clone()).unwrap();

        let mgr = AutoApproveManager::new(store.get_auto_approve_config().unwrap());
        assert!(!mgr.is_scope_active("s1", Some("agent-desk")));

        let next = mgr
            .set_scope_persisted(AutoApproveScope::Global, None, true, Some(&store))
            .unwrap();
        assert!(next.global);
        assert!(mgr.snapshot().global);
        assert!(store.get_auto_approve_config().unwrap().global);

        let next = mgr
            .set_scope_persisted(
                AutoApproveScope::Project,
                Some("Agent-Desk"),
                true,
                Some(&store),
            )
            .unwrap();
        assert_eq!(next.projects.get("agent-desk"), Some(&true));

        // Force SQLite write failure via a separate connection dropping the kv_records table.
        {
            let raw_conn = rusqlite::Connection::open(&db_path).unwrap();
            raw_conn.execute_batch("DROP TABLE kv_records;").unwrap();
        }

        let err = mgr
            .set_scope_persisted(AutoApproveScope::Session, Some("s1"), true, Some(&store))
            .unwrap_err();
        assert!(err.contains("persist"));

        // In-memory state must remain unchanged after failed persistence.
        let after_fail = mgr.snapshot();
        assert!(after_fail.global);
        assert_eq!(after_fail.projects.get("agent-desk"), Some(&true));
        assert!(!after_fail.sessions.contains_key("s1"));
    }

    #[test]
    fn dynamic_session_provider_merges_into_effective_config_without_polluting_snapshot() {
        use std::collections::HashSet;
        use std::sync::Arc;

        let mgr = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));
        let mgr_cb = Arc::clone(&mgr);
        mgr.set_dynamic_session_provider(Arc::new(move || {
            // Calling snapshot() inside provider must not deadlock (inner lock dropped first).
            let _ = mgr_cb.snapshot();
            HashSet::from([" wf-sess ".to_string(), "   ".to_string()])
        }));

        let effective = mgr.effective_config();
        assert!(effective.is_scope_active("wf-sess", None));
        assert_eq!(
            effective.active_source("wf-sess", None),
            Some(AutoApproveScope::Session)
        );
        assert!(!effective.is_scope_active("other-sess", None));

        let persisted_snapshot = mgr.snapshot();
        assert!(persisted_snapshot.sessions.is_empty());
        assert!(!persisted_snapshot.is_scope_active("wf-sess", None));
    }
}
