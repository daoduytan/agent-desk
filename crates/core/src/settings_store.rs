use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use rand::Rng as _;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::auto_approve::AutoApproveConfig;
use crate::models::CoreError;
pub use crate::notifications::{
    MAX_NOTIFICATION_RECORDS, NOTIFICATION_PREFERENCES_KEY, NotificationDedupeWindow,
    RECURRING_NOTIFICATION_DEDUPE_TTL_MS,
};
use crate::notifications::{
    NewNotificationInput, NotificationListFilter, NotificationPreferences, NotificationRecord,
};

/// Default directory under `$HOME` where `agent-desk` persists its own writable state.
pub const DEFAULT_STATE_DIR_NAME: &str = ".agent-desk";

/// Default SQLite database filename for `agent-desk` writable settings and metadata.
pub const DEFAULT_STATE_DB_NAME: &str = "state.db";

const SETTING_BUCKET: &str = "setting";
const KEEP_AWAKE_KEY: &str = "keep_awake";
const REMOTE_INTERCEPT_KEY: &str = "remote_intercept";
const REMOTE_SERVER_SETTINGS_KEY: &str = "remote_server_settings";
const VOICE_SETTINGS_KEY: &str = "voice_settings_v1";
const DESKTOP_NOTIFICATION_SETTINGS_KEY: &str = "desktop_notification_settings_v1";
const DEFAULT_WORKSPACE_DIR_KEY: &str = "default_workspace_dir";
const DEFAULT_EDITOR_KEY: &str = "default_editor";
const CODING_AGENT_SETTINGS_KEY: &str = "coding_agent_settings_v1";
const AUTO_APPROVE_BUCKET: &str = "auto_approve_config";
const AUTO_APPROVE_ID: &str = "default";

/// Default HTTP port bound by the embedded server when no override is configured.
pub const DEFAULT_SERVER_PORT: u16 = 7420;

/// Maximum Unicode character length accepted for the machine display name (`nodeName`).
pub const MAX_NODE_NAME_CHARS: usize = 80;

/// User-configured embedded server and remote-access settings persisted in `state.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteServerSettings {
    #[serde(default = "default_server_port")]
    pub port: u16,
    #[serde(default)]
    pub access_token: Option<String>,
    #[serde(default)]
    pub node_name: String,
    #[serde(default)]
    pub allowed_roots: Vec<String>,
    #[serde(default)]
    pub auto_start_tunnel: bool,
}

fn default_server_port() -> u16 {
    DEFAULT_SERVER_PORT
}

impl Default for RemoteServerSettings {
    fn default() -> Self {
        Self {
            port: DEFAULT_SERVER_PORT,
            access_token: None,
            node_name: String::new(),
            allowed_roots: Vec::new(),
            auto_start_tunnel: false,
        }
    }
}

impl RemoteServerSettings {
    /// Validates and normalizes port, access token, machine name, and allowed roots.
    pub fn validate_and_normalize(&self, home_dir: &Path) -> Result<Self, String> {
        if self.port == 0 {
            return Err("Server port must be between 1 and 65535.".to_string());
        }

        let access_token = match self.access_token.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(tok) => {
                if tok.contains(['\r', '\n', ';', '\0']) {
                    return Err(
                        "PIN / token must not contain newlines, ';', or NUL characters."
                            .to_string(),
                    );
                }
                Some(tok.to_string())
            }
        };

        let node_name = self.node_name.trim().to_string();
        if node_name.contains('\0') {
            return Err("Node name must not contain NUL characters.".to_string());
        }
        if node_name.chars().count() > MAX_NODE_NAME_CHARS {
            return Err(format!(
                "Node name must be at most {MAX_NODE_NAME_CHARS} characters."
            ));
        }

        let mut seen = HashSet::new();
        let mut allowed_roots = Vec::new();
        for raw in &self.allowed_roots {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.contains('\0') {
                return Err("Workspace path must not contain NUL characters.".to_string());
            }
            let expanded = expand_tilde_path(trimmed, home_dir);
            if seen.insert(expanded.clone()) {
                allowed_roots.push(expanded);
            }
        }

        Ok(Self {
            port: self.port,
            access_token,
            node_name,
            allowed_roots,
            auto_start_tunnel: self.auto_start_tunnel,
        })
    }
}

fn expand_tilde_path(raw: &str, home_dir: &Path) -> String {
    if raw == "~" {
        return home_dir.to_string_lossy().into_owned();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home_dir.join(rest).to_string_lossy().into_owned();
    }
    raw.to_string()
}

/// Splits a comma- or newline-delimited list of workspace roots into trimmed non-empty strings.
pub fn parse_roots_list(raw: &str) -> Vec<String> {
    raw.split([',', '\n'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// Generates an unambiguous 8-character alphanumeric access PIN (~40 bits entropy).
pub fn generate_access_pin() -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::thread_rng();
    let mut out = String::with_capacity(8);
    for _ in 0..8 {
        let idx = rng.gen_range(0..ALPHABET.len());
        out.push(ALPHABET[idx] as char);
    }
    out
}

const INIT_SCHEMA_SQL: &str = "
    PRAGMA journal_mode = WAL;
    PRAGMA busy_timeout = 2000;
    CREATE TABLE IF NOT EXISTS kv_records (
        bucket TEXT NOT NULL,
        id TEXT NOT NULL,
        payload TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        PRIMARY KEY (bucket, id)
    );
    CREATE TABLE IF NOT EXISTS notifications (
        id TEXT PRIMARY KEY,
        category TEXT NOT NULL,
        kind TEXT NOT NULL,
        severity TEXT NOT NULL,
        title TEXT NOT NULL,
        subtitle TEXT,
        body TEXT NOT NULL,
        project_name TEXT,
        created_at_ms INTEGER NOT NULL,
        read_at_ms INTEGER,
        dedupe_key TEXT,
        target_json TEXT
    );
    CREATE INDEX IF NOT EXISTS idx_notifications_created_at
        ON notifications (created_at_ms DESC, id DESC);
    CREATE INDEX IF NOT EXISTS idx_notifications_read_at
        ON notifications (read_at_ms);
    CREATE INDEX IF NOT EXISTS idx_notifications_dedupe_key
        ON notifications (dedupe_key, created_at_ms DESC);
";

/// Returns the default writable state DB path (`<home_dir>/.agent-desk/state.db`).
pub fn default_state_db_path(home_dir: &Path) -> PathBuf {
    home_dir
        .join(DEFAULT_STATE_DIR_NAME)
        .join(DEFAULT_STATE_DB_NAME)
}

/// Thread-safe SQLite KV store for `agent-desk` settings (`~/.agent-desk/state.db`).
///
/// Keeps `~/.agent-manager/hub.db` strictly read-only by storing all writable
/// application settings in a dedicated SQLite database.
#[derive(Debug)]
pub struct SettingsStore {
    conn: Mutex<Connection>,
    db_path: PathBuf,
}

/// Active SQLite transaction handle for atomic multi-record reads and writes in `state.db`.
pub struct SettingsTx<'a> {
    tx: &'a rusqlite::Transaction<'a>,
}

impl<'a> SettingsTx<'a> {
    /// Reads the raw payload stored under `(bucket, id)` within this transaction.
    pub fn get_kv(&self, bucket: &str, id: &str) -> Result<Option<String>, CoreError> {
        get_kv_conn(self.tx, bucket, id)
    }

    /// Inserts or updates `(bucket, id)` with `payload` within this transaction.
    pub fn set_kv(&self, bucket: &str, id: &str, payload: &str) -> Result<(), CoreError> {
        set_kv_conn(self.tx, bucket, id, payload)
    }

    /// Deletes the entry at `(bucket, id)` if present within this transaction.
    pub fn delete_kv(&self, bucket: &str, id: &str) -> Result<(), CoreError> {
        delete_kv_conn(self.tx, bucket, id)
    }

    /// Lists all `(id, payload)` entries in `bucket`, ordered by `id ASC`, within this transaction.
    pub fn list_bucket(&self, bucket: &str) -> Result<Vec<(String, String)>, CoreError> {
        list_bucket_conn(self.tx, bucket)
    }
}

impl SettingsStore {
    /// Opens (or creates) the SQLite settings database at `db_path`, enabling WAL mode.
    pub fn open(db_path: PathBuf) -> Result<Self, CoreError> {
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let conn = Connection::open(&db_path)
            .map_err(|err| crate::hub_reader::sqlite_err_with_path(&db_path, err))?;
        conn.execute_batch(INIT_SCHEMA_SQL)
            .map_err(|err| crate::hub_reader::sqlite_err_with_path(&db_path, err))?;

        Ok(Self {
            conn: Mutex::new(conn),
            db_path,
        })
    }

    /// Returns the path of the underlying `state.db` SQLite database.
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Returns the managed attachments directory (`<db parent>/attachments`).
    pub fn attachments_dir(&self) -> PathBuf {
        self.db_path
            .parent()
            .map(|parent| parent.join("attachments"))
            .unwrap_or_else(|| PathBuf::from("attachments"))
    }

    /// Executes `f` inside an atomic SQLite transaction, committing on `Ok` and rolling back on `Err`.
    pub fn with_transaction<T, F>(&self, f: F) -> Result<T, CoreError>
    where
        F: FnOnce(&SettingsTx<'_>) -> Result<T, CoreError>,
    {
        let conn = self.lock_conn();
        let tx = conn.unchecked_transaction().map_err(sqlite_err)?;
        let out = {
            let wrapper = SettingsTx { tx: &tx };
            f(&wrapper)?
        };
        tx.commit().map_err(sqlite_err)?;
        Ok(out)
    }

    /// Reads the raw payload stored under `(bucket, id)`.
    pub fn get_kv(&self, bucket: &str, id: &str) -> Result<Option<String>, CoreError> {
        let conn = self.lock_conn();
        get_kv_conn(&conn, bucket, id)
    }

    /// Inserts or updates `(bucket, id)` with `payload` and the current epoch millisecond timestamp.
    pub fn set_kv(&self, bucket: &str, id: &str, payload: &str) -> Result<(), CoreError> {
        let conn = self.lock_conn();
        set_kv_conn(&conn, bucket, id, payload)
    }

    /// Deletes the entry at `(bucket, id)` if present.
    pub fn delete_kv(&self, bucket: &str, id: &str) -> Result<(), CoreError> {
        let conn = self.lock_conn();
        delete_kv_conn(&conn, bucket, id)
    }

    /// Lists all `(id, payload)` entries in `bucket`, ordered by `id ASC`.
    pub fn list_bucket(&self, bucket: &str) -> Result<Vec<(String, String)>, CoreError> {
        let conn = self.lock_conn();
        list_bucket_conn(&conn, bucket)
    }

    /// Reads the persisted Keep-Awake flag (`false` when not yet stored).
    pub fn get_keep_awake(&self) -> Result<bool, CoreError> {
        let Some(raw) = self.get_kv(SETTING_BUCKET, KEEP_AWAKE_KEY)? else {
            return Ok(false);
        };
        serde_json::from_str::<bool>(raw.trim())
            .map_err(|err| CoreError::Sqlite(format!("invalid keep_awake setting payload: {err}")))
    }

    /// Persists the Keep-Awake flag as a JSON boolean (`"true"` / `"false"`).
    pub fn set_keep_awake(&self, enabled: bool) -> Result<(), CoreError> {
        let payload = if enabled { "true" } else { "false" };
        self.set_kv(SETTING_BUCKET, KEEP_AWAKE_KEY, payload)
    }

    /// Reads the persisted Remote-Intercept flag (`false` when not yet stored).
    pub fn get_remote_intercept(&self) -> Result<bool, CoreError> {
        let Some(raw) = self.get_kv(SETTING_BUCKET, REMOTE_INTERCEPT_KEY)? else {
            return Ok(false);
        };
        serde_json::from_str::<bool>(raw.trim()).map_err(|err| {
            CoreError::Sqlite(format!("invalid remote_intercept setting payload: {err}"))
        })
    }

    /// Persists the Remote-Intercept flag as a JSON boolean (`"true"` / `"false"`).
    pub fn set_remote_intercept(&self, enabled: bool) -> Result<(), CoreError> {
        let payload = if enabled { "true" } else { "false" };
        self.set_kv(SETTING_BUCKET, REMOTE_INTERCEPT_KEY, payload)
    }

    /// Reads the persisted 3-tier Auto-Approve config (defaults to empty disabled config).
    pub fn get_auto_approve_config(&self) -> Result<AutoApproveConfig, CoreError> {
        let Some(raw) = self.get_kv(AUTO_APPROVE_BUCKET, AUTO_APPROVE_ID)? else {
            return Ok(AutoApproveConfig::default());
        };
        let parsed = serde_json::from_str::<AutoApproveConfig>(raw.trim()).map_err(|err| {
            CoreError::Sqlite(format!("invalid auto_approve_config payload: {err}"))
        })?;
        Ok(parsed.sanitized())
    }

    /// Persists the 3-tier Auto-Approve config into `auto_approve_config/default`.
    pub fn set_auto_approve_config(&self, cfg: &AutoApproveConfig) -> Result<(), CoreError> {
        let clean = cfg.sanitized();
        let payload = serde_json::to_string(&clean).map_err(|err| {
            CoreError::Parse(format!("failed to serialize auto_approve_config: {err}"))
        })?;
        self.set_kv(AUTO_APPROVE_BUCKET, AUTO_APPROVE_ID, &payload)
    }

    /// Reads persisted Desktop voice settings, returning normalized defaults when missing or corrupt.
    pub fn load_voice_settings(&self) -> Result<crate::voice::settings::VoiceSettings, CoreError> {
        let Some(raw) = self.get_kv(SETTING_BUCKET, VOICE_SETTINGS_KEY)? else {
            return Ok(crate::voice::settings::VoiceSettings::default());
        };
        Ok(
            serde_json::from_str::<crate::voice::settings::VoiceSettings>(raw.trim())
                .map(|s| s.normalize())
                .unwrap_or_default(),
        )
    }

    /// Persists normalized Desktop voice settings under `setting/voice_settings_v1`.
    pub fn save_voice_settings(
        &self,
        settings: &crate::voice::settings::VoiceSettings,
    ) -> Result<(), CoreError> {
        let normalized = settings.normalize();
        let payload = serde_json::to_string(&normalized).map_err(|err| {
            CoreError::Parse(format!("failed to serialize voice_settings: {err}"))
        })?;
        self.set_kv(SETTING_BUCKET, VOICE_SETTINGS_KEY, &payload)
    }

    /// Reads persisted Desktop notification settings, returning defaults when missing or corrupt.
    pub fn load_desktop_notification_settings(
        &self,
    ) -> Result<crate::desktop_notifications::settings::DesktopNotificationSettings, CoreError>
    {
        let Some(raw) = self.get_kv(SETTING_BUCKET, DESKTOP_NOTIFICATION_SETTINGS_KEY)? else {
            return Ok(
                crate::desktop_notifications::settings::DesktopNotificationSettings::default(),
            );
        };
        Ok(serde_json::from_str::<
            crate::desktop_notifications::settings::DesktopNotificationSettings,
        >(raw.trim())
        .unwrap_or_default())
    }

    /// Persists Desktop notification settings under `setting/desktop_notification_settings_v1`.
    pub fn save_desktop_notification_settings(
        &self,
        settings: &crate::desktop_notifications::settings::DesktopNotificationSettings,
    ) -> Result<(), CoreError> {
        let payload = serde_json::to_string(settings).map_err(|err| {
            CoreError::Parse(format!(
                "failed to serialize desktop_notification_settings: {err}"
            ))
        })?;
        self.set_kv(SETTING_BUCKET, DESKTOP_NOTIFICATION_SETTINGS_KEY, &payload)
    }

    /// Loads Tier-1 notification preferences, migrating legacy `desktop_notification_settings_v1`
    /// on first load if `notification_preferences_v1` is absent.
    pub fn load_notification_preferences(&self) -> Result<NotificationPreferences, CoreError> {
        self.with_transaction(|tx| {
            if let Some(raw) = tx.get_kv(SETTING_BUCKET, NOTIFICATION_PREFERENCES_KEY)? {
                return match serde_json::from_str::<NotificationPreferences>(raw.trim()) {
                    Ok(prefs) => Ok(prefs),
                    Err(err) => {
                        eprintln!(
                            "[agent-desk] warning: ignoring corrupt notification_preferences_v1: {err}"
                        );
                        Ok(NotificationPreferences::default())
                    }
                };
            }

            let Some(legacy_raw) = tx.get_kv(SETTING_BUCKET, DESKTOP_NOTIFICATION_SETTINGS_KEY)?
            else {
                return Ok(NotificationPreferences::default());
            };

            let legacy = match serde_json::from_str::<
                crate::desktop_notifications::settings::DesktopNotificationSettings,
            >(legacy_raw.trim())
            {
                Ok(settings) => settings,
                Err(err) => {
                    eprintln!(
                        "[agent-desk] warning: ignoring corrupt desktop_notification_settings_v1 during migration: {err}"
                    );
                    return Ok(NotificationPreferences::default());
                }
            };

            let migrated = NotificationPreferences::from_legacy_desktop_settings(&legacy);
            let payload = serde_json::to_string(&migrated).map_err(|err| {
                CoreError::Parse(format!(
                    "failed to serialize migrated notification_preferences_v1: {err}"
                ))
            })?;
            tx.set_kv(SETTING_BUCKET, NOTIFICATION_PREFERENCES_KEY, &payload)?;
            Ok(migrated)
        })
    }

    /// Persists Tier-1 notification preferences under `setting/notification_preferences_v1`.
    pub fn save_notification_preferences(
        &self,
        prefs: &NotificationPreferences,
    ) -> Result<(), CoreError> {
        let payload = serde_json::to_string(prefs).map_err(|err| {
            CoreError::Parse(format!(
                "failed to serialize notification_preferences_v1: {err}"
            ))
        })?;
        self.set_kv(SETTING_BUCKET, NOTIFICATION_PREFERENCES_KEY, &payload)
    }

    /// Records a notification using the default dedupe window, pruning oldest entries above 200.
    pub fn record_notification(
        &self,
        input: NewNotificationInput,
        now_ms: i64,
    ) -> Result<Option<NotificationRecord>, CoreError> {
        let conn = self.lock_conn();
        crate::notifications::store::record_notification_conn(&conn, input, now_ms, None)
    }

    /// Records a notification using an explicit dedupe window override, pruning oldest above 200.
    pub fn record_notification_with_dedupe(
        &self,
        input: NewNotificationInput,
        now_ms: i64,
        window: NotificationDedupeWindow,
    ) -> Result<Option<NotificationRecord>, CoreError> {
        let conn = self.lock_conn();
        crate::notifications::store::record_notification_conn(&conn, input, now_ms, Some(window))
    }

    /// Lists stored notifications ordered newest-first matching `filter`.
    pub fn list_notifications(
        &self,
        filter: &NotificationListFilter,
    ) -> Result<Vec<NotificationRecord>, CoreError> {
        let conn = self.lock_conn();
        crate::notifications::store::list_notifications_conn(&conn, filter)
    }

    /// Returns a single notification record by ID, if present.
    pub fn get_notification(&self, id: &str) -> Result<Option<NotificationRecord>, CoreError> {
        let conn = self.lock_conn();
        crate::notifications::store::get_notification_conn(&conn, id)
    }

    /// Returns the number of unread notifications currently retained in `state.db`.
    pub fn unread_notification_count(&self) -> Result<usize, CoreError> {
        let conn = self.lock_conn();
        crate::notifications::store::unread_notification_count_conn(&conn)
    }

    /// Marks a single notification as read if currently unread.
    pub fn mark_notification_read(&self, id: &str, now_ms: i64) -> Result<bool, CoreError> {
        let conn = self.lock_conn();
        crate::notifications::store::mark_notification_read_conn(&conn, id, now_ms)
    }

    /// Marks all unread notifications as read, returning how many rows changed.
    pub fn mark_all_notifications_read(&self, now_ms: i64) -> Result<usize, CoreError> {
        let conn = self.lock_conn();
        crate::notifications::store::mark_all_notifications_read_conn(&conn, now_ms)
    }

    /// Deletes a notification by ID, returning `true` when a row was removed.
    pub fn delete_notification(&self, id: &str) -> Result<bool, CoreError> {
        let conn = self.lock_conn();
        crate::notifications::store::delete_notification_conn(&conn, id)
    }

    /// Deletes all stored notifications, returning how many rows were removed.
    pub fn clear_notifications(&self) -> Result<usize, CoreError> {
        let conn = self.lock_conn();
        crate::notifications::store::clear_notifications_conn(&conn)
    }

    /// Reads persisted remote server settings (`None` when not yet saved).
    pub fn get_remote_server_settings(&self) -> Result<Option<RemoteServerSettings>, CoreError> {
        let Some(raw) = self.get_kv(SETTING_BUCKET, REMOTE_SERVER_SETTINGS_KEY)? else {
            return Ok(None);
        };
        let parsed = serde_json::from_str::<RemoteServerSettings>(raw.trim()).map_err(|err| {
            CoreError::Sqlite(format!("invalid remote_server_settings payload: {err}"))
        })?;
        Ok(Some(parsed))
    }

    /// Persists remote server settings into `setting/remote_server_settings`.
    pub fn set_remote_server_settings(
        &self,
        settings: &RemoteServerSettings,
    ) -> Result<(), CoreError> {
        let payload = serde_json::to_string(settings).map_err(|err| {
            CoreError::Parse(format!("failed to serialize remote_server_settings: {err}"))
        })?;
        self.set_kv(SETTING_BUCKET, REMOTE_SERVER_SETTINGS_KEY, &payload)
    }

    /// Reads the persisted default workspace directory (`None` when unset or blank).
    pub fn get_default_workspace_dir(&self) -> Result<Option<String>, CoreError> {
        self.get_optional_string_setting(DEFAULT_WORKSPACE_DIR_KEY)
    }

    /// Persists the default workspace directory into `setting/default_workspace_dir`.
    pub fn set_default_workspace_dir(&self, path: &str) -> Result<(), CoreError> {
        self.set_string_setting(DEFAULT_WORKSPACE_DIR_KEY, path.trim())
    }

    /// Reads the persisted default local editor ID (`None` when unset or blank).
    pub fn get_default_editor(&self) -> Result<Option<String>, CoreError> {
        self.get_optional_string_setting(DEFAULT_EDITOR_KEY)
    }

    /// Persists the default local editor ID into `setting/default_editor`.
    pub fn set_default_editor(&self, editor_id: &str) -> Result<(), CoreError> {
        self.set_string_setting(DEFAULT_EDITOR_KEY, editor_id.trim())
    }

    /// Reads persisted coding agent settings, normalizing invariants and recovering
    /// to defaults if the stored JSON is missing or corrupt.
    pub fn get_coding_agent_settings(
        &self,
    ) -> Result<crate::coding_agents::CodingAgentSettings, CoreError> {
        let Some(raw) = self.get_kv(SETTING_BUCKET, CODING_AGENT_SETTINGS_KEY)? else {
            return Ok(crate::coding_agents::CodingAgentSettings::default());
        };
        match serde_json::from_str::<crate::coding_agents::CodingAgentSettings>(raw.trim()) {
            Ok(mut settings) => {
                settings.normalize();
                Ok(settings)
            }
            Err(err) => {
                eprintln!("[agent-desk] warning: ignoring corrupt coding_agent_settings_v1: {err}");
                Ok(crate::coding_agents::CodingAgentSettings::default())
            }
        }
    }

    /// Normalizes and persists coding agent settings into `setting/coding_agent_settings_v1`.
    pub fn set_coding_agent_settings(
        &self,
        settings: &crate::coding_agents::CodingAgentSettings,
    ) -> Result<(), CoreError> {
        let mut normalized = settings.clone();
        normalized.normalize();
        let payload = serde_json::to_string(&normalized).map_err(|err| {
            CoreError::Parse(format!(
                "failed to serialize coding_agent_settings_v1: {err}"
            ))
        })?;
        self.set_kv(SETTING_BUCKET, CODING_AGENT_SETTINGS_KEY, &payload)
    }

    /// Reads persisted app updater settings, recovering to defaults when missing or corrupt.
    pub fn get_update_settings(&self) -> Result<crate::updater::UpdateSettings, CoreError> {
        let Some(raw) = self.get_kv(SETTING_BUCKET, crate::updater::UPDATE_SETTINGS_KEY)? else {
            return Ok(crate::updater::UpdateSettings::default());
        };
        match serde_json::from_str::<crate::updater::UpdateSettings>(raw.trim()) {
            Ok(mut settings) => {
                settings.normalize();
                Ok(settings)
            }
            Err(err) => {
                eprintln!("[agent-desk] warning: ignoring corrupt app_update_settings_v1: {err}");
                Ok(crate::updater::UpdateSettings::default())
            }
        }
    }

    /// Normalizes and persists app updater settings into `setting/app_update_settings_v1`.
    pub fn set_update_settings(
        &self,
        settings: &crate::updater::UpdateSettings,
    ) -> Result<(), CoreError> {
        let mut normalized = settings.clone();
        normalized.normalize();
        let payload = serde_json::to_string(&normalized).map_err(|err| {
            CoreError::Parse(format!("failed to serialize app_update_settings_v1: {err}"))
        })?;
        self.set_kv(
            SETTING_BUCKET,
            crate::updater::UPDATE_SETTINGS_KEY,
            &payload,
        )
    }

    fn get_optional_string_setting(&self, key: &str) -> Result<Option<String>, CoreError> {
        let Some(raw) = self.get_kv(SETTING_BUCKET, key)? else {
            return Ok(None);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let parsed = match serde_json::from_str::<String>(trimmed) {
            Ok(s) => s,
            Err(_) => trimmed.to_string(),
        };
        let clean = parsed.trim();
        if clean.is_empty() {
            Ok(None)
        } else {
            Ok(Some(clean.to_string()))
        }
    }

    fn set_string_setting(&self, key: &str, value: &str) -> Result<(), CoreError> {
        let payload = serde_json::to_string(value)
            .map_err(|err| CoreError::Parse(format!("failed to serialize setting {key}: {err}")))?;
        self.set_kv(SETTING_BUCKET, key, &payload)
    }

    fn lock_conn(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn get_kv_conn(conn: &Connection, bucket: &str, id: &str) -> Result<Option<String>, CoreError> {
    conn.query_row(
        "SELECT payload FROM kv_records WHERE bucket = ?1 AND id = ?2",
        params![bucket, id],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(sqlite_err)
}

fn set_kv_conn(conn: &Connection, bucket: &str, id: &str, payload: &str) -> Result<(), CoreError> {
    let updated_at = now_epoch_ms_string();
    conn.execute(
        "INSERT INTO kv_records (bucket, id, payload, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(bucket, id) DO UPDATE SET
             payload = excluded.payload,
             updated_at = excluded.updated_at",
        params![bucket, id, payload, updated_at],
    )
    .map_err(sqlite_err)?;
    Ok(())
}

fn delete_kv_conn(conn: &Connection, bucket: &str, id: &str) -> Result<(), CoreError> {
    conn.execute(
        "DELETE FROM kv_records WHERE bucket = ?1 AND id = ?2",
        params![bucket, id],
    )
    .map_err(sqlite_err)?;
    Ok(())
}

fn list_bucket_conn(conn: &Connection, bucket: &str) -> Result<Vec<(String, String)>, CoreError> {
    let mut stmt = conn
        .prepare("SELECT id, payload FROM kv_records WHERE bucket = ?1 ORDER BY id ASC")
        .map_err(sqlite_err)?;
    let rows = stmt
        .query_map(params![bucket], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(sqlite_err)?;

    let mut items = Vec::new();
    for row in rows {
        items.push(row.map_err(sqlite_err)?);
    }
    Ok(items)
}

fn sqlite_err(err: rusqlite::Error) -> CoreError {
    CoreError::Sqlite(err.to_string())
}

fn now_epoch_ms_string() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-settings-test-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            Self { path: dir }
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

    #[test]
    fn default_state_db_path_joins_agent_desk_dir_and_db_name() {
        assert_eq!(
            default_state_db_path(Path::new("/Users/dev")),
            PathBuf::from("/Users/dev/.agent-desk/state.db")
        );
        assert_eq!(
            default_state_db_path(Path::new("/Users/dev/")),
            PathBuf::from("/Users/dev/.agent-desk/state.db")
        );
    }

    #[test]
    fn open_creates_missing_parent_dirs_and_supports_kv_crud_and_listing() {
        let dir = TempDir::new("kv-crud");
        let db_path = dir.path().join("nested").join("dir").join("state.db");
        assert!(!db_path.exists());

        let store = SettingsStore::open(db_path.clone()).unwrap();
        assert!(db_path.exists());

        assert_eq!(store.get_kv("push", "sub-1").unwrap(), None);

        store.set_kv("push", "sub-b", r#"{"b":2}"#).unwrap();
        store.set_kv("push", "sub-a", r#"{"a":1}"#).unwrap();
        store.set_kv("other", "key-1", r#"{"x":9}"#).unwrap();

        assert_eq!(
            store.get_kv("push", "sub-a").unwrap().as_deref(),
            Some(r#"{"a":1}"#)
        );

        // Upsert overwrites existing payload cleanly.
        store.set_kv("push", "sub-a", r#"{"a":42}"#).unwrap();
        assert_eq!(
            store.get_kv("push", "sub-a").unwrap().as_deref(),
            Some(r#"{"a":42}"#)
        );

        // list_bucket returns entries ordered by id ASC for the requested bucket only.
        assert_eq!(
            store.list_bucket("push").unwrap(),
            vec![
                ("sub-a".to_string(), r#"{"a":42}"#.to_string()),
                ("sub-b".to_string(), r#"{"b":2}"#.to_string()),
            ]
        );

        // Delete removes only the targeted entry.
        store.delete_kv("push", "sub-a").unwrap();
        assert_eq!(store.get_kv("push", "sub-a").unwrap(), None);
        assert_eq!(
            store.list_bucket("push").unwrap(),
            vec![("sub-b".to_string(), r#"{"b":2}"#.to_string())]
        );
    }

    #[test]
    fn keep_awake_defaults_false_and_persists_across_reopen() {
        let dir = TempDir::new("keep-awake-persist");
        let db_path = dir.path().join("state.db");

        {
            let store = SettingsStore::open(db_path.clone()).unwrap();
            assert!(!store.get_keep_awake().unwrap());

            store.set_keep_awake(true).unwrap();
            assert!(store.get_keep_awake().unwrap());
            assert_eq!(
                store.get_kv("setting", "keep_awake").unwrap().as_deref(),
                Some("true")
            );
        }

        // Re-open the same database and verify persistence.
        {
            let store = SettingsStore::open(db_path.clone()).unwrap();
            assert!(store.get_keep_awake().unwrap());

            store.set_keep_awake(false).unwrap();
            assert!(!store.get_keep_awake().unwrap());
            assert_eq!(
                store.get_kv("setting", "keep_awake").unwrap().as_deref(),
                Some("false")
            );
        }

        // Malformed payload should return an explicit SQLite error.
        {
            let store = SettingsStore::open(db_path).unwrap();
            store.set_kv("setting", "keep_awake", "not-a-bool").unwrap();
            assert!(store.get_keep_awake().is_err());
        }
    }

    #[test]
    fn remote_intercept_defaults_false_and_persists_across_reopen() {
        let dir = TempDir::new("remote-intercept-persist");
        let db_path = dir.path().join("state.db");

        {
            let store = SettingsStore::open(db_path.clone()).unwrap();
            assert!(!store.get_remote_intercept().unwrap());

            store.set_remote_intercept(true).unwrap();
            assert!(store.get_remote_intercept().unwrap());
            assert_eq!(
                store
                    .get_kv("setting", "remote_intercept")
                    .unwrap()
                    .as_deref(),
                Some("true")
            );
        }

        // Re-open the same database and verify persistence.
        {
            let store = SettingsStore::open(db_path.clone()).unwrap();
            assert!(store.get_remote_intercept().unwrap());

            store.set_remote_intercept(false).unwrap();
            assert!(!store.get_remote_intercept().unwrap());
            assert_eq!(
                store
                    .get_kv("setting", "remote_intercept")
                    .unwrap()
                    .as_deref(),
                Some("false")
            );
        }

        // Malformed payload should return an explicit SQLite error.
        {
            let store = SettingsStore::open(db_path).unwrap();
            store
                .set_kv("setting", "remote_intercept", "not-a-bool")
                .unwrap();
            assert!(store.get_remote_intercept().is_err());
        }
    }

    #[test]
    fn auto_approve_config_defaults_sanitizes_and_persists_across_reopen() {
        let dir = TempDir::new("auto-approve-persist");
        let db_path = dir.path().join("state.db");

        {
            let store = SettingsStore::open(db_path.clone()).unwrap();
            assert_eq!(
                store.get_auto_approve_config().unwrap(),
                AutoApproveConfig::default()
            );

            let cfg = AutoApproveConfig {
                global: true,
                projects: std::collections::BTreeMap::from([
                    ("  Agent-Desk  ".to_string(), true),
                    ("ignored".to_string(), false),
                ]),
                sessions: std::collections::BTreeMap::from([
                    (" sess-1 ".to_string(), true),
                    ("off".to_string(), false),
                ]),
            };
            store.set_auto_approve_config(&cfg).unwrap();
        }

        {
            let store = SettingsStore::open(db_path.clone()).unwrap();
            let loaded = store.get_auto_approve_config().unwrap();
            assert!(loaded.global);
            assert_eq!(
                loaded.projects,
                std::collections::BTreeMap::from([("agent-desk".to_string(), true)])
            );
            assert_eq!(
                loaded.sessions,
                std::collections::BTreeMap::from([("sess-1".to_string(), true)])
            );
        }

        // Dirty manual KV payload is sanitized on load; invalid JSON returns error.
        {
            let store = SettingsStore::open(db_path).unwrap();
            store
                .set_kv(
                    AUTO_APPROVE_BUCKET,
                    AUTO_APPROVE_ID,
                    r#"{"global":false,"projects":{"MyProj":true,"off":false,"":true},"sessions":{" s2 ":true,"":true}}"#,
                )
                .unwrap();
            let sanitized = store.get_auto_approve_config().unwrap();
            assert!(!sanitized.global);
            assert_eq!(
                sanitized.projects,
                std::collections::BTreeMap::from([("myproj".to_string(), true)])
            );
            assert_eq!(
                sanitized.sessions,
                std::collections::BTreeMap::from([("s2".to_string(), true)])
            );

            store
                .set_kv(AUTO_APPROVE_BUCKET, AUTO_APPROVE_ID, "{bad-json")
                .unwrap();
            assert!(store.get_auto_approve_config().is_err());
        }
    }

    #[test]
    fn attachments_dir_resolves_beside_state_db() {
        let dir = TempDir::new("attachments-dir");
        let db_path = dir.path().join("state.db");
        let store = SettingsStore::open(db_path.clone()).unwrap();
        assert_eq!(store.db_path(), db_path.as_path());
        assert_eq!(store.attachments_dir(), dir.path().join("attachments"));
    }

    #[test]
    fn with_transaction_commits_and_rolls_back_on_error() {
        let dir = TempDir::new("with-transaction");
        let db_path = dir.path().join("state.db");
        let store = SettingsStore::open(db_path.clone()).unwrap();

        // Seed baseline values before transactions.
        store.set_kv("tx_bucket", "keep", r#"{"v":1}"#).unwrap();
        store.set_kv("tx_bucket", "remove", r#"{"v":2}"#).unwrap();

        // Successful transaction commits all writes atomically and sees uncommitted state inside closure.
        let committed_len = store
            .with_transaction(|tx| {
                tx.set_kv("tx_bucket", "added", r#"{"v":3}"#)?;
                tx.delete_kv("tx_bucket", "remove")?;
                assert_eq!(
                    tx.get_kv("tx_bucket", "added")?.as_deref(),
                    Some(r#"{"v":3}"#)
                );
                assert_eq!(tx.get_kv("tx_bucket", "remove")?, None);
                Ok(tx.list_bucket("tx_bucket")?.len())
            })
            .unwrap();
        assert_eq!(committed_len, 2);
        assert_eq!(
            store.list_bucket("tx_bucket").unwrap(),
            vec![
                ("added".to_string(), r#"{"v":3}"#.to_string()),
                ("keep".to_string(), r#"{"v":1}"#.to_string()),
            ]
        );

        // Failing transaction must roll back all partial writes and deletes.
        let err = store
            .with_transaction(|tx| {
                tx.set_kv("tx_bucket", "partial", r#"{"v":99}"#)?;
                tx.set_kv("tx_bucket", "keep", r#"{"v":999}"#)?;
                tx.delete_kv("tx_bucket", "added")?;
                Err::<(), CoreError>(CoreError::Parse("simulated tx failure".to_string()))
            })
            .unwrap_err();
        assert!(err.to_string().contains("simulated tx failure"));

        assert_eq!(
            store.list_bucket("tx_bucket").unwrap(),
            vec![
                ("added".to_string(), r#"{"v":3}"#.to_string()),
                ("keep".to_string(), r#"{"v":1}"#.to_string()),
            ]
        );

        // Reopen database to verify durability of commit and rollback on disk.
        drop(store);
        let reopened = SettingsStore::open(db_path).unwrap();
        assert_eq!(
            reopened.list_bucket("tx_bucket").unwrap(),
            vec![
                ("added".to_string(), r#"{"v":3}"#.to_string()),
                ("keep".to_string(), r#"{"v":1}"#.to_string()),
            ]
        );
    }

    #[test]
    fn remote_server_settings_roundtrip_and_default_when_absent() {
        let dir = TempDir::new("remote-settings-roundtrip");
        let db_path = dir.path().join("state.db");
        let store = SettingsStore::open(db_path).unwrap();

        assert_eq!(store.get_remote_server_settings().unwrap(), None);

        let settings = RemoteServerSettings {
            port: 8420,
            access_token: Some("AB23CD45".to_string()),
            node_name: "Mac Studio".to_string(),
            allowed_roots: vec!["/Users/dev/work".to_string()],
            auto_start_tunnel: true,
        };
        store.set_remote_server_settings(&settings).unwrap();
        assert_eq!(store.get_remote_server_settings().unwrap(), Some(settings));
    }

    #[test]
    fn remote_server_settings_validate_and_normalize_rules() {
        let home = PathBuf::from("/Users/dev");

        let zero_port = RemoteServerSettings {
            port: 0,
            ..Default::default()
        };
        assert!(zero_port.validate_and_normalize(&home).is_err());

        for bad_token in ["a\rb", "a\nb", "a;b", "a\0b"] {
            let s = RemoteServerSettings {
                access_token: Some(bad_token.to_string()),
                ..Default::default()
            };
            assert!(
                s.validate_and_normalize(&home).is_err(),
                "expected error for {bad_token:?}"
            );
        }

        let too_long_name = RemoteServerSettings {
            node_name: "x".repeat(MAX_NODE_NAME_CHARS + 1),
            ..Default::default()
        };
        assert!(too_long_name.validate_and_normalize(&home).is_err());

        let nul_root = RemoteServerSettings {
            allowed_roots: vec!["/tmp/a\0b".to_string()],
            ..Default::default()
        };
        assert!(nul_root.validate_and_normalize(&home).is_err());

        let messy = RemoteServerSettings {
            port: 7420,
            access_token: Some("   ".to_string()),
            node_name: "  My Mac  ".to_string(),
            allowed_roots: vec![
                "  ~/projects  ".to_string(),
                "".to_string(),
                "~".to_string(),
                "/Users/dev/projects".to_string(),
                "/opt/repos".to_string(),
            ],
            auto_start_tunnel: true,
        };
        let norm = messy.validate_and_normalize(&home).unwrap();
        assert_eq!(norm.access_token, None);
        assert_eq!(norm.node_name, "My Mac");
        assert_eq!(
            norm.allowed_roots,
            vec![
                "/Users/dev/projects".to_string(),
                "/Users/dev".to_string(),
                "/opt/repos".to_string(),
            ]
        );
        assert!(norm.auto_start_tunnel);
    }

    #[test]
    fn parse_roots_list_splits_commas_and_newlines() {
        assert_eq!(
            parse_roots_list("  ~/a, /tmp/b \n , /var/c\n\n"),
            vec!["~/a", "/tmp/b", "/var/c"]
        );
    }

    #[test]
    fn generate_access_pin_returns_unambiguous_8_char_codes() {
        const ALPHABET: &str = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        let mut seen = std::collections::HashSet::new();
        for _ in 0..20 {
            let pin = generate_access_pin();
            assert_eq!(pin.len(), 8);
            assert!(pin.chars().all(|c| ALPHABET.contains(c)), "bad pin: {pin}");
            seen.insert(pin);
        }
        assert!(seen.len() >= 18);
    }

    #[test]
    fn voice_settings_default_save_load_and_corrupt_json_fallback() {
        let dir = TempDir::new("voice-settings");
        let store = SettingsStore::open(dir.path().join("state.db")).unwrap();

        let initial = store.load_voice_settings().unwrap();
        assert_eq!(initial, crate::voice::settings::VoiceSettings::default());

        let dirty = crate::voice::settings::VoiceSettings {
            enabled: true,
            lang: crate::voice::settings::VoiceLang::EnUs,
            rate: 9.0,
            voice_uri: "Samantha".to_string(),
            ..crate::voice::settings::VoiceSettings::default()
        };
        store.save_voice_settings(&dirty).unwrap();

        let loaded = store.load_voice_settings().unwrap();
        assert!(loaded.enabled);
        assert_eq!(loaded.lang, crate::voice::settings::VoiceLang::EnUs);
        assert!((loaded.rate - 1.5).abs() < f32::EPSILON);
        assert_eq!(loaded.voice_uri, "Samantha");

        store
            .set_kv(SETTING_BUCKET, VOICE_SETTINGS_KEY, "{not valid json")
            .unwrap();
        let fallback = store.load_voice_settings().unwrap();
        assert_eq!(fallback, crate::voice::settings::VoiceSettings::default());
    }

    #[test]
    fn settings_store_roundtrips_and_recovers_from_corrupt_coding_agent_settings() {
        use crate::coding_agents::CodingAgentSettings;
        use crate::models::AgentType;

        let dir = TempDir::new("coding-agent-settings");
        let store = SettingsStore::open(dir.path().join("state.db")).unwrap();

        let initial = store.get_coding_agent_settings().unwrap();
        assert_eq!(initial, CodingAgentSettings::default());

        let mut dirty = CodingAgentSettings {
            default_agent: AgentType::Codex,
            disabled_agents: vec![AgentType::Codex, AgentType::Cline, AgentType::Cline],
            default_models: std::collections::BTreeMap::from([
                ("codex".to_string(), "  gpt-5-codex  ".to_string()),
                ("unknown".to_string(), "ignored".to_string()),
            ]),
        };
        store.set_coding_agent_settings(&dirty).unwrap();

        dirty.normalize();
        let loaded = store.get_coding_agent_settings().unwrap();
        assert_eq!(loaded, dirty);
        assert_eq!(loaded.default_agent, AgentType::Codex);
        assert_eq!(loaded.disabled_agents, vec![AgentType::Cline]);
        assert_eq!(
            loaded.default_model_for(&AgentType::Codex),
            Some("gpt-5-codex")
        );

        store
            .set_kv(SETTING_BUCKET, CODING_AGENT_SETTINGS_KEY, "{corrupt json")
            .unwrap();
        assert_eq!(
            store.get_coding_agent_settings().unwrap(),
            CodingAgentSettings::default()
        );
    }

    #[test]
    fn settings_store_update_settings_round_trip_and_corrupt_recovery() {
        use crate::updater::{UPDATE_SETTINGS_KEY, UpdateSettings};

        let dir = TempDir::new("update-settings");
        let store = SettingsStore::open(dir.path().join("state.db")).unwrap();

        let initial = store.get_update_settings().unwrap();
        assert_eq!(initial, UpdateSettings::default());
        assert_eq!(initial.repo, "");
        assert!(initial.auto_check);
        assert_eq!(initial.dismissed_version, None);

        let dirty = UpdateSettings {
            repo: "  owner/agent-desk  ".to_string(),
            auto_check: false,
            dismissed_version: Some("  0.2.0  ".to_string()),
        };
        store.set_update_settings(&dirty).unwrap();

        let loaded = store.get_update_settings().unwrap();
        assert_eq!(loaded.repo, "owner/agent-desk");
        assert!(!loaded.auto_check);
        assert_eq!(loaded.dismissed_version.as_deref(), Some("0.2.0"));

        // Verify blank dismissedVersion normalizes to None.
        let cleared = UpdateSettings {
            repo: "owner/agent-desk".to_string(),
            auto_check: true,
            dismissed_version: Some("   ".to_string()),
        };
        store.set_update_settings(&cleared).unwrap();
        let loaded = store.get_update_settings().unwrap();
        assert!(loaded.auto_check);
        assert_eq!(loaded.dismissed_version, None);

        // Corrupt JSON falls back cleanly to defaults.
        store
            .set_kv(SETTING_BUCKET, UPDATE_SETTINGS_KEY, "{corrupt json")
            .unwrap();
        assert_eq!(
            store.get_update_settings().unwrap(),
            UpdateSettings::default()
        );
    }

    #[test]
    fn settings_store_roundtrips_and_recovers_from_corrupt_desktop_notification_settings() {
        use crate::desktop_notifications::settings::DesktopNotificationSettings;

        let dir = TempDir::new("desktop-notif-settings");
        let store = SettingsStore::open(dir.path().join("state.db")).unwrap();
        assert_eq!(
            store.load_desktop_notification_settings().unwrap(),
            DesktopNotificationSettings::default()
        );
        let custom = DesktopNotificationSettings {
            enabled: true,
            sound: false,
            notify_done: true,
            notify_error: false,
            notify_permission: true,
        };
        store.save_desktop_notification_settings(&custom).unwrap();
        assert_eq!(store.load_desktop_notification_settings().unwrap(), custom);

        store
            .set_kv(
                SETTING_BUCKET,
                DESKTOP_NOTIFICATION_SETTINGS_KEY,
                "{bad json",
            )
            .unwrap();
        assert_eq!(
            store.load_desktop_notification_settings().unwrap(),
            DesktopNotificationSettings::default()
        );
    }

    #[test]
    fn settings_store_creates_notifications_table_and_indexes_on_fresh_and_preexisting_db() {
        let inspect = |db_path: &Path| {
            let conn = Connection::open(db_path).unwrap();
            let cols: Vec<String> = conn
                .prepare("PRAGMA table_info(notifications)")
                .unwrap()
                .query_map([], |row| row.get::<_, String>(1))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            assert_eq!(
                cols,
                vec![
                    "id",
                    "category",
                    "kind",
                    "severity",
                    "title",
                    "subtitle",
                    "body",
                    "project_name",
                    "created_at_ms",
                    "read_at_ms",
                    "dedupe_key",
                    "target_json",
                ]
            );
            let indexes: Vec<String> = conn
                .prepare(
                    "SELECT name FROM sqlite_master
                     WHERE type = 'index' AND tbl_name = 'notifications' AND name LIKE 'idx_%'
                     ORDER BY name ASC",
                )
                .unwrap()
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            assert_eq!(
                indexes,
                vec![
                    "idx_notifications_created_at",
                    "idx_notifications_dedupe_key",
                    "idx_notifications_read_at",
                ]
            );
        };

        // Fresh DB.
        let fresh_dir = TempDir::new("notif-schema-fresh");
        let fresh_db = fresh_dir.path().join("state.db");
        let _store = SettingsStore::open(fresh_db.clone()).unwrap();
        inspect(&fresh_db);

        // Pre-existing DB with only kv_records.
        let legacy_dir = TempDir::new("notif-schema-legacy");
        let legacy_db = legacy_dir.path().join("state.db");
        std::fs::create_dir_all(legacy_dir.path()).unwrap();
        {
            let conn = Connection::open(&legacy_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE kv_records (
                    bucket TEXT NOT NULL,
                    id TEXT NOT NULL,
                    payload TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    PRIMARY KEY (bucket, id)
                );
                INSERT INTO kv_records (bucket, id, payload, updated_at)
                VALUES ('setting', 'keep_awake', 'true', '1700000000000');",
            )
            .unwrap();
        }
        let upgraded = SettingsStore::open(legacy_db.clone()).unwrap();
        assert!(upgraded.get_keep_awake().unwrap());
        drop(upgraded);
        inspect(&legacy_db);
    }

    #[test]
    fn notification_preferences_migrates_legacy_desktop_settings_persists_and_recovers_corrupt_json()
     {
        use crate::desktop_notifications::settings::DesktopNotificationSettings;
        use crate::notifications::NotificationKind;

        // Fresh DB returns defaults without writing notification_preferences_v1.
        let fresh_dir = TempDir::new("notif-prefs-fresh");
        let fresh_store = SettingsStore::open(fresh_dir.path().join("state.db")).unwrap();
        assert_eq!(
            fresh_store.load_notification_preferences().unwrap(),
            NotificationPreferences::default()
        );
        assert_eq!(
            fresh_store
                .get_kv(SETTING_BUCKET, NOTIFICATION_PREFERENCES_KEY)
                .unwrap(),
            None
        );

        // Legacy desktop_notification_settings_v1 migrates on first load and persists.
        let legacy_dir = TempDir::new("notif-prefs-legacy");
        let legacy_db = legacy_dir.path().join("state.db");
        {
            let store = SettingsStore::open(legacy_db.clone()).unwrap();
            let legacy = DesktopNotificationSettings {
                enabled: false,
                sound: false,
                notify_done: false,
                notify_error: true,
                notify_permission: false,
            };
            store.save_desktop_notification_settings(&legacy).unwrap();

            let migrated = store.load_notification_preferences().unwrap();
            assert!(migrated.enabled);
            assert!(!migrated.allows_kind(NotificationKind::SessionDone));
            assert!(migrated.allows_kind(NotificationKind::SessionError));
            assert!(!migrated.allows_kind(NotificationKind::SessionPermission));
            assert!(migrated.allows_kind(NotificationKind::GitNewPr));
            assert!(migrated.allows_kind(NotificationKind::WorkflowCheckpoint));
            assert!(migrated.allows_kind(NotificationKind::WorkflowStatus));
            assert!(migrated.allows_kind(NotificationKind::AutomationStatus));
            assert!(migrated.allows_kind(NotificationKind::AppUpdate));

            // Subsequent edit to legacy key must not overwrite migrated notification_preferences_v1.
            store
                .save_desktop_notification_settings(&DesktopNotificationSettings::default())
                .unwrap();
            assert_eq!(store.load_notification_preferences().unwrap(), migrated);

            let saved = NotificationPreferences {
                enabled: true,
                git_new_pr: false,
                app_update: false,
                ..migrated
            };
            store.save_notification_preferences(&saved).unwrap();
        }

        // Reopen verifies persistence and corrupt JSON recovery.
        {
            let store = SettingsStore::open(legacy_db.clone()).unwrap();
            let loaded = store.load_notification_preferences().unwrap();
            assert!(!loaded.session_done);
            assert!(loaded.session_error);
            assert!(!loaded.session_permission);
            assert!(!loaded.git_new_pr);
            assert!(!loaded.app_update);

            store
                .set_kv(SETTING_BUCKET, NOTIFICATION_PREFERENCES_KEY, "{bad-json")
                .unwrap();
            assert_eq!(
                store.load_notification_preferences().unwrap(),
                NotificationPreferences::default()
            );
        }

        // Corrupt legacy desktop settings (with notification_preferences_v1 absent) recovers cleanly.
        let corrupt_legacy_dir = TempDir::new("notif-prefs-corrupt-legacy");
        let corrupt_store =
            SettingsStore::open(corrupt_legacy_dir.path().join("state.db")).unwrap();
        corrupt_store
            .set_kv(
                SETTING_BUCKET,
                DESKTOP_NOTIFICATION_SETTINGS_KEY,
                "{bad-legacy",
            )
            .unwrap();
        assert_eq!(
            corrupt_store.load_notification_preferences().unwrap(),
            NotificationPreferences::default()
        );
    }

    #[test]
    fn settings_store_notification_history_end_to_end_persists_across_reopen() {
        use crate::notifications::{NotificationKind, NotificationTarget};

        let dir = TempDir::new("notif-e2e");
        let db_path = dir.path().join("state.db");
        let base_ts = 1_700_000_000_000;

        let (id1, id2) = {
            let store = SettingsStore::open(db_path.clone()).unwrap();
            let r1 = store
                .record_notification(
                    NewNotificationInput {
                        kind: NotificationKind::AppUpdate,
                        severity: None,
                        title: "Update 0.7.0".into(),
                        subtitle: None,
                        body: "Ready".into(),
                        project_name: None,
                        target: Some(NotificationTarget::AppUpdate {
                            version: "0.7.0".into(),
                        }),
                        dedupe_key: Some("app-update:0.7.0".into()),
                        created_at_ms: Some(base_ts + 1),
                    },
                    base_ts + 1,
                )
                .unwrap()
                .unwrap();
            let r2 = store
                .record_notification(
                    NewNotificationInput {
                        kind: NotificationKind::GitNewPr,
                        severity: None,
                        title: "PR #12".into(),
                        subtitle: Some("acme/app".into()),
                        body: "Review needed".into(),
                        project_name: Some("app".into()),
                        target: Some(NotificationTarget::PullRequest {
                            repo_id: "repo-1".into(),
                            number: 12,
                        }),
                        dedupe_key: Some("git-pr:repo-1:12".into()),
                        created_at_ms: Some(base_ts + 2),
                    },
                    base_ts + 2,
                )
                .unwrap()
                .unwrap();
            assert!(store.mark_notification_read(&r1.id, base_ts + 50).unwrap());
            (r1.id, r2.id)
        };

        let reopened = SettingsStore::open(db_path).unwrap();
        assert_eq!(reopened.unread_notification_count().unwrap(), 1);
        let listed = reopened
            .list_notifications(&NotificationListFilter::default())
            .unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, id2);
        assert_eq!(listed[1].id, id1);
        assert_eq!(
            reopened.get_notification(&id1).unwrap().unwrap().read_at_ms,
            Some(base_ts + 50)
        );
        // Exact dedupe persists across reopen.
        let dup = reopened
            .record_notification(
                NewNotificationInput {
                    kind: NotificationKind::AppUpdate,
                    severity: None,
                    title: "Update 0.7.0".into(),
                    subtitle: None,
                    body: "Ready".into(),
                    project_name: None,
                    target: None,
                    dedupe_key: Some("app-update:0.7.0".into()),
                    created_at_ms: Some(base_ts + 999),
                },
                base_ts + 999,
            )
            .unwrap();
        assert_eq!(dup, None);

        assert!(reopened.delete_notification(&id2).unwrap());
        assert_eq!(reopened.unread_notification_count().unwrap(), 0);
        assert_eq!(reopened.clear_notifications().unwrap(), 1);
    }

    #[test]
    fn settings_store_open_error_includes_path_and_code() {
        let dir = TempDir::new("open-err-dir");
        std::fs::create_dir_all(dir.path()).unwrap();
        let err = SettingsStore::open(dir.path().to_path_buf()).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains(&dir.path().display().to_string()),
            "expected db path in error message, got: {msg}"
        );
        assert!(
            msg.contains("code="),
            "expected SQLite error code in error message, got: {msg}"
        );
    }
}
