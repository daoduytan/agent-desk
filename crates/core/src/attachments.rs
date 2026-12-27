//! Prompt attachment storage, magic-byte validation, rehydration, and cleanup.
//!
//! Managed uploads live under `<state.db parent>/attachments/<id>/<safeName>`
//! (`0o600` on Unix) with metadata rows in `state.db`'s `attachment` bucket.
//! `~/.agent-manager/hub.db` and `~/.agent-manager/attachments/` are strictly
//! read-only fallbacks for sessions created by the legacy `agent-manager`.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::antigravity::strip_handoff_context;
use crate::hub_reader::{load_hub_attachment_record, load_hub_message_attachment_bindings};
use crate::models::{
    ChatMessage, CoreError, PromptAttachment, deserialize_null_default, deserialize_timestamp_ms,
};
use crate::settings_store::{SettingsStore, SettingsTx};
use crate::workflow::{WorkflowStepRun, WorkflowStepSpec};

/// `kind` value for uploaded prompt attachments stored under `~/.agent-desk/attachments/`.
pub const ATTACHMENT_KIND_UPLOAD: &str = "upload";
/// `kind` value for workspace-relative file references resolved at dispatch time.
pub const ATTACHMENT_KIND_WORKSPACE: &str = "workspace";
/// Maximum number of attachments allowed on a single prompt.
pub const MAX_PROMPT_ATTACHMENTS: usize = 10;
/// Maximum byte size for a raster image upload (10 MiB).
pub const MAX_IMAGE_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;
/// Maximum byte size for a UTF-8 text/code upload (2 MiB).
pub const MAX_TEXT_ATTACHMENT_BYTES: usize = 2 * 1024 * 1024;
/// Maximum Unicode scalar values kept in a sanitized attachment filename.
pub const MAX_ATTACHMENT_FILENAME_CHARS: usize = 120;
/// Fallback prompt text dispatched when a turn carries attachments but no text.
pub const EMPTY_ATTACHMENT_PROMPT_FALLBACK: &str = "Please inspect the attached file(s).";
/// Age after which unbound draft uploads are swept (24 hours).
pub const ATTACHMENT_ORPHAN_MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;
/// `kv_records` bucket storing `AttachmentRecord` payloads keyed by attachment ID.
pub const BUCKET_ATTACHMENT: &str = "attachment";
/// `kv_records` bucket storing per-session `Vec<MessageAttachmentBinding>` payloads.
pub const BUCKET_SESSION_MSG_ATTACHMENTS: &str = "session_msg_attachments";

const BUCKET_DELETED_SESSION: &str = "deleted_session";
const SUPPORTED_RASTER_MIMES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];
const TEXT_MIME: &str = "text/plain; charset=utf-8";

/// Errors returned by attachment storage, validation, binding, and cleanup operations.
#[derive(Debug)]
pub enum AttachmentError {
    NotFound { code: &'static str, message: String },
    Invalid { code: &'static str, message: String },
    TooLarge { code: &'static str, message: String },
    Forbidden { code: &'static str, message: String },
    Conflict { code: &'static str, message: String },
    Storage(CoreError),
}

impl AttachmentError {
    /// Returns the machine-readable error code for API consumers, if any.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::NotFound { code, .. }
            | Self::Invalid { code, .. }
            | Self::TooLarge { code, .. }
            | Self::Forbidden { code, .. }
            | Self::Conflict { code, .. } => Some(code),
            Self::Storage(_) => None,
        }
    }
}

impl fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { message, .. }
            | Self::Invalid { message, .. }
            | Self::TooLarge { message, .. }
            | Self::Forbidden { message, .. }
            | Self::Conflict { message, .. } => f.write_str(message),
            Self::Storage(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for AttachmentError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(err) => Some(err),
            _ => None,
        }
    }
}

impl From<CoreError> for AttachmentError {
    fn from(err: CoreError) -> Self {
        Self::Storage(err)
    }
}

fn not_found(message: impl Into<String>) -> AttachmentError {
    AttachmentError::NotFound {
        code: "attachment_not_found",
        message: message.into(),
    }
}

fn session_not_found() -> AttachmentError {
    AttachmentError::NotFound {
        code: "session_not_found",
        message: "Session not found".to_string(),
    }
}

fn invalid(code: &'static str, message: impl Into<String>) -> AttachmentError {
    AttachmentError::Invalid {
        code,
        message: message.into(),
    }
}

fn too_large(message: impl Into<String>) -> AttachmentError {
    AttachmentError::TooLarge {
        code: "attachment_too_large",
        message: message.into(),
    }
}

fn forbidden(message: impl Into<String>) -> AttachmentError {
    AttachmentError::Forbidden {
        code: "attachment_forbidden",
        message: message.into(),
    }
}

fn conflict(message: impl Into<String>) -> AttachmentError {
    AttachmentError::Conflict {
        code: "attachment_bound",
        message: message.into(),
    }
}

fn storage_err(err: impl Into<CoreError>) -> AttachmentError {
    AttachmentError::Storage(err.into())
}

fn io_storage(err: std::io::Error) -> AttachmentError {
    storage_err(CoreError::Io(err))
}

/// Lifecycle status of a stored upload (`draft` until bound to a session/turn).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentStatus {
    #[default]
    Draft,
    Bound,
}

/// Persisted metadata for a managed upload, stored in `state.db` (or legacy `hub.db`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AttachmentRecord {
    pub attachment: PromptAttachment,
    pub disk_path: String,
    pub status: AttachmentStatus,
    pub session_id: String,
    pub workflow_run_id: String,
    #[serde(
        rename = "createdAt",
        alias = "createdAtMs",
        alias = "created_at_ms",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub created_at_ms: i64,
}

/// An attachment resolved to a verified on-disk path for ACP dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPromptAttachment {
    pub attachment: PromptAttachment,
    pub abs_path: PathBuf,
}

/// Per-session mapping between a dispatched user prompt and its attachments so
/// transcript reloads can rehydrate chips/thumbnails.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MessageAttachmentBinding {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub session_id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub clean_content: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub dispatched_content: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub normalized_match_keys: Vec<String>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub baseline_user_count: usize,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub attachments: Vec<PromptAttachment>,
    #[serde(
        rename = "createdAt",
        alias = "createdAtMs",
        alias = "created_at_ms",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub created_at_ms: i64,
}

/// Normalizes a MIME type to its lowercase base segment (drops `; charset=...`).
pub fn normalize_mime_base(mime_type: &str) -> String {
    mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// Returns `true` only for the four supported raster image MIME types.
pub fn is_supported_raster_image_mime(mime_type: &str) -> bool {
    let base = normalize_mime_base(mime_type);
    SUPPORTED_RASTER_MIMES.contains(&base.as_str())
}

/// Detects a supported raster image MIME type from magic bytes only.
pub fn detect_raster_image_mime(data: &[u8]) -> Option<&'static str> {
    const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if data.len() >= PNG_MAGIC.len() && data[..PNG_MAGIC.len()] == PNG_MAGIC {
        return Some("image/png");
    }
    if data.len() >= 3 && data[0] == 0xFF && data[1] == 0xD8 && data[2] == 0xFF {
        return Some("image/jpeg");
    }
    if data.len() >= 6 && (&data[..6] == b"GIF87a" || &data[..6] == b"GIF89a") {
        return Some("image/gif");
    }
    if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

/// Lowercased file extension (including the dot) of a sanitized basename.
fn file_extension(name: &str) -> String {
    match name.rfind('.') {
        Some(idx) if idx > 0 || name.starts_with('.') => name[idx..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// Extensions that may never be uploaded (binaries, images-by-extension,
/// archives, office docs, media, fonts, datastores).
const DISALLOWED_UPLOAD_EXTENSIONS: &[&str] = &[
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".ico", ".bmp", ".tiff", ".tif", ".avif", ".heic",
    ".pdf", ".zip", ".tar", ".gz", ".tgz", ".bz2", ".xz", ".7z", ".rar", ".doc", ".docx", ".xls",
    ".xlsx", ".ppt", ".pptx", ".wasm", ".exe", ".dll", ".so", ".dylib", ".bin", ".o", ".a",
    ".class", ".jar", ".pyc", ".pyo", ".db", ".sqlite", ".sqlite3", ".woff", ".woff2", ".ttf",
    ".otf", ".eot", ".mp3", ".mp4", ".mov", ".avi", ".mkv", ".wav", ".flac", ".ogg", ".webm",
];

fn has_blocked_binary_magic(data: &[u8]) -> bool {
    const BLOCKED_PREFIXES: &[&[u8]] = &[
        b"%PDF-",
        b"PK\x03\x04",
        b"\x1f\x8b",
        b"Rar!",
        b"7z\xbc\xaf\x27\x1c",
        b"\x00asm",
        b"SQLite format 3\x00",
        b"\x7fELF",
        b"MZ",
        b"\xcf\xfa\xed\xfe",
        b"\xfe\xed\xfa\xcf",
        b"\xce\xfa\xed\xfe",
        b"\xca\xfe\xba\xbe",
        b"II*\x00",
        b"MM\x00*",
        b"BM",
        b"\x00\x00\x01\x00",
        b"ID3",
        b"OggS",
        b"fLaC",
    ];
    BLOCKED_PREFIXES
        .iter()
        .any(|prefix| data.len() >= prefix.len() && data.starts_with(prefix))
}

/// Sanitizes an uploaded filename: basename only, control/slash chars stripped,
/// at most [`MAX_ATTACHMENT_FILENAME_CHARS`] Unicode scalar values with the
/// extension preserved when it is `<= 16` chars.
pub fn sanitize_attachment_filename(original_name: &str) -> String {
    let normalized = original_name.replace('\\', "/");
    let base = normalized.rsplit('/').next().unwrap_or("");
    if base.is_empty() || base == "." || base == ".." || base == "/" {
        return "attachment".to_string();
    }

    let filtered: String = base
        .chars()
        .filter(|c| !(*c < ' ' || *c == '\x7f' || *c == '/' || *c == '\\'))
        .collect();
    let cleaned = filtered.trim().to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return "attachment".to_string();
    }

    let mut result = cleaned;
    if result.chars().count() > MAX_ATTACHMENT_FILENAME_CHARS {
        let mut ext = file_extension(&result);
        if ext.chars().count() > 16 {
            ext.clear();
        }
        let stem = result
            .strip_suffix(ext.as_str())
            .unwrap_or(result.as_str())
            .to_string();
        let ext_len = ext.chars().count();
        let max_stem = MAX_ATTACHMENT_FILENAME_CHARS.saturating_sub(ext_len).max(1);
        let truncated: String = stem.chars().take(max_stem).collect();
        result = format!("{truncated}{ext}");
    }
    if result.is_empty() || result == "." || result == ".." {
        return "attachment".to_string();
    }
    result
}

/// Classifies uploaded bytes into `(mime_type, is_image)` enforcing raster
/// magic-byte sniffing, binary magic/extension blocklists, and size limits.
pub fn classify_uploaded_attachment(
    safe_name: &str,
    data: &[u8],
) -> Result<(String, bool), AttachmentError> {
    if let Some(mime) = detect_raster_image_mime(data) {
        if data.len() > MAX_IMAGE_ATTACHMENT_BYTES {
            return Err(too_large(format!(
                "Image attachment exceeds {} bytes",
                MAX_IMAGE_ATTACHMENT_BYTES
            )));
        }
        return Ok((mime.to_string(), true));
    }

    if has_blocked_binary_magic(data) {
        return Err(invalid(
            "unsupported_attachment_type",
            "Binary file type is not supported as a prompt attachment",
        ));
    }

    let ext = file_extension(safe_name);
    if DISALLOWED_UPLOAD_EXTENSIONS.contains(&ext.as_str())
        || safe_name.eq_ignore_ascii_case(".ds_store")
    {
        return Err(invalid(
            "unsupported_attachment_type",
            format!("File type '{ext}' is not supported as a prompt attachment"),
        ));
    }

    if data.len() > MAX_TEXT_ATTACHMENT_BYTES {
        return Err(too_large(format!(
            "Text attachment exceeds {} bytes",
            MAX_TEXT_ATTACHMENT_BYTES
        )));
    }
    if data.contains(&0x00) || std::str::from_utf8(data).is_err() {
        return Err(invalid(
            "invalid_attachment",
            "Attachment is not valid UTF-8 text",
        ));
    }
    Ok((TEXT_MIME.to_string(), false))
}

fn new_attachment_id(store: &SettingsStore) -> Result<String, AttachmentError> {
    let mut rng = rand::rngs::OsRng;
    for _ in 0..16 {
        let mut buf = [0u8; 12];
        rng.fill_bytes(&mut buf);
        let hex: String = buf.iter().map(|b| format!("{b:02x}")).collect();
        let id = format!("att-{hex}");
        if store.get_kv(BUCKET_ATTACHMENT, &id)?.is_none() {
            return Ok(id);
        }
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Ok(format!("att-{nanos:x}"))
}

fn new_binding_id() -> String {
    let mut rng = rand::rngs::OsRng;
    let mut buf = [0u8; 8];
    rng.fill_bytes(&mut buf);
    let hex: String = buf.iter().map(|b| format!("{b:02x}")).collect();
    format!("mbind-{hex}")
}

fn parse_attachment_record(raw: &str) -> Result<AttachmentRecord, AttachmentError> {
    serde_json::from_str::<AttachmentRecord>(raw).map_err(|err| {
        storage_err(CoreError::Parse(format!(
            "corrupt attachment record payload: {err}"
        )))
    })
}

fn attachment_record_json(rec: &AttachmentRecord) -> Result<String, AttachmentError> {
    serde_json::to_string(rec).map_err(|err| {
        storage_err(CoreError::Parse(format!(
            "failed to serialize attachment record: {err}"
        )))
    })
}

/// Validates and stores an uploaded file under
/// `<attachments_dir>/<id>/<safeName>` (`0o600` on Unix) as a `Draft` record.
pub fn save_uploaded_attachment(
    store: &SettingsStore,
    original_name: &str,
    data: &[u8],
    now_ms: i64,
) -> Result<AttachmentRecord, AttachmentError> {
    let safe_name = sanitize_attachment_filename(original_name);
    let (mime_type, is_image) = classify_uploaded_attachment(&safe_name, data)?;
    let id = new_attachment_id(store)?;

    let attachments_dir = store.attachments_dir();
    let att_dir = attachments_dir.join(&id);
    let disk_path = att_dir.join(&safe_name);
    fs::create_dir_all(&att_dir).map_err(io_storage)?;

    let write_result = (|| -> Result<(), std::io::Error> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&disk_path)?;
        file.write_all(data)
    })();
    if let Err(err) = write_result {
        let _ = fs::remove_dir_all(&att_dir);
        return Err(io_storage(err));
    }

    let rec = AttachmentRecord {
        attachment: PromptAttachment {
            id: id.clone(),
            kind: ATTACHMENT_KIND_UPLOAD.to_string(),
            name: safe_name,
            rel_path: String::new(),
            mime_type,
            size_bytes: data.len() as i64,
            is_image,
        },
        disk_path: disk_path.display().to_string(),
        status: AttachmentStatus::Draft,
        session_id: String::new(),
        workflow_run_id: String::new(),
        created_at_ms: now_ms,
    };
    let payload = attachment_record_json(&rec)?;
    if let Err(err) = store.set_kv(BUCKET_ATTACHMENT, &id, &payload) {
        let _ = fs::remove_dir_all(&att_dir);
        return Err(storage_err(err));
    }
    Ok(rec)
}

/// Reads an `AttachmentRecord` from `state.db` by attachment ID.
pub fn get_attachment_record(
    store: &SettingsStore,
    id: &str,
) -> Result<Option<AttachmentRecord>, AttachmentError> {
    let id = id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    let Some(raw) = store.get_kv(BUCKET_ATTACHMENT, id)? else {
        return Ok(None);
    };
    parse_attachment_record(&raw).map(Some)
}

/// Reads an attachment record from `state.db` first, then falls back to a
/// strictly read-only lookup in legacy `hub.db` plus its sibling
/// `attachments/` directory. Never writes to `hub.db`.
pub fn get_attachment_record_with_hub_fallback(
    store_opt: Option<&SettingsStore>,
    hub_db: &Path,
    id: &str,
) -> Result<Option<(AttachmentRecord, PathBuf)>, AttachmentError> {
    if let Some(store) = store_opt
        && let Some(rec) = get_attachment_record(store, id)?
    {
        return Ok(Some((rec, store.attachments_dir())));
    }
    if let Some(rec) = load_hub_attachment_record(hub_db, id).map_err(AttachmentError::Storage)? {
        let base = hub_db
            .parent()
            .map(|p| p.join("attachments"))
            .unwrap_or_else(|| PathBuf::from("attachments"));
        return Ok(Some((rec, base)));
    }
    Ok(None)
}

/// Reads and verifies an uploaded attachment file: canonical-path containment
/// inside `attachments_dir`, regular-file check, and bounded size re-check.
pub fn read_verified_upload_attachment(
    attachments_dir: &Path,
    rec: &AttachmentRecord,
) -> Result<Vec<u8>, AttachmentError> {
    if rec.disk_path.trim().is_empty() {
        return Err(not_found("Attachment has no stored file"));
    }
    let eval_base = match fs::canonicalize(attachments_dir) {
        Ok(path) => path,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(not_found("Attachments directory not found"));
        }
        Err(err) => return Err(forbidden(format!("Cannot resolve attachments dir: {err}"))),
    };
    let eval_disk = match fs::canonicalize(&rec.disk_path) {
        Ok(path) => path,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(not_found("Attachment file not found"));
        }
        Err(err) => return Err(forbidden(format!("Cannot resolve attachment path: {err}"))),
    };
    if eval_disk == eval_base || !eval_disk.starts_with(&eval_base) {
        return Err(forbidden("Attachment path escapes attachments directory"));
    }
    let meta = fs::metadata(&eval_disk).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            not_found("Attachment file not found")
        } else {
            forbidden(format!("Cannot stat attachment file: {err}"))
        }
    })?;
    if !meta.is_file() {
        return Err(invalid(
            "invalid_attachment",
            "Attachment path is not a regular file",
        ));
    }
    let max_bytes = if rec.attachment.is_image {
        MAX_IMAGE_ATTACHMENT_BYTES
    } else {
        MAX_TEXT_ATTACHMENT_BYTES
    };
    let file = fs::File::open(&eval_disk).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            not_found("Attachment file not found")
        } else {
            forbidden(format!("Cannot open attachment file: {err}"))
        }
    })?;
    let mut buf = Vec::new();
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(io_storage)?;
    if buf.len() > max_bytes {
        return Err(too_large(format!("Attachment exceeds {} bytes", max_bytes)));
    }
    Ok(buf)
}

/// Collects deduped upload attachment IDs referenced by workflow step specs.
pub fn collect_upload_attachment_ids(steps: &[WorkflowStepSpec]) -> Vec<String> {
    let mut out = Vec::new();
    for step in steps {
        for att in &step.attachments {
            if att.kind != ATTACHMENT_KIND_UPLOAD {
                continue;
            }
            let id = att.id.trim();
            if id.is_empty() {
                continue;
            }
            if !out.iter().any(|existing: &String| existing == id) {
                out.push(id.to_string());
            }
        }
    }
    out
}

/// Collects upload attachment IDs referenced by workflow step runs.
pub fn collect_upload_ids_from_step_runs(steps: &[WorkflowStepRun]) -> HashSet<String> {
    let mut out = HashSet::new();
    for step in steps {
        for att in &step.spec.attachments {
            if att.kind != ATTACHMENT_KIND_UPLOAD {
                continue;
            }
            let id = att.id.trim();
            if !id.is_empty() {
                out.insert(id.to_string());
            }
        }
    }
    out
}

/// Binds upload attachment IDs to a workflow run inside an existing transaction.
/// Allows draft unowned records or records already bound to the same workflow run.
/// Returns nested Result so callers inside `SettingsStore::with_transaction` can propagate.
pub fn bind_attachments_to_workflow_run_in_tx(
    tx: &SettingsTx<'_>,
    workflow_run_id: &str,
    ids: &[String],
) -> Result<Result<(), AttachmentError>, CoreError> {
    let wrid = workflow_run_id.trim();
    if wrid.is_empty() {
        return Ok(Err(invalid(
            "invalid_workflow_run_id",
            "Workflow run id is required",
        )));
    }
    let mut unique: Vec<String> = Vec::new();
    for id in ids {
        let trimmed = id.trim();
        if !trimmed.is_empty() && !unique.iter().any(|u| u == trimmed) {
            unique.push(trimmed.to_string());
        }
    }
    for id in &unique {
        let Some(raw) = tx.get_kv(BUCKET_ATTACHMENT, id)? else {
            return Ok(Err(not_found(format!("Attachment '{id}' not found"))));
        };
        let mut rec = match parse_attachment_record(&raw) {
            Ok(r) => r,
            Err(e) => return Ok(Err(e)),
        };
        let rec_session = rec.session_id.trim().to_string();
        let rec_run = rec.workflow_run_id.trim().to_string();
        let is_unowned_draft =
            rec.status == AttachmentStatus::Draft && rec_session.is_empty() && rec_run.is_empty();
        let is_same_run = rec_run == wrid;
        if !(is_unowned_draft || is_same_run) {
            return Ok(Err(conflict(format!(
                "Attachment '{id}' is already bound to another session"
            ))));
        }
        if rec_run.is_empty() || rec.status == AttachmentStatus::Draft {
            rec.status = AttachmentStatus::Bound;
            rec.workflow_run_id = wrid.to_string();
            let payload = match attachment_record_json(&rec) {
                Ok(p) => p,
                Err(e) => return Ok(Err(e)),
            };
            tx.set_kv(BUCKET_ATTACHMENT, id, &payload)?;
        }
    }
    Ok(Ok(()))
}

/// Binds upload attachment IDs to a workflow run (non-transactional wrapper).
pub fn bind_attachments_to_workflow_run(
    store: &SettingsStore,
    workflow_run_id: &str,
    ids: &[String],
) -> Result<(), AttachmentError> {
    store.with_transaction(|tx| bind_attachments_to_workflow_run_in_tx(tx, workflow_run_id, ids))?
}

/// Marks workflow-owned uploads as belonging to `session_id` when they were not yet linked.
pub fn attach_workflow_uploads_to_session(
    store: &SettingsStore,
    workflow_run_id: &str,
    session_id: &str,
    ids: &[String],
) -> Result<(), AttachmentError> {
    let wrid = workflow_run_id.trim();
    let sid = session_id.trim();
    if wrid.is_empty() || sid.is_empty() {
        return Ok(());
    }
    let mut unique: Vec<String> = Vec::new();
    for id in ids {
        let trimmed = id.trim();
        if !trimmed.is_empty() && !unique.iter().any(|u| u == trimmed) {
            unique.push(trimmed.to_string());
        }
    }
    if unique.is_empty() {
        return Ok(());
    }
    store.with_transaction(|tx| {
        for id in &unique {
            let Some(raw) = tx.get_kv(BUCKET_ATTACHMENT, id)? else {
                return Ok(Err(not_found(format!("Attachment '{id}' not found"))));
            };
            let mut rec = match parse_attachment_record(&raw) {
                Ok(r) => r,
                Err(e) => return Ok(Err(e)),
            };
            if rec.workflow_run_id.trim() != wrid {
                return Ok(Err(conflict(format!(
                    "Attachment '{id}' is already bound to another session"
                ))));
            }
            if rec.session_id.trim().is_empty() {
                rec.status = AttachmentStatus::Bound;
                rec.session_id = sid.to_string();
                let payload = match attachment_record_json(&rec) {
                    Ok(p) => p,
                    Err(e) => return Ok(Err(e)),
                };
                tx.set_kv(BUCKET_ATTACHMENT, id, &payload)?;
            }
        }
        Ok(Ok(()))
    })?
}

/// Releases workflow-run bindings back to `Draft` for the given upload IDs.
/// Used to roll back `bind_attachments_to_workflow_run*` when run creation fails
/// after binding. Only touches records still owned by `workflow_run_id` with no
/// session link; records already attached to a session are left untouched.
pub fn unbind_workflow_uploads(
    store: &SettingsStore,
    workflow_run_id: &str,
    ids: &[String],
) -> Result<(), AttachmentError> {
    let wrid = workflow_run_id.trim();
    if wrid.is_empty() {
        return Ok(());
    }
    let mut unique: Vec<String> = Vec::new();
    for id in ids {
        let trimmed = id.trim();
        if !trimmed.is_empty() && !unique.iter().any(|u| u == trimmed) {
            unique.push(trimmed.to_string());
        }
    }
    if unique.is_empty() {
        return Ok(());
    }
    store.with_transaction(|tx| {
        for id in &unique {
            let Some(raw) = tx.get_kv(BUCKET_ATTACHMENT, id)? else {
                continue;
            };
            let mut rec = match parse_attachment_record(&raw) {
                Ok(r) => r,
                Err(e) => return Ok(Err(e)),
            };
            if rec.workflow_run_id.trim() != wrid || !rec.session_id.trim().is_empty() {
                continue;
            }
            rec.status = AttachmentStatus::Draft;
            rec.workflow_run_id.clear();
            let payload = match attachment_record_json(&rec) {
                Ok(p) => p,
                Err(e) => return Ok(Err(e)),
            };
            tx.set_kv(BUCKET_ATTACHMENT, id, &payload)?;
        }
        Ok(Ok(()))
    })?
}

/// Deletes workflow-owned uploads that are no longer referenced by the run and not referenced by any live session.
pub fn delete_unbound_workflow_attachments(
    store: &SettingsStore,
    workflow_run_id: &str,
    keep_ids: &HashSet<String>,
) -> Result<usize, AttachmentError> {
    let wrid = workflow_run_id.trim();
    if wrid.is_empty() {
        return Ok(0);
    }
    let deleted_ids = store.with_transaction(|tx| {
        let deleted_session_ids: HashSet<String> = tx
            .list_bucket(BUCKET_DELETED_SESSION)?
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        // collect attachment ids referenced by live (non-deleted) session message bindings
        let mut live_referenced: HashSet<String> = HashSet::new();
        for (sid, raw) in tx.list_bucket(BUCKET_SESSION_MSG_ATTACHMENTS)? {
            if deleted_session_ids.contains(&sid) {
                continue;
            }
            if let Ok(bindings) = serde_json::from_str::<Vec<MessageAttachmentBinding>>(&raw) {
                for b in bindings {
                    for att in b.attachments {
                        let id = att.id.trim();
                        if !id.is_empty() {
                            live_referenced.insert(id.to_string());
                        }
                    }
                }
            }
        }

        let mut removed = Vec::new();
        for (id, raw) in tx.list_bucket(BUCKET_ATTACHMENT)? {
            let Ok(rec) = parse_attachment_record(&raw) else {
                continue;
            };
            if rec.workflow_run_id.trim() != wrid {
                continue;
            }
            if keep_ids.contains(id.as_str()) || keep_ids.contains(rec.attachment.id.trim()) {
                continue;
            }
            let rec_sid = rec.session_id.trim().to_string();
            let session_live = !rec_sid.is_empty() && !deleted_session_ids.contains(&rec_sid);
            let referenced = live_referenced.contains(id.as_str())
                || live_referenced.contains(rec.attachment.id.trim());
            if session_live || referenced {
                continue;
            }
            // also keep nothing else; delete record
            tx.delete_kv(BUCKET_ATTACHMENT, &id)?;
            removed.push(id);
        }
        Ok(removed)
    })?;

    let attachments_dir = store.attachments_dir();
    for id in &deleted_ids {
        let _ = remove_managed_attachment_dir(&attachments_dir, id);
    }
    Ok(deleted_ids.len())
}

/// Atomically marks the given upload IDs as `Bound` to `session_id`.
pub fn bind_attachments_to_session(
    store: &SettingsStore,
    session_id: &str,
    ids: &[String],
) -> Result<(), AttachmentError> {
    let sid = session_id.trim();
    if sid.is_empty() || store.get_kv(BUCKET_DELETED_SESSION, sid)?.is_some() {
        return Err(session_not_found());
    }
    let mut unique: Vec<String> = Vec::new();
    for id in ids {
        let trimmed = id.trim();
        if !trimmed.is_empty() && !unique.iter().any(|u| u == trimmed) {
            unique.push(trimmed.to_string());
        }
    }
    if unique.is_empty() {
        return Ok(());
    }

    store.with_transaction(|tx| {
        for id in &unique {
            let Some(raw) = tx.get_kv(BUCKET_ATTACHMENT, id)? else {
                return Ok(Err(not_found(format!("Attachment '{id}' not found"))));
            };
            let mut rec = match parse_attachment_record(&raw) {
                Ok(rec) => rec,
                Err(err) => return Ok(Err(err)),
            };
            if rec.status == AttachmentStatus::Bound {
                if rec.session_id == sid {
                    continue;
                }
                return Ok(Err(conflict(format!(
                    "Attachment '{id}' is already bound to another session"
                ))));
            }
            rec.status = AttachmentStatus::Bound;
            rec.session_id = sid.to_string();
            let payload = match attachment_record_json(&rec) {
                Ok(payload) => payload,
                Err(err) => return Ok(Err(err)),
            };
            tx.set_kv(BUCKET_ATTACHMENT, id, &payload)?;
        }
        Ok(Ok(()))
    })?
}

/// Deletes a `Draft` attachment record and its managed directory.
/// `Bound` attachments are rejected with `Conflict("attachment_bound")`.
pub fn delete_draft_attachment(store: &SettingsStore, id: &str) -> Result<(), AttachmentError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(not_found("Attachment not found"));
    }
    store.with_transaction(|tx| {
        let Some(raw) = tx.get_kv(BUCKET_ATTACHMENT, id)? else {
            return Ok(Err(not_found(format!("Attachment '{id}' not found"))));
        };
        let rec = match parse_attachment_record(&raw) {
            Ok(rec) => rec,
            Err(err) => return Ok(Err(err)),
        };
        if rec.status == AttachmentStatus::Bound {
            return Ok(Err(conflict(format!(
                "Attachment '{id}' is already bound to a session"
            ))));
        }
        tx.delete_kv(BUCKET_ATTACHMENT, id)?;
        Ok(Ok(()))
    })??;
    remove_managed_attachment_dir(&store.attachments_dir(), id)
}

/// Removes `<attachments_dir>/<id>` after validating `id` cannot traverse and
/// the canonical target stays inside the canonical base. Best-effort safe.
pub(crate) fn remove_managed_attachment_dir(base: &Path, id: &str) -> Result<(), AttachmentError> {
    let id = id.trim();
    if id.is_empty() || id.contains('/') || id.contains('\\') || id == "." || id == ".." {
        return Ok(());
    }
    let dir = base.join(id);
    match (fs::canonicalize(base), fs::canonicalize(&dir)) {
        (Ok(eval_base), Ok(eval_dir)) => {
            if eval_dir == eval_base || !eval_dir.starts_with(&eval_base) {
                return Ok(());
            }
            match fs::remove_dir_all(&eval_dir) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(io_storage(err)),
            }
        }
        _ => {
            if !dir.exists() {
                return Ok(());
            }
            match fs::remove_dir_all(&dir) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(io_storage(err)),
            }
        }
    }
}

/// Sweeps expired unbound `Draft` uploads, skipping `protected_ids` (queued or
/// composer-held uploads). Returns the number of records removed.
pub fn cleanup_orphan_draft_attachments(
    store: &SettingsStore,
    max_age_ms: i64,
    now_ms: i64,
    protected_ids: &HashSet<String>,
) -> Result<usize, AttachmentError> {
    let max_age = max_age_ms.max(0);
    let entries = store.list_bucket(BUCKET_ATTACHMENT)?;
    let mut candidates: Vec<(String, AttachmentRecord)> = Vec::new();
    for (id, raw) in entries {
        let Ok(rec) = parse_attachment_record(&raw) else {
            continue;
        };
        if rec.status != AttachmentStatus::Draft {
            continue;
        }
        if protected_ids.contains(&rec.attachment.id) || protected_ids.contains(&id) {
            continue;
        }
        if rec.created_at_ms != 0 && now_ms.saturating_sub(rec.created_at_ms) < max_age {
            continue;
        }
        candidates.push((id, rec));
    }
    if candidates.is_empty() {
        return Ok(0);
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));

    let deleted_ids = store.with_transaction(|tx| {
        let mut removed = Vec::new();
        for (id, _) in &candidates {
            let Some(raw) = tx.get_kv(BUCKET_ATTACHMENT, id)? else {
                continue;
            };
            // Re-verify inside the transaction: only delete records still Draft.
            let still_draft = parse_attachment_record(&raw)
                .map(|rec| rec.status == AttachmentStatus::Draft)
                .unwrap_or(false);
            if still_draft {
                tx.delete_kv(BUCKET_ATTACHMENT, id)?;
                removed.push(id.clone());
            }
        }
        Ok(removed)
    })?;

    let attachments_dir = store.attachments_dir();
    for id in &deleted_ids {
        let _ = remove_managed_attachment_dir(&attachments_dir, id);
    }
    Ok(deleted_ids.len())
}

fn normalize_message_content(content: &str) -> String {
    content
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_string()
}

fn build_normalized_binding_match_keys(binding: &MessageAttachmentBinding) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    let clean_norm = normalize_message_content(&binding.clean_content);
    let allow_empty_extra = clean_norm.is_empty();
    let add = |raw: &str, allow_empty: bool, seen: &mut HashSet<String>, keys: &mut Vec<String>| {
        let norm = normalize_message_content(raw);
        if norm.is_empty() && !allow_empty {
            return;
        }
        if seen.insert(norm.clone()) {
            keys.push(norm);
        }
    };
    for key in &binding.normalized_match_keys {
        add(key, allow_empty_extra, &mut seen, &mut keys);
    }
    add(&binding.dispatched_content, false, &mut seen, &mut keys);
    add(&binding.clean_content, true, &mut seen, &mut keys);
    keys
}

fn binding_match_keys(binding: &MessageAttachmentBinding) -> Vec<String> {
    if binding.normalized_match_keys.is_empty() {
        build_normalized_binding_match_keys(binding)
    } else {
        binding.normalized_match_keys.clone()
    }
}

fn parse_binding_list(raw: &str) -> Result<Vec<MessageAttachmentBinding>, CoreError> {
    serde_json::from_str::<Vec<MessageAttachmentBinding>>(raw)
        .map_err(|err| CoreError::Parse(format!("corrupt session_msg_attachments payload: {err}")))
}

/// Persists (or replaces) a [`MessageAttachmentBinding`] for `session_id`,
/// recomputing `normalized_match_keys`. Returns the binding ID for rollback.
pub fn record_message_attachment_binding(
    store: &SettingsStore,
    binding: MessageAttachmentBinding,
) -> Result<String, AttachmentError> {
    let sid = binding.session_id.trim().to_string();
    if sid.is_empty() {
        return Err(session_not_found());
    }
    if binding.attachments.is_empty() {
        return Ok(String::new());
    }
    if store.get_kv(BUCKET_DELETED_SESSION, &sid)?.is_some() {
        return Err(session_not_found());
    }

    let mut norm = binding;
    norm.session_id = sid.clone();
    norm.id = norm.id.trim().to_string();
    if norm.id.is_empty() {
        norm.id = new_binding_id();
    }
    if norm.created_at_ms == 0 {
        norm.created_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
    }
    norm.normalized_match_keys = build_normalized_binding_match_keys(&norm);

    let existing_raw = store.get_kv(BUCKET_SESSION_MSG_ATTACHMENTS, &sid)?;
    let mut list: Vec<MessageAttachmentBinding> = match existing_raw {
        Some(raw) => parse_binding_list(&raw).map_err(AttachmentError::Storage)?,
        None => Vec::new(),
    };
    if let Some(slot) = list.iter_mut().find(|b| b.id == norm.id) {
        *slot = norm.clone();
    } else {
        list.push(norm.clone());
    }
    let payload = serde_json::to_string(&list).map_err(|err| {
        storage_err(CoreError::Parse(format!(
            "failed to serialize message attachment bindings: {err}"
        )))
    })?;
    store.set_kv(BUCKET_SESSION_MSG_ATTACHMENTS, &sid, &payload)?;
    Ok(norm.id)
}

/// Removes a previously recorded binding (rollback path for failed dispatches).
pub fn remove_message_attachment_binding(
    store: &SettingsStore,
    session_id: &str,
    binding_id: &str,
) -> Result<(), AttachmentError> {
    let sid = session_id.trim();
    let bid = binding_id.trim();
    if sid.is_empty() || bid.is_empty() {
        return Ok(());
    }
    let Some(raw) = store.get_kv(BUCKET_SESSION_MSG_ATTACHMENTS, sid)? else {
        return Ok(());
    };
    let list = parse_binding_list(&raw).map_err(AttachmentError::Storage)?;
    let next: Vec<MessageAttachmentBinding> = list.into_iter().filter(|b| b.id != bid).collect();
    if next.is_empty() {
        store.delete_kv(BUCKET_SESSION_MSG_ATTACHMENTS, sid)?;
    } else {
        let payload = serde_json::to_string(&next).map_err(|err| {
            storage_err(CoreError::Parse(format!(
                "failed to serialize message attachment bindings: {err}"
            )))
        })?;
        store.set_kv(BUCKET_SESSION_MSG_ATTACHMENTS, sid, &payload)?;
    }
    Ok(())
}

/// Loads message attachment bindings for `session_id` from `state.db`,
/// falling back to read-only `hub.db` when `state.db` has none.
pub fn load_message_attachment_bindings(
    store_opt: Option<&SettingsStore>,
    hub_db: &Path,
    session_id: &str,
) -> Result<Vec<MessageAttachmentBinding>, CoreError> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(store) = store_opt
        && let Some(raw) = store.get_kv(BUCKET_SESSION_MSG_ATTACHMENTS, sid)?
    {
        let list = parse_binding_list(&raw)?;
        if !list.is_empty() {
            return Ok(list);
        }
    }
    load_hub_message_attachment_bindings(hub_db, sid)
}

/// Rehydrates `attachments` (and restores `clean_content`) onto matching user
/// messages. Branch-context copies (`is_branch_context`) never consume match
/// slots, and the first `baseline_user_count` non-branch user messages are skipped.
pub fn rehydrate_message_attachments(
    messages: &mut [ChatMessage],
    bindings: &[MessageAttachmentBinding],
) {
    if bindings.is_empty() {
        return;
    }
    let user_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == "user" && !m.is_branch_context)
        .map(|(idx, _)| idx)
        .collect();
    if user_indices.is_empty() {
        return;
    }

    let mut used_steps: HashSet<usize> = HashSet::new();
    for binding in bindings {
        if binding.attachments.is_empty() {
            continue;
        }
        let keys: HashSet<String> = binding_match_keys(binding).into_iter().collect();
        if keys.is_empty() {
            continue;
        }
        let norm_clean = normalize_message_content(&binding.clean_content);
        for (user_pos, &idx) in user_indices.iter().enumerate() {
            if user_pos < binding.baseline_user_count || used_steps.contains(&idx) {
                continue;
            }
            let content = messages[idx].content.clone();
            let norm = normalize_message_content(&content);
            let stripped_norm = normalize_message_content(strip_handoff_context(&content));
            if !keys.contains(&norm) && !keys.contains(&stripped_norm) {
                continue;
            }
            used_steps.insert(idx);
            let msg = &mut messages[idx];
            if msg.attachments.is_empty() {
                msg.attachments = binding.attachments.clone();
                if norm != norm_clean
                    || (binding.clean_content.is_empty() && !msg.content.is_empty())
                {
                    msg.content = binding.clean_content.clone();
                }
            }
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ChatMessage, PromptAttachment};
    use crate::settings_store::SettingsStore;
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-attachments-{}-{}-{}",
                std::process::id(),
                seq,
                label
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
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

    fn open_store(dir: &TempDir) -> SettingsStore {
        SettingsStore::open(dir.path().join("state.db")).unwrap()
    }

    fn png_bytes() -> Vec<u8> {
        let mut v = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        v.extend_from_slice(&[0, 0, 0, 0x0D]);
        v
    }

    fn sample_attachment(id: &str, name: &str) -> PromptAttachment {
        PromptAttachment {
            id: id.to_string(),
            kind: ATTACHMENT_KIND_UPLOAD.to_string(),
            name: name.to_string(),
            rel_path: String::new(),
            mime_type: "image/png".to_string(),
            size_bytes: 16,
            is_image: true,
        }
    }

    fn sample_upload_record(id: &str, name: &str, status: AttachmentStatus) -> AttachmentRecord {
        AttachmentRecord {
            attachment: sample_attachment(id, name),
            disk_path: String::new(),
            status,
            session_id: String::new(),
            workflow_run_id: String::new(),
            created_at_ms: 1,
        }
    }

    fn write_upload(store: &SettingsStore, rec: &AttachmentRecord) {
        let payload = serde_json::to_string(rec).unwrap();
        store
            .set_kv(BUCKET_ATTACHMENT, &rec.attachment.id, &payload)
            .unwrap();
    }

    #[test]
    fn bind_upload_to_workflow_run_allows_same_run_and_rejects_other_owner() {
        let dir = TempDir::new("bind-workflow");
        let store = open_store(&dir);
        let mut rec = sample_upload_record("att-1", "a.png", AttachmentStatus::Draft);
        // create a backing file so no filesystem assumptions break future checks
        let att_dir = store.attachments_dir().join("att-1");
        std::fs::create_dir_all(&att_dir).unwrap();
        let disk = att_dir.join("a.png");
        std::fs::write(&disk, png_bytes()).unwrap();
        rec.disk_path = disk.to_string_lossy().into_owned();
        write_upload(&store, &rec);

        store
            .with_transaction(|tx| {
                bind_attachments_to_workflow_run_in_tx(tx, "wfr-1", &[String::from("att-1")])
            })
            .unwrap()
            .unwrap();

        let got = get_attachment_record(&store, "att-1").unwrap().unwrap();
        assert_eq!(got.status, AttachmentStatus::Bound);
        assert_eq!(got.workflow_run_id, "wfr-1");
        assert_eq!(got.session_id, "");

        // idempotent for same run
        store
            .with_transaction(|tx| {
                bind_attachments_to_workflow_run_in_tx(tx, "wfr-1", &[String::from("att-1")])
            })
            .unwrap()
            .unwrap();

        let err = store
            .with_transaction(|tx| {
                bind_attachments_to_workflow_run_in_tx(tx, "wfr-2", &[String::from("att-1")])
            })
            .unwrap()
            .unwrap_err();
        match err {
            AttachmentError::Conflict { code, .. } => assert_eq!(code, "attachment_bound"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn attach_workflow_uploads_to_session_sets_session_only_when_empty() {
        let dir = TempDir::new("attach-session");
        let store = open_store(&dir);
        let mut rec = sample_upload_record("att-2", "b.png", AttachmentStatus::Bound);
        rec.workflow_run_id = "wfr-1".into();
        rec.session_id = "".into();
        write_upload(&store, &rec);

        attach_workflow_uploads_to_session(&store, "wfr-1", "sess-1", &[String::from("att-2")])
            .unwrap();
        let got = get_attachment_record(&store, "att-2").unwrap().unwrap();
        assert_eq!(got.session_id, "sess-1");
        assert_eq!(got.workflow_run_id, "wfr-1");

        // does not overwrite existing session id
        attach_workflow_uploads_to_session(&store, "wfr-1", "sess-2", &[String::from("att-2")])
            .unwrap();
        let got = get_attachment_record(&store, "att-2").unwrap().unwrap();
        assert_eq!(got.session_id, "sess-1");
    }

    #[test]
    fn delete_unbound_workflow_attachments_keeps_live_session_refs_and_deletes_orphans() {
        let dir = TempDir::new("delete-unbound");
        let store = open_store(&dir);

        // orphan bound to workflow, no session
        let mut orphan = sample_upload_record("att-orphan", "o.png", AttachmentStatus::Bound);
        orphan.workflow_run_id = "wfr-1".into();
        let orphan_dir = store.attachments_dir().join("att-orphan");
        std::fs::create_dir_all(&orphan_dir).unwrap();
        let orphan_disk = orphan_dir.join("o.png");
        std::fs::write(&orphan_disk, png_bytes()).unwrap();
        orphan.disk_path = orphan_disk.to_string_lossy().into_owned();
        write_upload(&store, &orphan);

        // referenced by live session message binding
        let mut live = sample_upload_record("att-live", "l.png", AttachmentStatus::Bound);
        live.workflow_run_id = "wfr-1".into();
        live.session_id = "sess-live".into();
        let live_dir = store.attachments_dir().join("att-live");
        std::fs::create_dir_all(&live_dir).unwrap();
        let live_disk = live_dir.join("l.png");
        std::fs::write(&live_disk, png_bytes()).unwrap();
        live.disk_path = live_disk.to_string_lossy().into_owned();
        write_upload(&store, &live);
        store
            .set_kv(
                BUCKET_SESSION_MSG_ATTACHMENTS,
                "sess-live",
                &serde_json::to_string(&vec![MessageAttachmentBinding {
                    id: "b1".into(),
                    session_id: "sess-live".into(),
                    clean_content: "hi".into(),
                    dispatched_content: "hi".into(),
                    normalized_match_keys: vec!["hi".into()],
                    baseline_user_count: 0,
                    attachments: vec![live.attachment.clone()],
                    created_at_ms: 1,
                }])
                .unwrap(),
            )
            .unwrap();

        let removed =
            delete_unbound_workflow_attachments(&store, "wfr-1", &HashSet::new()).unwrap();
        assert_eq!(removed, 1);
        assert!(
            get_attachment_record(&store, "att-orphan")
                .unwrap()
                .is_none()
        );
        assert!(!orphan_dir.exists());
        assert!(get_attachment_record(&store, "att-live").unwrap().is_some());
        assert!(live_disk.exists());
    }

    #[test]
    fn classifies_magic_bytes_rejects_spoofed_binary_and_treats_svg_as_text() {
        // Real raster magic bytes classify as images.
        let (mime, is_img) = classify_uploaded_attachment("photo.png", &png_bytes()).unwrap();
        assert_eq!(mime, "image/png");
        assert!(is_img);

        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        let (mime, is_img) = classify_uploaded_attachment("photo.jpg", &jpeg).unwrap();
        assert_eq!(mime, "image/jpeg");
        assert!(is_img);

        let gif = b"GIF89a\x01\x00\x01\x00";
        let (mime, is_img) = classify_uploaded_attachment("anim.gif", gif).unwrap();
        assert_eq!(mime, "image/gif");
        assert!(is_img);

        let mut webp = b"RIFF\x24\x00\x00\x00WEBPVP8 ".to_vec();
        webp.extend_from_slice(&[0u8; 4]);
        let (mime, is_img) = classify_uploaded_attachment("anim.webp", &webp).unwrap();
        assert_eq!(mime, "image/webp");
        assert!(is_img);

        // Spoofed .png with non-PNG payload is rejected outright.
        let err = classify_uploaded_attachment("fake.png", b"this is not a png").unwrap_err();
        assert!(matches!(err, AttachmentError::Invalid { .. }));

        // SVG is always treated as UTF-8 text, never as an image.
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#;
        let (mime, is_img) = classify_uploaded_attachment("icon.svg", svg).unwrap();
        assert_eq!(mime, "text/plain; charset=utf-8");
        assert!(!is_img);

        // Binary magic headers are rejected even without a banned extension.
        for (name, data) in [
            ("doc.pdf", b"%PDF-1.7\n".as_slice()),
            ("bundle.zip", b"PK\x03\x04\x14\x00".as_slice()),
            ("db.sqlite", b"SQLite format 3\x00".as_slice()),
            ("tool", b"\x7fELF\x02\x01\x01\x00".as_slice()),
            ("arc", b"Rar!\x1a\x07\x00".as_slice()),
            ("snd", b"ID3\x04\x00".as_slice()),
        ] {
            let err = classify_uploaded_attachment(name, data).unwrap_err();
            assert!(
                matches!(err, AttachmentError::Invalid { .. }),
                "expected Invalid for {name}"
            );
        }

        // NUL bytes and invalid UTF-8 are rejected as text.
        let err = classify_uploaded_attachment("notes.txt", b"hello\x00world").unwrap_err();
        assert!(matches!(err, AttachmentError::Invalid { .. }));
        let err = classify_uploaded_attachment("bad.txt", &[0x80, 0x81, 0x82]).unwrap_err();
        assert!(matches!(err, AttachmentError::Invalid { .. }));

        // .ds_store and other banned names/extensions are rejected.
        let err = classify_uploaded_attachment(".ds_store", b"\x00\x01Bud1").unwrap_err();
        assert!(matches!(err, AttachmentError::Invalid { .. }));
        let err = classify_uploaded_attachment("clip.mp4", b"just some bytes").unwrap_err();
        assert!(matches!(err, AttachmentError::Invalid { .. }));

        // Plain UTF-8 text passes as text/plain.
        let (mime, is_img) =
            classify_uploaded_attachment("ghi chú.txt", "xin chào\n".as_bytes()).unwrap();
        assert_eq!(mime, "text/plain; charset=utf-8");
        assert!(!is_img);

        // Size limits: >10 MiB image and >2 MiB text are TooLarge.
        let mut big_png = png_bytes();
        big_png.resize(MAX_IMAGE_ATTACHMENT_BYTES + 1, 0);
        let err = classify_uploaded_attachment("big.png", &big_png).unwrap_err();
        assert!(matches!(err, AttachmentError::TooLarge { .. }));

        let big_text = vec![b'a'; MAX_TEXT_ATTACHMENT_BYTES + 1];
        let err = classify_uploaded_attachment("big.txt", &big_text).unwrap_err();
        assert!(matches!(err, AttachmentError::TooLarge { .. }));
    }

    #[test]
    fn sanitizes_filenames_with_traversal_backslashes_and_long_vietnamese_unicode() {
        let long_name = "..\\..\\secret\\ảnh báo cáo cực kỳ dài với nhiều ký tự tiếng việt và nội dung dài đến mức vượt quá một trăm hai mươi ký tự unicode scalar values.txt";
        let clean = sanitize_attachment_filename(long_name);
        assert!(!clean.contains('/') && !clean.contains('\\'));
        assert!(!clean.contains('\0'));
        assert!(clean.chars().count() <= MAX_ATTACHMENT_FILENAME_CHARS);
        assert!(clean.ends_with(".txt"));
        assert!(clean.chars().any(|c| c.is_alphabetic()));

        // Traversal-only and control-char-only names collapse to "attachment".
        assert_eq!(sanitize_attachment_filename("..\\..\\"), "attachment");
        assert_eq!(sanitize_attachment_filename("   "), "attachment");
        assert_eq!(sanitize_attachment_filename(""), "attachment");
        assert_eq!(sanitize_attachment_filename("."), "attachment");
        assert_eq!(sanitize_attachment_filename(".."), "attachment");

        // Forward-slash traversal resolves to the basename only.
        assert_eq!(sanitize_attachment_filename("/etc/passwd"), "passwd");
        assert_eq!(
            sanitize_attachment_filename("folder/sub dir/my file.md"),
            "my file.md"
        );

        // Control characters are stripped.
        assert_eq!(
            sanitize_attachment_filename("a\u{7}b\u{1f}c.txt"),
            "abc.txt"
        );

        // Exactly-at-limit names are preserved untouched.
        let exact: String = "x".repeat(MAX_ATTACHMENT_FILENAME_CHARS - 4) + ".txt";
        assert_eq!(sanitize_attachment_filename(&exact), exact);
    }

    #[test]
    fn save_bind_delete_conflict_and_orphan_sweep_respects_protected_ids() {
        let dir = TempDir::new("save-bind-sweep");
        let store = open_store(&dir);
        let now_ms = 1_800_000_000_000i64;

        // Save writes a 0o600 file under <attachments_dir>/<id>/<safeName> as Draft.
        let rec = save_uploaded_attachment(&store, "ảnh chụp.png", &png_bytes(), now_ms).unwrap();
        assert_eq!(rec.status, AttachmentStatus::Draft);
        assert_eq!(rec.session_id, "");
        assert_eq!(rec.workflow_run_id, "");
        assert_eq!(rec.attachment.kind, ATTACHMENT_KIND_UPLOAD);
        assert_eq!(rec.attachment.mime_type, "image/png");
        assert!(rec.attachment.is_image);
        assert!(rec.attachment.id.starts_with("att-"));

        let disk = PathBuf::from(&rec.disk_path);
        assert!(disk.exists());
        let rel = disk
            .strip_prefix(store.attachments_dir())
            .expect("disk path inside attachments dir");
        assert_eq!(rel, Path::new(&rec.attachment.id).join("ảnh chụp.png"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&disk).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // get_attachment_record round-trips through state.db.
        let loaded = get_attachment_record(&store, &rec.attachment.id)
            .unwrap()
            .expect("record persisted");
        assert_eq!(loaded, rec);

        // bind_attachments_to_session rejects missing sessions and missing attachments.
        store
            .set_kv("deleted_session", "sess-deleted", r#"{"deletedAt":1}"#)
            .unwrap();
        let err = bind_attachments_to_session(
            &store,
            "sess-deleted",
            std::slice::from_ref(&rec.attachment.id),
        )
        .unwrap_err();
        assert!(matches!(err, AttachmentError::NotFound { .. }));
        let err = bind_attachments_to_session(&store, "sess-1", &["att-missing".to_string()])
            .unwrap_err();
        assert!(matches!(err, AttachmentError::NotFound { .. }));

        // Bind succeeds; rebinding to the same session is idempotent.
        bind_attachments_to_session(&store, "sess-1", std::slice::from_ref(&rec.attachment.id))
            .unwrap();
        let bound = get_attachment_record(&store, &rec.attachment.id)
            .unwrap()
            .unwrap();
        assert_eq!(bound.status, AttachmentStatus::Bound);
        assert_eq!(bound.session_id, "sess-1");
        bind_attachments_to_session(&store, "sess-1", std::slice::from_ref(&rec.attachment.id))
            .unwrap();

        // Cross-session steal is a Conflict.
        let err =
            bind_attachments_to_session(&store, "sess-2", std::slice::from_ref(&rec.attachment.id))
                .unwrap_err();
        assert!(matches!(
            err,
            AttachmentError::Conflict {
                code: "attachment_bound",
                ..
            }
        ));

        // delete_draft_attachment rejects Bound records.
        let err = delete_draft_attachment(&store, &rec.attachment.id).unwrap_err();
        assert!(matches!(
            err,
            AttachmentError::Conflict {
                code: "attachment_bound",
                ..
            }
        ));

        // Orphan sweep: expired draft deleted, protected/fresh/bound preserved.
        let old_draft =
            save_uploaded_attachment(&store, "old.txt", b"old", now_ms - 25 * 3_600_000).unwrap();
        let protected =
            save_uploaded_attachment(&store, "prot.txt", b"prot", now_ms - 25 * 3_600_000).unwrap();
        let fresh = save_uploaded_attachment(&store, "fresh.txt", b"fresh", now_ms).unwrap();
        let protected_ids: HashSet<String> =
            [protected.attachment.id.clone()].into_iter().collect();

        let removed = cleanup_orphan_draft_attachments(
            &store,
            ATTACHMENT_ORPHAN_MAX_AGE_MS,
            now_ms,
            &protected_ids,
        )
        .unwrap();
        assert_eq!(removed, 1);
        assert!(
            get_attachment_record(&store, &old_draft.attachment.id)
                .unwrap()
                .is_none()
        );
        assert!(!PathBuf::from(&old_draft.disk_path).exists());
        assert!(
            get_attachment_record(&store, &protected.attachment.id)
                .unwrap()
                .is_some()
        );
        assert!(
            get_attachment_record(&store, &fresh.attachment.id)
                .unwrap()
                .is_some()
        );
        // Bound attachment is never swept even when old.
        assert!(
            get_attachment_record(&store, &rec.attachment.id)
                .unwrap()
                .is_some()
        );

        // Deleting a draft removes DB row and disk directory.
        delete_draft_attachment(&store, &fresh.attachment.id).unwrap();
        assert!(
            get_attachment_record(&store, &fresh.attachment.id)
                .unwrap()
                .is_none()
        );
        assert!(!store.attachments_dir().join(&fresh.attachment.id).exists());
        let err = delete_draft_attachment(&store, &fresh.attachment.id).unwrap_err();
        assert!(matches!(err, AttachmentError::NotFound { .. }));
    }

    #[test]
    fn rehydrate_skips_branch_context_and_respects_baseline_user_count() {
        let dir = TempDir::new("rehydrate");
        let store = open_store(&dir);
        let att = sample_attachment("att-1", "ảnh.png");

        let binding = MessageAttachmentBinding {
            id: "mbind-1".to_string(),
            session_id: "sess-1".to_string(),
            clean_content: "dup prompt".to_string(),
            dispatched_content: "dup prompt\n\nAttached workspace file(s):\n- src/main.rs"
                .to_string(),
            normalized_match_keys: Vec::new(),
            baseline_user_count: 1,
            attachments: vec![att.clone()],
            created_at_ms: 1_800_000_000_000,
        };
        record_message_attachment_binding(&store, binding).unwrap();

        let mut messages = vec![
            // Branch-context duplicate at step -1 must not consume a match slot.
            ChatMessage {
                id: "b0".into(),
                session_id: "sess-1".into(),
                step_index: -1,
                role: "user".into(),
                content: "dup prompt".into(),
                is_branch_context: true,
                ..Default::default()
            },
            // First real user prompt with identical content: skipped by baseline.
            ChatMessage {
                id: "m0".into(),
                session_id: "sess-1".into(),
                step_index: 0,
                role: "user".into(),
                content: "dup prompt".into(),
                ..Default::default()
            },
            ChatMessage {
                id: "m1".into(),
                session_id: "sess-1".into(),
                step_index: 1,
                role: "assistant".into(),
                content: "reply".into(),
                ..Default::default()
            },
            // Second real user prompt carrying the dispatched (workspace-refs) text.
            ChatMessage {
                id: "m2".into(),
                session_id: "sess-1".into(),
                step_index: 2,
                role: "user".into(),
                content: "dup prompt\n\nAttached workspace file(s):\n- src/main.rs".into(),
                ..Default::default()
            },
        ];

        let bindings = load_message_attachment_bindings(
            Some(&store),
            dir.path().join("hub.db").as_path(),
            "sess-1",
        )
        .unwrap();
        assert_eq!(bindings.len(), 1);
        rehydrate_message_attachments(&mut messages, &bindings);

        assert!(messages[0].attachments.is_empty());
        assert!(messages[1].attachments.is_empty());
        assert!(messages[2].attachments.is_empty());
        assert_eq!(messages[3].attachments, vec![att]);
        // Dispatched workspace-refs suffix is replaced by the clean prompt.
        assert_eq!(messages[3].content, "dup prompt");

        // remove_message_attachment_binding drops the stored binding.
        remove_message_attachment_binding(&store, "sess-1", "mbind-1").unwrap();
        let remaining = load_message_attachment_bindings(
            Some(&store),
            dir.path().join("hub.db").as_path(),
            "sess-1",
        )
        .unwrap();
        assert!(remaining.is_empty());
    }

    #[test]
    fn rehydrate_uses_total_non_branch_user_position_for_baseline_user_count() {
        let att_first = sample_attachment("att-2", "later.png");
        let att_dup = sample_attachment("att-3", "dup-later.png");

        let bindings = vec![
            MessageAttachmentBinding {
                id: "mbind-later".to_string(),
                session_id: "sess-1".to_string(),
                clean_content: "check this image".to_string(),
                dispatched_content: "check this image".to_string(),
                normalized_match_keys: Vec::new(),
                // 1 prior non-branch user message ("hi").
                baseline_user_count: 1,
                attachments: vec![att_first.clone()],
                created_at_ms: 1_800_000_000_001,
            },
            MessageAttachmentBinding {
                id: "mbind-dup".to_string(),
                session_id: "sess-1".to_string(),
                clean_content: "check again".to_string(),
                dispatched_content: "check again".to_string(),
                normalized_match_keys: Vec::new(),
                // 3 prior non-branch user messages ("hi", "check this image", "check again").
                baseline_user_count: 3,
                attachments: vec![att_dup.clone()],
                created_at_ms: 1_800_000_000_002,
            },
        ];

        let mut messages = vec![
            ChatMessage {
                id: "m0".into(),
                session_id: "sess-1".into(),
                step_index: 0,
                role: "user".into(),
                content: "hi".into(),
                ..Default::default()
            },
            ChatMessage {
                id: "m1".into(),
                session_id: "sess-1".into(),
                step_index: 1,
                role: "assistant".into(),
                content: "hello".into(),
                ..Default::default()
            },
            ChatMessage {
                id: "m2".into(),
                session_id: "sess-1".into(),
                step_index: 2,
                role: "user".into(),
                content: "check this image".into(),
                ..Default::default()
            },
            ChatMessage {
                id: "m3".into(),
                session_id: "sess-1".into(),
                step_index: 3,
                role: "user".into(),
                content: "check again".into(),
                ..Default::default()
            },
            ChatMessage {
                id: "m4".into(),
                session_id: "sess-1".into(),
                step_index: 4,
                role: "user".into(),
                content: "check again".into(),
                ..Default::default()
            },
        ];

        rehydrate_message_attachments(&mut messages, &bindings);

        assert!(messages[0].attachments.is_empty());
        assert!(messages[1].attachments.is_empty());
        assert_eq!(messages[2].attachments, vec![att_first]);
        assert!(messages[3].attachments.is_empty());
        assert_eq!(messages[4].attachments, vec![att_dup]);
    }

    #[test]
    fn read_verified_upload_rejects_symlink_escape_and_hub_fallback_is_readonly() {
        let dir = TempDir::new("verified-read");
        let store = open_store(&dir);
        let rec = save_uploaded_attachment(&store, "ok.txt", b"hello", 1_800_000_000_000).unwrap();

        // Happy path reads verified bytes.
        let bytes = read_verified_upload_attachment(&store.attachments_dir(), &rec).unwrap();
        assert_eq!(bytes, b"hello");

        // Missing attachments dir -> NotFound.
        let err =
            read_verified_upload_attachment(&dir.path().join("does-not-exist"), &rec).unwrap_err();
        assert!(matches!(err, AttachmentError::NotFound { .. }));

        // Symlink inside attachments dir escaping to an outside file -> Forbidden.
        #[cfg(unix)]
        {
            let outside = TempDir::new("outside-target");
            let outside_file = outside.path().join("secret.txt");
            std::fs::write(&outside_file, b"secret").unwrap();
            let link_dir = store.attachments_dir().join("att-escape");
            std::os::unix::fs::symlink(outside.path(), &link_dir).unwrap();
            let evil_rec = AttachmentRecord {
                attachment: sample_attachment("att-escape", "secret.txt"),
                disk_path: link_dir.join("secret.txt").display().to_string(),
                status: AttachmentStatus::Draft,
                session_id: String::new(),
                workflow_run_id: String::new(),
                created_at_ms: 1,
            };
            let err =
                read_verified_upload_attachment(&store.attachments_dir(), &evil_rec).unwrap_err();
            assert!(matches!(err, AttachmentError::Forbidden { .. }));
        }

        // Read-only hub.db fallback resolves records + legacy attachments dir.
        let hub_dir = dir.path().join("agent-manager");
        let hub_db = hub_dir.join("hub.db");
        let hub_attachments = hub_dir.join("attachments");
        std::fs::create_dir_all(&hub_attachments).unwrap();
        let hub_file = hub_attachments.join("att-hub1").join("photo.png");
        std::fs::create_dir_all(hub_file.parent().unwrap()).unwrap();
        std::fs::write(&hub_file, png_bytes()).unwrap();

        let hub_payload = format!(
            r#"{{"attachment":{{"id":"att-hub1","kind":"upload","name":"photo.png","mimeType":"image/png","sizeBytes":12,"isImage":true}},"diskPath":{},"status":"bound","sessionId":"s-hub","createdAt":"2026-12-01T10:00:00Z"}}"#,
            serde_json::to_string(&hub_file.display().to_string()).unwrap()
        );
        let conn = rusqlite::Connection::open(&hub_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE kv_records (bucket TEXT NOT NULL, id TEXT NOT NULL, payload TEXT NOT NULL, updated_at TEXT NOT NULL, PRIMARY KEY (bucket, id));",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO kv_records (bucket, id, payload, updated_at) VALUES ('attachment', 'att-hub1', ?1, '2026-12-01T10:00:00Z')",
            [hub_payload.as_str()],
        )
        .unwrap();
        drop(conn);
        let hub_bytes_before = std::fs::read(&hub_db).unwrap();

        let (hub_rec, hub_base) =
            get_attachment_record_with_hub_fallback(None, &hub_db, "att-hub1")
                .unwrap()
                .expect("hub record found");
        assert_eq!(hub_rec.attachment.id, "att-hub1");
        assert_eq!(hub_rec.status, AttachmentStatus::Bound);
        assert_eq!(hub_rec.session_id, "s-hub");
        assert_eq!(hub_base, hub_attachments);
        // RFC3339 createdAt parses to epoch millis.
        assert!(hub_rec.created_at_ms > 1_700_000_000_000);

        let bytes = read_verified_upload_attachment(&hub_base, &hub_rec).unwrap();
        assert_eq!(bytes, png_bytes());

        // state.db takes precedence when present; hub.db remains byte-identical.
        let state_rec = save_uploaded_attachment(&store, "state.png", &png_bytes(), 5).unwrap();
        let (rec2, base2) = get_attachment_record_with_hub_fallback(
            Some(&store),
            &hub_db,
            &state_rec.attachment.id,
        )
        .unwrap()
        .expect("state record found");
        assert_eq!(rec2.attachment.id, state_rec.attachment.id);
        assert_eq!(base2, store.attachments_dir());
        assert_eq!(std::fs::read(&hub_db).unwrap(), hub_bytes_before);
        assert!(hub_file.exists());
    }
}
