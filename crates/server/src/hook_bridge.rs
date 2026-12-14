use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use agent_desk_core::acp::PendingPermissionInfo;
use agent_desk_core::settings_store::SettingsStore;
use tokio::sync::oneshot;

pub const HOOK_PERM_ID_PREFIX: &str = "hook-perm-";
pub const DEFAULT_HOOK_DECISION_TIMEOUT: Duration = Duration::from_secs(580);

/// Decision sent back to a waiting `POST /hook/PreToolUse` handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookDecision {
    pub allow: bool,
}

#[derive(Debug)]
struct HookPendingEntry {
    info: PendingPermissionInfo,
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
    pub fn register_permission(
        &self,
        session_id: String,
        tool_name: String,
        summary: String,
        args_json: String,
        created_at_ms: i64,
    ) -> (PendingPermissionInfo, oneshot::Receiver<HookDecision>) {
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        let id = format!("{HOOK_PERM_ID_PREFIX}{seq}");
        let info = PendingPermissionInfo {
            id: id.clone(),
            session_id,
            tool_name,
            summary,
            args_json,
            created_at_ms,
            questions: Vec::new(),
        };
        let (tx, rx) = oneshot::channel();
        let mut pending = self.lock_pending();
        pending.insert(
            id,
            HookPendingEntry {
                info: info.clone(),
                tx,
            },
        );
        (info, rx)
    }

    /// Resolves a pending hook permission by sending `allow` to the waiting HTTP handler.
    pub fn decide(&self, perm_id: &str, allow: bool) -> Option<PendingPermissionInfo> {
        let entry = {
            let mut pending = self.lock_pending();
            pending.remove(perm_id)?
        };
        let _ = entry.tx.send(HookDecision { allow });
        Some(entry.info)
    }

    /// Cancels and removes a pending hook permission (idempotent), dropping its oneshot sender.
    pub fn cancel_pending(&self, perm_id: &str) -> Option<PendingPermissionInfo> {
        let entry = {
            let mut pending = self.lock_pending();
            pending.remove(perm_id)?
        };
        Some(entry.info)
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
            "run_command".to_string(),
            "cargo test".to_string(),
            r#"{"BypassSandbox":true}"#.to_string(),
            1_700_000_000_000,
        );
        let (info2, rx2) = bridge.register_permission(
            "sess-2".to_string(),
            "ask_question".to_string(),
            "Proceed?".to_string(),
            "{}".to_string(),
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
        assert_eq!(rx1.await.unwrap(), HookDecision { allow: true });

        // Second decision for same id returns None.
        assert_eq!(bridge.decide(&info1.id, false), None);

        let decided2 = bridge.decide(&info2.id, false);
        assert_eq!(decided2, Some(info2));
        assert_eq!(rx2.await.unwrap(), HookDecision { allow: false });
    }

    #[tokio::test]
    async fn cancel_pending_is_idempotent_and_closes_receiver() {
        let bridge = HookBridge::new(true);
        let (info, rx) = bridge.register_permission(
            "sess-cancel".to_string(),
            "run_command".to_string(),
            "rm -rf /tmp/demo".to_string(),
            "{}".to_string(),
            1234,
        );

        assert_eq!(bridge.cancel_pending(&info.id), Some(info.clone()));
        assert_eq!(bridge.cancel_pending(&info.id), None);
        assert_eq!(bridge.decide(&info.id, true), None);
        assert!(rx.await.is_err());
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
}
