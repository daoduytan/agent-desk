#[cfg(target_os = "macos")]
use std::io::ErrorKind;
use std::process::Child;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::settings_store::SettingsStore;

/// Platform abstraction for preventing system/display sleep while agents run.
pub trait SleepInhibitor: Send + Sync {
    /// Returns `true` when sleep inhibition is supported on the current platform.
    fn is_supported(&self) -> bool;

    /// Acquires (or ensures) an active sleep-prevention assertion.
    fn acquire(&self) -> Result<(), String>;

    /// Releases any active sleep-prevention assertion cleanly.
    fn release(&self) -> Result<(), String>;
}

/// macOS sleep inhibitor backed by `/usr/bin/caffeinate -d -i -m -s -w <pid>`.
///
/// The `-w <pid>` flag ensures macOS automatically tears down the assertion if the
/// parent process crashes, while `release()` and `Drop` explicitly terminate and reap
/// the child process to avoid zombies.
pub struct CaffeinateInhibitor {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pid: u32,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    child: Mutex<Option<Child>>,
}

impl CaffeinateInhibitor {
    /// Creates an inhibitor bound to the current process PID.
    pub fn for_current_process() -> Self {
        Self::for_pid(std::process::id())
    }

    /// Creates an inhibitor bound to a specific process `pid`.
    pub fn for_pid(pid: u32) -> Self {
        Self {
            pid,
            child: Mutex::new(None),
        }
    }

    #[cfg(target_os = "macos")]
    fn lock_child(&self) -> MutexGuard<'_, Option<Child>> {
        self.child
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(target_os = "macos")]
impl SleepInhibitor for CaffeinateInhibitor {
    fn is_supported(&self) -> bool {
        true
    }

    fn acquire(&self) -> Result<(), String> {
        let mut guard = self.lock_child();
        if let Some(existing) = guard.as_mut() {
            match existing.try_wait() {
                Ok(None) => return Ok(()),
                Ok(Some(_)) | Err(_) => {
                    *guard = None;
                }
            }
        }

        let child = Command::new("/usr/bin/caffeinate")
            .args(["-d", "-i", "-m", "-s", "-w", &self.pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("failed to start caffeinate: {err}"))?;
        *guard = Some(child);
        Ok(())
    }

    fn release(&self) -> Result<(), String> {
        let mut guard = self.lock_child();
        let Some(mut child) = guard.take() else {
            return Ok(());
        };

        let kill_err = match child.kill() {
            Ok(()) => None,
            Err(err) if matches!(err.kind(), ErrorKind::InvalidInput | ErrorKind::NotFound) => None,
            Err(err) => Some(format!("failed to kill caffeinate: {err}")),
        };

        let wait_err = match child.wait() {
            Ok(_) => None,
            Err(err) if matches!(err.kind(), ErrorKind::InvalidInput | ErrorKind::NotFound) => None,
            Err(err) => Some(format!("failed to wait on caffeinate: {err}")),
        };

        if let Some(err) = kill_err.or(wait_err) {
            return Err(err);
        }
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
impl SleepInhibitor for CaffeinateInhibitor {
    fn is_supported(&self) -> bool {
        false
    }

    fn acquire(&self) -> Result<(), String> {
        Err("keep-awake is only supported on macOS".to_string())
    }

    fn release(&self) -> Result<(), String> {
        Ok(())
    }
}

impl Drop for CaffeinateInhibitor {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

/// Thread-safe coordinator for toggling Keep-Awake and persisting it atomically.
pub struct KeepAwakeManager {
    inhibitor: Arc<dyn SleepInhibitor>,
    enabled: Mutex<bool>,
}

impl KeepAwakeManager {
    /// Creates a manager using the default platform sleep inhibitor (`CaffeinateInhibitor`).
    pub fn new_default() -> Self {
        Self::with_inhibitor(Arc::new(CaffeinateInhibitor::for_current_process()))
    }

    /// Creates a manager backed by a custom [`SleepInhibitor`] (used in tests).
    pub fn with_inhibitor(inhibitor: Arc<dyn SleepInhibitor>) -> Self {
        Self {
            inhibitor,
            enabled: Mutex::new(false),
        }
    }

    /// Returns whether the underlying inhibitor is supported on this platform.
    pub fn is_supported(&self) -> bool {
        self.inhibitor.is_supported()
    }

    /// Returns the current Keep-Awake state.
    pub fn is_enabled(&self) -> bool {
        *self.lock_enabled()
    }

    /// Toggles Keep-Awake without persisting to disk.
    pub fn set_enabled(&self, enabled: bool) -> Result<bool, String> {
        self.set_enabled_persisted(enabled, None)
    }

    /// Atomically toggles Keep-Awake and optionally persists the new value to `store`.
    ///
    /// Holds the internal state mutex across the entire inhibitor + SQLite transaction
    /// and rolls back the inhibitor if persisting to SQLite fails.
    pub fn set_enabled_persisted(
        &self,
        enabled: bool,
        store: Option<&SettingsStore>,
    ) -> Result<bool, String> {
        let mut guard = self.lock_enabled();
        let prev = *guard;

        if enabled != prev {
            if enabled {
                self.inhibitor.acquire()?;
            } else {
                self.inhibitor.release()?;
            }
        }

        if let Some(store) = store
            && let Err(err) = store.set_keep_awake(enabled)
        {
            if enabled != prev {
                if enabled {
                    let _ = self.inhibitor.release();
                } else {
                    let _ = self.inhibitor.acquire();
                }
            }
            return Err(err.to_string());
        }

        *guard = enabled;
        Ok(enabled)
    }

    /// Releases any active sleep-prevention assertion during application shutdown.
    pub fn shutdown(&self) {
        let _ = self.set_enabled(false);
    }

    fn lock_enabled(&self) -> MutexGuard<'_, bool> {
        self.enabled
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct FakeSleepInhibitor {
        supported: bool,
        held: AtomicBool,
        acquire_calls: AtomicUsize,
        release_calls: AtomicUsize,
        fail_acquire: Mutex<Option<String>>,
        fail_release: Mutex<Option<String>>,
    }

    impl FakeSleepInhibitor {
        fn new(supported: bool) -> Self {
            Self {
                supported,
                held: AtomicBool::new(false),
                acquire_calls: AtomicUsize::new(0),
                release_calls: AtomicUsize::new(0),
                fail_acquire: Mutex::new(None),
                fail_release: Mutex::new(None),
            }
        }

        fn is_held(&self) -> bool {
            self.held.load(Ordering::SeqCst)
        }

        fn acquire_count(&self) -> usize {
            self.acquire_calls.load(Ordering::SeqCst)
        }

        fn release_count(&self) -> usize {
            self.release_calls.load(Ordering::SeqCst)
        }
    }

    impl SleepInhibitor for FakeSleepInhibitor {
        fn is_supported(&self) -> bool {
            self.supported
        }

        fn acquire(&self) -> Result<(), String> {
            self.acquire_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = self.fail_acquire.lock().unwrap().clone() {
                return Err(err);
            }
            self.held.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn release(&self) -> Result<(), String> {
            self.release_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = self.fail_release.lock().unwrap().clone() {
                return Err(err);
            }
            self.held.store(false, Ordering::SeqCst);
            Ok(())
        }
    }

    fn temp_db_path(label: &str) -> PathBuf {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir()
            .join(format!(
                "agent-desk-keepawake-test-{label}-{}-{id}",
                std::process::id()
            ))
            .join("state.db")
    }

    #[test]
    fn manager_toggles_idempotently_and_releases_on_shutdown() {
        let fake = Arc::new(FakeSleepInhibitor::new(true));
        let mgr = KeepAwakeManager::with_inhibitor(fake.clone());

        assert!(mgr.is_supported());
        assert!(!mgr.is_enabled());

        // Disabling while already disabled is a no-op.
        assert_eq!(mgr.set_enabled(false), Ok(false));
        assert_eq!(fake.acquire_count(), 0);
        assert_eq!(fake.release_count(), 0);

        // Enabling calls acquire once; calling again is idempotent.
        assert_eq!(mgr.set_enabled(true), Ok(true));
        assert!(mgr.is_enabled());
        assert!(fake.is_held());
        assert_eq!(fake.acquire_count(), 1);

        assert_eq!(mgr.set_enabled(true), Ok(true));
        assert_eq!(fake.acquire_count(), 1);

        // Shutdown releases inhibitor and marks disabled.
        mgr.shutdown();
        assert!(!mgr.is_enabled());
        assert!(!fake.is_held());
        assert_eq!(fake.release_count(), 1);
    }

    #[test]
    fn manager_preserves_state_when_inhibitor_fails() {
        let fake = Arc::new(FakeSleepInhibitor::new(true));
        *fake.fail_acquire.lock().unwrap() = Some("spawn failed".to_string());
        let mgr = KeepAwakeManager::with_inhibitor(fake.clone());

        let err = mgr.set_enabled(true).unwrap_err();
        assert!(err.contains("spawn failed"));
        assert!(!mgr.is_enabled());
        assert!(!fake.is_held());

        *fake.fail_acquire.lock().unwrap() = None;
        assert_eq!(mgr.set_enabled(true), Ok(true));

        *fake.fail_release.lock().unwrap() = Some("release failed".to_string());
        let err = mgr.set_enabled(false).unwrap_err();
        assert!(err.contains("release failed"));
        assert!(mgr.is_enabled());
        assert!(fake.is_held());
    }

    #[test]
    fn set_enabled_persisted_rolls_back_inhibitor_when_sqlite_write_fails() {
        let db_path = temp_db_path("rollback");
        let dir = db_path.parent().unwrap().to_path_buf();
        let store = SettingsStore::open(db_path.clone()).unwrap();
        let fake = Arc::new(FakeSleepInhibitor::new(true));
        let mgr = KeepAwakeManager::with_inhibitor(fake.clone());

        // First confirm normal persisted enable works.
        assert_eq!(mgr.set_enabled_persisted(true, Some(&store)), Ok(true));
        assert!(mgr.is_enabled());
        assert!(fake.is_held());
        assert!(store.get_keep_awake().unwrap());

        // Persisting the same state again still writes to store without re-acquiring.
        assert_eq!(mgr.set_enabled_persisted(true, Some(&store)), Ok(true));
        assert_eq!(fake.acquire_count(), 1);

        // Drop kv_records via a second connection so the next write to SettingsStore fails.
        let raw_conn = Connection::open(&db_path).unwrap();
        raw_conn.execute_batch("DROP TABLE kv_records;").unwrap();
        drop(raw_conn);

        // Disabling should fail on SQLite write and roll back by re-acquiring the inhibitor.
        let err = mgr.set_enabled_persisted(false, Some(&store)).unwrap_err();
        assert!(!err.is_empty());
        assert!(mgr.is_enabled());
        assert!(fake.is_held());
        assert_eq!(fake.release_count(), 1);
        assert_eq!(fake.acquire_count(), 2);

        // Now test rollback in the enable direction (false -> true fails to persist -> released).
        let fake2 = Arc::new(FakeSleepInhibitor::new(true));
        let mgr2 = KeepAwakeManager::with_inhibitor(fake2.clone());
        let err = mgr2.set_enabled_persisted(true, Some(&store)).unwrap_err();
        assert!(!err.is_empty());
        assert!(!mgr2.is_enabled());
        assert!(!fake2.is_held());
        assert_eq!(fake2.acquire_count(), 1);
        assert_eq!(fake2.release_count(), 1);

        let _ = std::fs::remove_dir_all(dir);
    }
}
