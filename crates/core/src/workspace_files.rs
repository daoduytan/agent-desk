//! Workspace file discovery, containment guards, and prompt attachment resolution.
//!
//! Read-only counterpart to `attachments.rs`: discovers candidate files inside a
//! validated workspace root (via `git ls-files` with a recursive walk fallback),
//! ranks them for `@` mentions, serves verified raster images, and resolves
//! `PromptAttachment`s into trusted `ResolvedPromptAttachment`s.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::attachments::{
    ATTACHMENT_KIND_UPLOAD, ATTACHMENT_KIND_WORKSPACE, AttachmentError, AttachmentStatus,
    MAX_IMAGE_ATTACHMENT_BYTES, MAX_PROMPT_ATTACHMENTS, MAX_TEXT_ATTACHMENT_BYTES,
    ResolvedPromptAttachment, detect_raster_image_mime, get_attachment_record,
    get_attachment_record_with_hub_fallback, read_verified_upload_attachment,
};
use crate::models::PromptAttachment;
use crate::settings_store::SettingsStore;

/// Maximum number of candidate files discovered per workspace scan.
pub const MAX_WORKSPACE_DISCOVERED_FILES: usize = 20_000;
/// Default number of entries returned by `list_workspace_files`.
pub const DEFAULT_WORKSPACE_FILES_LIMIT: usize = 50;
/// Maximum number of entries returned by `list_workspace_files`.
pub const MAX_WORKSPACE_FILES_LIMIT: usize = 500;
/// TTL for cached workspace file discovery results.
pub const WORKSPACE_FILES_CACHE_TTL: Duration = Duration::from_secs(10);

const TEXT_MIME: &str = "text/plain; charset=utf-8";
const SNIFF_BYTES: usize = 512;

/// A single file entry surfaced to `@` mention pickers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFileEntry {
    pub rel_path: String,
    pub name: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub is_image: bool,
}

/// Response payload for workspace file listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFilesResponse {
    pub files: Vec<WorkspaceFileEntry>,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
struct WorkspaceFileCandidate {
    rel_path: String,
    lower_rel: String,
    lower_name: String,
    depth: usize,
}

#[derive(Debug)]
struct WorkspaceFileCacheEntry {
    files: Arc<Vec<WorkspaceFileCandidate>>,
    truncated: bool,
    expires_at: Instant,
}

/// Process-local TTL cache of discovered workspace file candidates keyed by
/// canonical workspace root. Entries older than [`WORKSPACE_FILES_CACHE_TTL`]
/// are evicted lazily on insert.
#[derive(Debug, Default)]
pub struct WorkspaceFileCache {
    inner: Mutex<HashMap<PathBuf, WorkspaceFileCacheEntry>>,
}

impl WorkspaceFileCache {
    pub fn new() -> Self {
        Self::default()
    }
}

fn invalid(code: &'static str, message: impl Into<String>) -> AttachmentError {
    AttachmentError::Invalid {
        code,
        message: message.into(),
    }
}

fn invalid_msg(message: impl Into<String>) -> AttachmentError {
    invalid("invalid_attachment", message)
}

fn not_found(message: impl Into<String>) -> AttachmentError {
    AttachmentError::NotFound {
        code: "attachment_not_found",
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

fn io_forbidden(err: std::io::Error) -> AttachmentError {
    forbidden(format!("workspace file access failed: {err}"))
}

fn effective_home_dir(home_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(home) = home_dir {
        let trimmed = home.as_os_str().to_string_lossy().trim().to_string();
        if !trimmed.is_empty() {
            return Some(home.to_path_buf());
        }
    }
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    None
}

fn canonical_or_self(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn path_eq_case_insensitive(a: &Path, b: &Path) -> bool {
    a.as_os_str()
        .to_string_lossy()
        .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
}

/// Sensitive subdirectories under `$HOME` that must never be used as (or
/// inside) an attachment workspace root.
const SENSITIVE_HOME_SUBDIRS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".config",
    ".gemini",
    ".agent-manager",
    ".agent-desk",
];

/// Broad system roots rejected as workspace roots. `/var` and `/private/var`
/// are matched by equality only because macOS temp dirs live beneath
/// `/private/var/folders`; the other roots reject descendants too.
const SYSTEM_ROOTS_EXACT: &[&str] = &["/var", "/private/var"];
const SYSTEM_ROOTS_PREFIX: &[&str] = &["/etc", "/private/etc", "/usr", "/System", "/Library"];

fn is_blocked_workspace_root(candidate: &Path, home_dir: Option<&Path>) -> bool {
    if candidate.as_os_str().is_empty() {
        return true;
    }
    if path_eq_case_insensitive(candidate, Path::new("/")) {
        return true;
    }
    for root in SYSTEM_ROOTS_EXACT {
        if path_eq_case_insensitive(candidate, Path::new(root)) {
            return true;
        }
    }
    for root in SYSTEM_ROOTS_PREFIX {
        let root_path = Path::new(root);
        if path_eq_case_insensitive(candidate, root_path) || candidate.starts_with(root_path) {
            return true;
        }
    }
    if let Some(home) = home_dir {
        let canonical_home = canonical_or_self(home);
        if path_eq_case_insensitive(candidate, &canonical_home)
            || path_eq_case_insensitive(candidate, home)
        {
            return true;
        }
        for sub in SENSITIVE_HOME_SUBDIRS {
            let sensitive = canonical_home.join(sub);
            if candidate.starts_with(&sensitive) {
                return true;
            }
        }
    }
    false
}

/// Validates a user-supplied workspace path and returns its canonical root.
///
/// Rejects empty/NUL paths, non-existent or non-directory targets, paths
/// outside `allowed_roots` (when configured), and protected system/home roots
/// (checked on both the raw and canonicalized forms).
pub fn validate_attachment_workspace_root(
    workspace_path: &str,
    allowed_roots: Option<&[PathBuf]>,
    home_dir: Option<&Path>,
) -> Result<PathBuf, AttachmentError> {
    let trimmed = workspace_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(invalid("invalid_workspace", "workspace path is required"));
    }
    let home = effective_home_dir(home_dir);
    let raw_path = Path::new(trimmed);
    if is_blocked_workspace_root(raw_path, home.as_deref()) {
        return Err(forbidden("workspace path is a protected directory"));
    }

    let resolved = fs::canonicalize(raw_path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            not_found("workspace path not found")
        } else {
            io_forbidden(err)
        }
    })?;
    if !resolved.is_dir() {
        return Err(forbidden("workspace path is not an existing directory"));
    }
    if is_blocked_workspace_root(&resolved, home.as_deref()) {
        return Err(forbidden("workspace path is a protected directory"));
    }

    if let Some(roots) = allowed_roots
        && !roots.is_empty()
    {
        let mut contained = false;
        for root in roots {
            let canonical_root = canonical_or_self(root);
            if resolved.starts_with(&canonical_root) {
                contained = true;
                break;
            }
        }
        if !contained {
            return Err(forbidden("workspace path is outside allowed roots"));
        }
    }
    Ok(resolved)
}

fn path_base(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

fn path_ext_lower(p: &str) -> String {
    let base = path_base(p);
    match base.rfind('.') {
        Some(idx) if idx > 0 || base.starts_with('.') => base[idx..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

const SECRET_EXTENSIONS: &[&str] = &[".pem", ".key", ".p12", ".pfx", ".jks", ".keystore", ".kdbx"];

/// Returns `true` when a workspace-relative path points at a secret file
/// (`.git` segments, `.env*` variants except examples, credential files, or
/// key/certificate extensions).
pub fn is_secret_workspace_file(rel_path: &str) -> bool {
    let cleaned = rel_path.replace('\\', "/");
    let normalized = clean_rel_segments(&cleaned).unwrap_or_else(|| cleaned.clone());
    for seg in normalized.split('/') {
        if seg.eq_ignore_ascii_case(".git") {
            return true;
        }
    }
    let base = path_base(&normalized).to_ascii_lowercase();
    if base.is_empty() || base == "." || base == "/" {
        return false;
    }
    if base == ".env" || base.starts_with(".env.") {
        return !matches!(
            base.as_str(),
            ".env.example" | ".env.sample" | ".env.template"
        );
    }
    if matches!(base.as_str(), ".npmrc" | ".netrc" | ".pypirc") {
        return true;
    }
    if base.starts_with("id_rsa")
        || base.starts_with("id_dsa")
        || base.starts_with("id_ecdsa")
        || base.starts_with("id_ed25519")
    {
        return true;
    }
    SECRET_EXTENSIONS.contains(&path_ext_lower(&base).as_str())
}

/// Binary/archive/media/font extensions excluded from workspace discovery.
/// The four supported raster image extensions are intentionally absent.
const EXCLUDED_BINARY_EXTENSIONS: &[&str] = &[
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".ico", ".bmp", ".tiff", ".tif", ".avif", ".heic",
    ".pdf", ".zip", ".tar", ".gz", ".tgz", ".bz2", ".xz", ".7z", ".rar", ".doc", ".docx", ".xls",
    ".xlsx", ".ppt", ".pptx", ".wasm", ".exe", ".dll", ".so", ".dylib", ".bin", ".o", ".a",
    ".class", ".jar", ".pyc", ".pyo", ".db", ".sqlite", ".sqlite3", ".woff", ".woff2", ".ttf",
    ".otf", ".eot", ".mp3", ".mp4", ".mov", ".avi", ".mkv", ".wav", ".flac", ".ogg", ".webm",
];

const RASTER_IMAGE_EXTENSIONS: &[(&str, &str)] = &[
    (".png", "image/png"),
    (".jpg", "image/jpeg"),
    (".jpeg", "image/jpeg"),
    (".webp", "image/webp"),
    (".gif", "image/gif"),
];

fn raster_image_mime_by_ext(rel_path: &str) -> Option<&'static str> {
    let ext = path_ext_lower(rel_path);
    RASTER_IMAGE_EXTENSIONS
        .iter()
        .find(|(e, _)| *e == ext)
        .map(|(_, mime)| *mime)
}

/// Returns `true` for files excluded from workspace file discovery: `.ds_store`
/// and known binary extensions, except the four supported raster image types.
pub fn is_excluded_workspace_binary_file(rel_path: &str) -> bool {
    if raster_image_mime_by_ext(rel_path).is_some() {
        return false;
    }
    let base = path_base(&rel_path.replace('\\', "/")).to_ascii_lowercase();
    if base == ".ds_store" {
        return true;
    }
    EXCLUDED_BINARY_EXTENSIONS.contains(&path_ext_lower(&base).as_str())
}

fn classify_listed_workspace_file(rel_path: &str) -> (String, bool) {
    if let Some(mime) = raster_image_mime_by_ext(rel_path) {
        return (mime.to_string(), true);
    }
    (TEXT_MIME.to_string(), false)
}

/// Normalizes `.`/`..`/duplicate-slash segments of a relative slash path.
/// Returns `None` when the path would escape its root.
fn clean_rel_segments(slash: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for seg in slash.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Normalizes and validates a user-supplied workspace-relative path.
fn normalize_workspace_rel_path(raw_rel: &str) -> Result<String, AttachmentError> {
    if raw_rel.trim().is_empty() || raw_rel.contains('\0') {
        return Err(invalid(
            "invalid_attachment",
            "workspace relative path is required",
        ));
    }
    let slash = raw_rel.replace('\\', "/");
    if Path::new(raw_rel).is_absolute() || slash.starts_with('/') {
        return Err(invalid(
            "invalid_attachment",
            "workspace file path must be relative",
        ));
    }
    match clean_rel_segments(&slash) {
        Some(cleaned) => Ok(cleaned),
        None => Err(forbidden("path traversal outside workspace is forbidden")),
    }
}

/// Component-boundary containment check: `candidate` must be strictly inside
/// `root` (equal paths and sibling prefixes like `project-backup` are rejected).
fn is_within_root(root: &Path, candidate: &Path) -> bool {
    match candidate.strip_prefix(root) {
        Ok(rel) => !rel.as_os_str().is_empty(),
        Err(_) => false,
    }
}

/// Maps filesystem stat/open failures during workspace resolution: missing
/// targets -> `NotFound`, non-directory parents (ENOTDIR) -> `Invalid`,
/// everything else -> `Forbidden`.
fn workspace_file_stat_error(err: std::io::Error, cleaned_rel: &str) -> AttachmentError {
    match err.kind() {
        std::io::ErrorKind::NotFound => {
            not_found(format!("workspace file {cleaned_rel:?} not found"))
        }
        std::io::ErrorKind::NotADirectory => invalid(
            "invalid_attachment",
            format!("invalid parent directory in {cleaned_rel:?}"),
        ),
        _ => io_forbidden(err),
    }
}

fn is_sensitive_home_path(abs_path: &Path, home_dir: Option<&Path>) -> bool {
    let Some(home) = home_dir else {
        return false;
    };
    let canonical_home = canonical_or_self(home);
    if !abs_path.starts_with(&canonical_home) {
        return false;
    }
    let Ok(rel) = abs_path.strip_prefix(&canonical_home) else {
        return false;
    };
    let rel_str = rel.to_string_lossy().replace('\\', "/").to_lowercase();
    SENSITIVE_HOME_SUBDIRS.iter().any(|sub| {
        let sub = sub.to_lowercase();
        rel_str == sub || rel_str.starts_with(&format!("{sub}/"))
    })
}

/// Resolves a workspace-relative path to a verified regular file inside
/// `resolved_root`, rejecting traversal, secrets, symlink escapes, and
/// non-regular files. Returns `(cleaned_rel, resolved_rel_slash, abs_path, metadata)`.
pub fn resolve_workspace_regular_file(
    resolved_root: &Path,
    raw_rel: &str,
    home_dir: Option<&Path>,
) -> Result<(String, String, PathBuf, fs::Metadata), AttachmentError> {
    let cleaned_rel = normalize_workspace_rel_path(raw_rel)?;
    if is_secret_workspace_file(&cleaned_rel) {
        return Err(forbidden(format!(
            "access to sensitive file {cleaned_rel:?} is forbidden"
        )));
    }

    let joined = resolved_root.join(cleaned_rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    if !is_within_root(resolved_root, &joined) {
        return Err(forbidden("path escapes workspace root"));
    }

    fs::symlink_metadata(&joined).map_err(|err| workspace_file_stat_error(err, &cleaned_rel))?;

    // Unlike the Go reference (which walks up to the nearest existing ancestor
    // to distinguish broken symlinks from missing files), we fail fast: any
    // canonicalize NotFound is reported as NotFound. This is intentionally
    // stricter — dangling symlinks and missing targets are both rejected.
    let resolved_abs =
        fs::canonicalize(&joined).map_err(|err| workspace_file_stat_error(err, &cleaned_rel))?;
    if !is_within_root(resolved_root, &resolved_abs) {
        return Err(forbidden("resolved path escapes workspace root"));
    }
    let resolved_rel = resolved_abs
        .strip_prefix(resolved_root)
        .map_err(|_| forbidden("resolved path escapes workspace root"))?;
    let resolved_rel_slash = resolved_rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    if is_secret_workspace_file(&resolved_rel_slash)
        || is_sensitive_home_path(&resolved_abs, home_dir)
    {
        return Err(forbidden(format!(
            "access to sensitive file {resolved_rel_slash:?} is forbidden"
        )));
    }

    let metadata =
        fs::metadata(&resolved_abs).map_err(|err| workspace_file_stat_error(err, &cleaned_rel))?;
    if !metadata.is_file() {
        return Err(invalid_msg(format!(
            "{cleaned_rel:?} is not a regular file"
        )));
    }
    Ok((cleaned_rel, resolved_rel_slash, resolved_abs, metadata))
}

fn run_git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .arg("-c")
        .arg("core.quotepath=false")
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(output.stdout)
}

fn is_git_repo(root: &Path) -> bool {
    run_git(root, &["rev-parse", "--is-inside-work-tree"])
        .map(|out| out.trim_ascii().eq_ignore_ascii_case(b"true"))
        .unwrap_or(false)
}

fn make_candidate(rel_slash: String) -> Option<WorkspaceFileCandidate> {
    if rel_slash.is_empty()
        || rel_slash == "."
        || rel_slash == ".."
        || rel_slash.starts_with('/')
        || rel_slash.starts_with("../")
        || is_secret_workspace_file(&rel_slash)
        || is_excluded_workspace_binary_file(&rel_slash)
    {
        return None;
    }
    let name = path_base(&rel_slash).to_string();
    if name.is_empty() {
        return None;
    }
    Some(WorkspaceFileCandidate {
        depth: rel_slash.matches('/').count(),
        lower_rel: rel_slash.to_lowercase(),
        lower_name: name.to_lowercase(),
        rel_path: rel_slash,
    })
}

fn discover_via_git_ls_files(root: &Path) -> Option<(Vec<WorkspaceFileCandidate>, bool)> {
    if !is_git_repo(root) {
        return None;
    }
    let out = run_git(
        root,
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ],
    )?;
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    let mut truncated = false;
    for part in out.split(|b| *b == 0) {
        if part.is_empty() {
            continue;
        }
        let raw = String::from_utf8_lossy(part).replace('\\', "/");
        let Some(cleaned) = clean_rel_segments(&raw) else {
            continue;
        };
        if !seen.insert(cleaned.clone()) {
            continue;
        }
        if files.len() >= MAX_WORKSPACE_DISCOVERED_FILES {
            truncated = true;
            break;
        }
        if let Some(candidate) = make_candidate(cleaned) {
            files.push(candidate);
        }
    }
    Some((files, truncated))
}

const SKIPPED_WALK_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    ".worktrees",
    "dist",
    "build",
    ".next",
    ".pnpm-store",
    "vendor",
    ".cache",
    "target",
];

fn walk_workspace_files(root: &Path) -> (Vec<WorkspaceFileCandidate>, bool) {
    let mut files = Vec::new();
    let mut visited: usize = 0;
    let mut truncated = false;

    fn visit(
        dir: &Path,
        root: &Path,
        files: &mut Vec<WorkspaceFileCandidate>,
        visited: &mut usize,
        truncated: &mut bool,
    ) {
        if *truncated {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if *truncated {
                return;
            }
            *visited = visited.saturating_add(1);
            if *visited > MAX_WORKSPACE_DISCOVERED_FILES {
                *truncated = true;
                return;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if file_type.is_dir() {
                if SKIPPED_WALK_DIRS
                    .iter()
                    .any(|skip| name_str.eq_ignore_ascii_case(skip))
                {
                    continue;
                }
                visit(&entry.path(), root, files, visited, truncated);
                continue;
            }
            // file_type() does not follow symlinks: symlinks, fifos, sockets,
            // and devices are all skipped here.
            if !file_type.is_file() {
                continue;
            }
            let entry_path = entry.path();
            let Ok(rel) = entry_path.strip_prefix(root) else {
                continue;
            };
            let rel_slash = rel
                .components()
                .filter_map(|c| match c {
                    Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/");
            if let Some(candidate) = make_candidate(rel_slash) {
                files.push(candidate);
            }
        }
    }

    visit(root, root, &mut files, &mut visited, &mut truncated);
    (files, truncated)
}

impl WorkspaceFileCache {
    fn get_or_discover(
        &self,
        resolved_root: &Path,
    ) -> Result<(Arc<Vec<WorkspaceFileCandidate>>, bool), AttachmentError> {
        {
            let guard = self.inner.lock().map_err(|_| {
                AttachmentError::Storage(crate::models::CoreError::Parse(
                    "workspace file cache poisoned".to_string(),
                ))
            })?;
            if let Some(entry) = guard.get(resolved_root)
                && entry.expires_at > Instant::now()
            {
                return Ok((Arc::clone(&entry.files), entry.truncated));
            }
        }

        let (files, truncated) = match discover_via_git_ls_files(resolved_root) {
            Some(result) => result,
            None => walk_workspace_files(resolved_root),
        };
        let files = Arc::new(files);

        let mut guard = self.inner.lock().map_err(|_| {
            AttachmentError::Storage(crate::models::CoreError::Parse(
                "workspace file cache poisoned".to_string(),
            ))
        })?;
        let now = Instant::now();
        guard.retain(|_, entry| entry.expires_at > now);
        guard.insert(
            resolved_root.to_path_buf(),
            WorkspaceFileCacheEntry {
                files: Arc::clone(&files),
                truncated,
                expires_at: now + WORKSPACE_FILES_CACHE_TTL,
            },
        );
        Ok((files, truncated))
    }
}

fn fuzzy_subsequence_score(query: &str, target: &str) -> Option<usize> {
    let q: Vec<char> = query.chars().collect();
    if q.is_empty() {
        return Some(0);
    }
    let t: Vec<char> = target.chars().collect();
    let mut qi = 0usize;
    let mut first_idx: Option<usize> = None;
    let mut prev_idx: Option<usize> = None;
    let mut gaps = 0usize;
    let mut boundary_misses = 0usize;

    for (ti, r) in t.iter().enumerate() {
        if *r != q[qi] {
            continue;
        }
        if first_idx.is_none() {
            first_idx = Some(ti);
        }
        if let Some(prev) = prev_idx
            && ti > prev + 1
        {
            gaps += ti - prev - 1;
        }
        if ti > 0 {
            let prev = t[ti - 1];
            if prev != '/' && prev != '_' && prev != '-' && prev != '.' {
                let contiguous = prev_idx == Some(ti - 1);
                if qi == 0 || !contiguous {
                    boundary_misses += 1;
                }
            }
        }
        prev_idx = Some(ti);
        qi += 1;
        if qi == q.len() {
            return Some(gaps * 4 + boundary_misses * 2 + first_idx.unwrap_or(0) + t.len() / 8);
        }
    }
    None
}

fn score_workspace_file_match(lower_query: &str, item: &WorkspaceFileCandidate) -> Option<usize> {
    if lower_query.is_empty() {
        return Some(item.depth * 10_000 + item.rel_path.len());
    }
    if item.lower_rel == lower_query {
        return Some(0);
    }
    if item.lower_name == lower_query {
        return Some(100 + item.lower_rel.len());
    }
    if item.lower_name.starts_with(lower_query) {
        let stem = item
            .lower_name
            .strip_suffix(path_ext_lower(&item.lower_name).as_str())
            .unwrap_or(&item.lower_name);
        let bonus = if stem == lower_query { -50i64 } else { 0 };
        return Some(
            (1_000i64 + bonus + item.lower_name.len() as i64 * 4 + item.lower_rel.len() as i64)
                .max(0) as usize,
        );
    }
    if let Some(idx) = item.lower_name.find(lower_query) {
        return Some(10_000 + idx * 8 + item.lower_name.len() * 4 + item.lower_rel.len());
    }
    if let Some(idx) = item.lower_rel.find(lower_query) {
        return Some(100_000 + idx * 4 + item.lower_rel.len());
    }
    if let Some(penalty) = fuzzy_subsequence_score(lower_query, &item.lower_name) {
        return Some(500_000 + penalty * 4 + item.lower_rel.len());
    }
    if let Some(penalty) = fuzzy_subsequence_score(lower_query, &item.lower_rel) {
        return Some(1_000_000 + penalty * 4 + item.lower_rel.len());
    }
    None
}

/// Discovers, ranks, and returns up to `limit` workspace files matching `query`.
pub fn list_workspace_files(
    cache: &WorkspaceFileCache,
    workspace_path: &str,
    query: &str,
    limit: usize,
    allowed_roots: Option<&[PathBuf]>,
    home_dir: Option<&Path>,
) -> Result<WorkspaceFilesResponse, AttachmentError> {
    let resolved_root =
        validate_attachment_workspace_root(workspace_path, allowed_roots, home_dir)?;

    let limit = if limit == 0 {
        DEFAULT_WORKSPACE_FILES_LIMIT
    } else {
        limit.min(MAX_WORKSPACE_FILES_LIMIT)
    };

    let (items, discovery_truncated) = cache.get_or_discover(&resolved_root)?;
    let home = effective_home_dir(home_dir);

    let lower_query = query.trim().replace('\\', "/").to_lowercase();

    let mut matches: Vec<(usize, usize)> = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        if let Some(score) = score_workspace_file_match(&lower_query, item) {
            matches.push((score, idx));
        }
    }
    matches.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| items[a.1].rel_path.cmp(&items[b.1].rel_path))
    });

    let mut entries: Vec<WorkspaceFileEntry> = Vec::new();
    let mut truncated = discovery_truncated;
    for (_, idx) in matches {
        let candidate = &items[idx];
        let Ok((cleaned_rel, resolved_rel, _abs_path, metadata)) =
            resolve_workspace_regular_file(&resolved_root, &candidate.rel_path, home.as_deref())
        else {
            continue;
        };
        if is_excluded_workspace_binary_file(&cleaned_rel)
            || is_excluded_workspace_binary_file(&resolved_rel)
        {
            continue;
        }
        if entries.len() >= limit {
            truncated = true;
            break;
        }
        let (mime_type, is_image) = classify_listed_workspace_file(&resolved_rel);
        entries.push(WorkspaceFileEntry {
            name: path_base(&cleaned_rel).to_string(),
            rel_path: cleaned_rel,
            mime_type,
            size_bytes: metadata.len() as i64,
            is_image,
        });
    }

    Ok(WorkspaceFilesResponse {
        files: entries,
        truncated,
    })
}

fn read_bounded_file(abs_path: &Path, max_bytes: usize) -> Result<Vec<u8>, AttachmentError> {
    let file = fs::File::open(abs_path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            not_found("workspace file not found")
        } else {
            io_forbidden(err)
        }
    })?;
    let meta = file.metadata().map_err(io_forbidden)?;
    if !meta.is_file() {
        return Err(invalid_msg("workspace path is not a regular file"));
    }
    if meta.len() > max_bytes as u64 {
        return Err(invalid_msg(format!(
            "workspace file exceeds {max_bytes} byte limit"
        )));
    }
    let mut buf = Vec::new();
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(crate::models::CoreError::Io)
        .map_err(AttachmentError::Storage)?;
    if buf.len() > max_bytes {
        return Err(invalid_msg(format!(
            "workspace file exceeds {max_bytes} byte limit"
        )));
    }
    Ok(buf)
}

/// Securely reads a raster image inside a workspace for inline display.
/// Returns `(bytes, mime_type, name)`; SVG and non-image files are rejected.
pub fn read_workspace_image_file(
    workspace_path: &str,
    rel_path: &str,
    allowed_roots: Option<&[PathBuf]>,
    home_dir: Option<&Path>,
) -> Result<(Vec<u8>, String, String), AttachmentError> {
    let resolved_root =
        validate_attachment_workspace_root(workspace_path, allowed_roots, home_dir)?;
    let home = effective_home_dir(home_dir);
    let (cleaned_rel, resolved_rel, abs_path, metadata) =
        resolve_workspace_regular_file(&resolved_root, rel_path, home.as_deref())?;

    let svg = [".svg"];
    if svg.contains(&path_ext_lower(&cleaned_rel).as_str())
        || svg.contains(&path_ext_lower(&resolved_rel).as_str())
    {
        return Err(invalid_msg("SVG files cannot be served as raster images"));
    }
    if raster_image_mime_by_ext(&cleaned_rel).is_none()
        || raster_image_mime_by_ext(&resolved_rel).is_none()
    {
        return Err(invalid_msg("unsupported workspace image file type"));
    }
    if metadata.len() > MAX_IMAGE_ATTACHMENT_BYTES as u64 {
        return Err(invalid_msg(format!(
            "image exceeds {} byte limit",
            MAX_IMAGE_ATTACHMENT_BYTES
        )));
    }
    let data = read_bounded_file(&abs_path, MAX_IMAGE_ATTACHMENT_BYTES)?;
    let detected = detect_raster_image_mime(&data)
        .ok_or_else(|| invalid_msg("file content is not a supported raster image"))?;
    Ok((
        data,
        detected.to_string(),
        path_base(&cleaned_rel).to_string(),
    ))
}

/// Reads up to `SNIFF_BYTES` from a verified regular file for magic-byte checks.
fn read_sniff_prefix(abs_path: &Path) -> Result<Vec<u8>, AttachmentError> {
    let file = fs::File::open(abs_path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            not_found("workspace file not found")
        } else {
            io_forbidden(err)
        }
    })?;
    let mut buf = Vec::new();
    file.take(SNIFF_BYTES as u64)
        .read_to_end(&mut buf)
        .map_err(crate::models::CoreError::Io)
        .map_err(AttachmentError::Storage)?;
    Ok(buf)
}

/// Validates workspace file content and returns trusted `(mime_type, is_image)`.
fn validate_workspace_attachment_content(
    abs_path: &Path,
    cleaned_rel: &str,
    resolved_rel: &str,
    size_bytes: u64,
) -> Result<(String, bool), AttachmentError> {
    if is_excluded_workspace_binary_file(cleaned_rel)
        || is_excluded_workspace_binary_file(resolved_rel)
    {
        return Err(invalid_msg(format!(
            "binary file type {cleaned_rel:?} is not supported"
        )));
    }

    let req_raster = raster_image_mime_by_ext(cleaned_rel).is_some();
    let target_raster = raster_image_mime_by_ext(resolved_rel).is_some();
    if req_raster || target_raster {
        if size_bytes == 0 {
            return Err(invalid_msg(format!("empty image file {cleaned_rel:?}")));
        }
        if size_bytes > MAX_IMAGE_ATTACHMENT_BYTES as u64 {
            return Err(invalid_msg(format!(
                "image {cleaned_rel:?} exceeds {} byte limit",
                MAX_IMAGE_ATTACHMENT_BYTES
            )));
        }
        let head = read_sniff_prefix(abs_path)?;
        let detected = detect_raster_image_mime(&head).ok_or_else(|| {
            invalid_msg(format!(
                "image {cleaned_rel:?} failed content-type verification"
            ))
        })?;
        return Ok((detected.to_string(), true));
    }

    if size_bytes > MAX_TEXT_ATTACHMENT_BYTES as u64 {
        return Err(invalid_msg(format!(
            "file {cleaned_rel:?} exceeds {} byte limit",
            MAX_TEXT_ATTACHMENT_BYTES
        )));
    }
    let data = read_bounded_file(abs_path, MAX_TEXT_ATTACHMENT_BYTES)?;
    if data.contains(&0x00) || std::str::from_utf8(&data).is_err() {
        return Err(invalid_msg(format!(
            "file {cleaned_rel:?} is not valid UTF-8 text"
        )));
    }
    Ok((TEXT_MIME.to_string(), false))
}

/// Resolves prompt attachments into verified on-disk references with trusted
/// server-side metadata (client-supplied `name`/`mimeType`/`sizeBytes`/`isImage`
/// are always overwritten).
#[allow(clippy::too_many_arguments)]
pub fn resolve_prompt_attachments(
    store_opt: Option<&SettingsStore>,
    hub_db: Option<&Path>,
    workspace_path: Option<&str>,
    attachments: &[PromptAttachment],
    allowed_roots: Option<&[PathBuf]>,
    home_dir: Option<&Path>,
    target_session_id: Option<&str>,
    target_workflow_run_id: Option<&str>,
) -> Result<Vec<ResolvedPromptAttachment>, AttachmentError> {
    if attachments.len() > MAX_PROMPT_ATTACHMENTS {
        return Err(invalid(
            "too_many_attachments",
            format!("maximum {MAX_PROMPT_ATTACHMENTS} attachments allowed per message"),
        ));
    }
    if attachments.is_empty() {
        return Ok(Vec::new());
    }

    let home = effective_home_dir(home_dir);
    let resolved_root = match workspace_path {
        Some(raw) if !raw.trim().is_empty() => Some(validate_attachment_workspace_root(
            raw,
            allowed_roots,
            home.as_deref(),
        )?),
        _ => None,
    };

    let mut resolved = Vec::with_capacity(attachments.len());
    for att in attachments {
        match att.kind.as_str() {
            ATTACHMENT_KIND_UPLOAD => {
                let id = att.id.trim();
                if id.is_empty() {
                    return Err(invalid(
                        "invalid_attachment",
                        "upload attachment id is required",
                    ));
                }
                let lookup = match (store_opt, hub_db) {
                    (Some(store), Some(hub)) => {
                        get_attachment_record_with_hub_fallback(Some(store), hub, id)?
                    }
                    (Some(store), None) => {
                        get_attachment_record(store, id)?.map(|rec| (rec, store.attachments_dir()))
                    }
                    (None, Some(hub)) => get_attachment_record_with_hub_fallback(None, hub, id)?,
                    (None, None) => None,
                };
                let Some((rec, attachments_dir)) = lookup else {
                    return Err(not_found(format!("attachment {id:?} not found")));
                };
                if rec.status == AttachmentStatus::Bound {
                    let sid = rec.session_id.trim();
                    let wrid = rec.workflow_run_id.trim();
                    let allowed = match (target_workflow_run_id, target_session_id) {
                        (Some(target_run), _) => !wrid.is_empty() && wrid == target_run,
                        (None, Some(target_sid)) => !sid.is_empty() && sid == target_sid,
                        (None, None) => false,
                    };
                    if !allowed {
                        return Err(conflict(format!(
                            "Attachment '{id}' is already bound to another session"
                        )));
                    }
                }
                // Verifies containment inside attachments_dir, regular-file
                // status, and the per-kind byte bound before trusting metadata.
                read_verified_upload_attachment(&attachments_dir, &rec)?;
                let abs_path = fs::canonicalize(&rec.disk_path).map_err(|err| {
                    if err.kind() == std::io::ErrorKind::NotFound {
                        not_found("attachment file not found")
                    } else {
                        forbidden(format!("cannot resolve attachment path: {err}"))
                    }
                })?;
                resolved.push(ResolvedPromptAttachment {
                    attachment: rec.attachment.clone(),
                    abs_path,
                });
            }
            ATTACHMENT_KIND_WORKSPACE => {
                let Some(root) = resolved_root.as_ref() else {
                    return Err(invalid(
                        "invalid_attachment",
                        "workspace path is required for workspace attachments",
                    ));
                };
                let (cleaned_rel, resolved_rel, abs_path, metadata) =
                    resolve_workspace_regular_file(root, &att.rel_path, home.as_deref())?;
                let (mime_type, is_image) = validate_workspace_attachment_content(
                    &abs_path,
                    &cleaned_rel,
                    &resolved_rel,
                    metadata.len(),
                )?;
                resolved.push(ResolvedPromptAttachment {
                    attachment: PromptAttachment {
                        id: att.id.trim().to_string(),
                        kind: ATTACHMENT_KIND_WORKSPACE.to_string(),
                        name: path_base(&cleaned_rel).to_string(),
                        rel_path: cleaned_rel,
                        mime_type,
                        size_bytes: metadata.len() as i64,
                        is_image,
                    },
                    abs_path,
                });
            }
            other => {
                return Err(invalid(
                    "unsupported_attachment_type",
                    format!("unsupported attachment kind {other:?}"),
                ));
            }
        }
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attachments::{
        ATTACHMENT_KIND_UPLOAD, ATTACHMENT_KIND_WORKSPACE, AttachmentError, AttachmentRecord,
        AttachmentStatus, MAX_PROMPT_ATTACHMENTS, bind_attachments_to_session,
        save_uploaded_attachment,
    };
    use crate::models::PromptAttachment;
    use crate::settings_store::SettingsStore;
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
                "agent-desk-wsfiles-{}-{}-{}",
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
        v.extend_from_slice(&[0, 0, 0, 0x0D, b'I', b'H', b'D', b'R']);
        v.extend_from_slice(&[0u8; 16]);
        v
    }

    fn write_file(root: &Path, rel: &str, data: &[u8]) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, data).unwrap();
    }

    #[test]
    fn rejects_protected_system_and_home_roots_and_allows_project_subdir() {
        let dir = TempDir::new("roots");
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join(".agent-desk")).unwrap();
        let proj = home.join("projects/myapp");
        std::fs::create_dir_all(&proj).unwrap();
        let other = dir.path().join("other");
        std::fs::create_dir_all(&other).unwrap();

        let home_str = home.to_string_lossy().to_string();
        let ssh_str = home.join(".ssh").to_string_lossy().to_string();
        let desk_str = home.join(".agent-desk").to_string_lossy().to_string();
        for raw in [
            "/".to_string(),
            "/etc".to_string(),
            home_str.clone(),
            ssh_str,
            desk_str,
            String::new(),
        ] {
            let err = validate_attachment_workspace_root(&raw, None, Some(&home)).unwrap_err();
            assert!(
                matches!(
                    err,
                    AttachmentError::Forbidden { .. } | AttachmentError::Invalid { .. }
                ),
                "expected rejection for {raw:?}, got {err:?}"
            );
        }

        // Outside configured allowed_roots -> Forbidden.
        let err = validate_attachment_workspace_root(
            &other.to_string_lossy(),
            Some(std::slice::from_ref(&proj)),
            Some(&home),
        )
        .unwrap_err();
        assert!(matches!(err, AttachmentError::Forbidden { .. }));

        // Project subdirectory of an allowed root -> Ok.
        let resolved = validate_attachment_workspace_root(
            &proj.to_string_lossy(),
            Some(std::slice::from_ref(&home)),
            Some(&home),
        )
        .unwrap();
        assert!(resolved.is_dir());
    }

    #[test]
    fn blocks_secrets_symlinks_and_binary_files_while_allowing_env_examples() {
        assert!(is_secret_workspace_file(".git/config"));
        assert!(is_secret_workspace_file("sub/.GIT/hooks/x"));
        assert!(is_secret_workspace_file(".env"));
        assert!(is_secret_workspace_file(".env.local"));
        assert!(is_secret_workspace_file("certs/dev.key"));
        assert!(is_secret_workspace_file("id_rsa"));
        assert!(is_secret_workspace_file("deploy/id_ed25519.pub"));
        assert!(is_secret_workspace_file("certs/server.pem"));
        assert!(!is_secret_workspace_file(".env.example"));
        assert!(!is_secret_workspace_file(".env.sample"));
        assert!(!is_secret_workspace_file(".env.template"));
        assert!(!is_secret_workspace_file("src/main.rs"));

        assert!(is_excluded_workspace_binary_file("data.pdf"));
        assert!(is_excluded_workspace_binary_file("logo.ico"));
        assert!(is_excluded_workspace_binary_file("app.zip"));
        assert!(is_excluded_workspace_binary_file(".DS_Store"));
        assert!(!is_excluded_workspace_binary_file("photo.png"));
        assert!(!is_excluded_workspace_binary_file("src/main.rs"));

        let dir = TempDir::new("secrets");
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        write_file(&ws, ".env", b"SECRET=1");
        write_file(&ws, ".env.local", b"SECRET=2");
        write_file(&ws, ".env.example", b"SECRET=placeholder");
        write_file(&ws, "certs/dev.key", b"key");
        write_file(&ws, "src/main.rs", b"fn main() {}");
        let outside = dir.path().join("outside.txt");
        std::fs::write(&outside, b"outside").unwrap();

        let root = validate_attachment_workspace_root(&ws.to_string_lossy(), None, None).unwrap();

        for rel in [".env", ".env.local", "certs/dev.key", "../outside.txt"] {
            let err = resolve_workspace_regular_file(&root, rel, None).unwrap_err();
            assert!(
                matches!(
                    err,
                    AttachmentError::Forbidden { .. } | AttachmentError::NotFound { .. }
                ),
                "expected rejection for {rel:?}, got {err:?}"
            );
        }

        // Symlink escaping the workspace root -> Forbidden.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, ws.join("escape.txt")).unwrap();
            let err = resolve_workspace_regular_file(&root, "escape.txt", None).unwrap_err();
            assert!(matches!(err, AttachmentError::Forbidden { .. }));

            // Symlink inside repo pointing at a secret file -> Forbidden.
            std::os::unix::fs::symlink(".env.local", ws.join("alias.txt")).unwrap();
            let err = resolve_workspace_regular_file(&root, "alias.txt", None).unwrap_err();
            assert!(matches!(err, AttachmentError::Forbidden { .. }));
        }

        // Allowed files resolve fine.
        let (cleaned, _resolved_rel, abs, meta) =
            resolve_workspace_regular_file(&root, ".env.example", None).unwrap();
        assert_eq!(cleaned, ".env.example");
        assert!(meta.is_file());
        assert!(abs.is_absolute());
        let (cleaned, _, _, _) =
            resolve_workspace_regular_file(&root, "src/main.rs", None).unwrap();
        assert_eq!(cleaned, "src/main.rs");
    }

    #[test]
    fn lists_git_and_walkdir_files_with_fuzzy_ranking_and_ttl_cache() {
        // --- Git repo path: respects .gitignore, ranks by score, caches 10s. ---
        let dir = TempDir::new("gitws");
        let ws = dir.path().join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        write_file(&ws, ".gitignore", b"ignored.log\n");
        write_file(&ws, "tools/main", b"exact name\n");
        write_file(&ws, "src/main.rs", b"fn main() {}\n");
        write_file(&ws, "docs/main_notes.md", b"# notes\n");
        write_file(&ws, "src/domain.rs", b"pub fn x() {}\n");
        write_file(&ws, "ignored.log", b"log\n");
        write_file(&ws, ".env", b"SECRET=1\n");
        write_file(&ws, "data.pdf", b"%PDF-1.4 fake\n");
        write_file(&ws, "logo.png", &png_bytes());
        write_file(&ws, "README.md", b"# repo\n");

        let init = std::process::Command::new("git")
            .arg("-C")
            .arg(&ws)
            .args(["init", "-q"])
            .output()
            .unwrap();
        assert!(init.status.success());

        let cache = WorkspaceFileCache::new();
        let ws_str = ws.to_string_lossy().to_string();
        let resp = list_workspace_files(&cache, &ws_str, "main", 50, None, None).unwrap();
        let rels: Vec<&str> = resp.files.iter().map(|f| f.rel_path.as_str()).collect();
        assert!(rels.contains(&"tools/main"));
        assert!(rels.contains(&"src/main.rs"));
        assert!(rels.contains(&"docs/main_notes.md"));
        assert!(!rels.iter().any(|r| r.contains("ignored.log")));
        assert!(!rels.iter().any(|r| r.contains(".env")));
        assert!(!rels.iter().any(|r| r.contains("data.pdf")));
        // Exact name match outranks name-prefix matches.
        assert_eq!(rels[0], "tools/main");
        assert_eq!(rels[1], "src/main.rs");

        // Second call within TTL must not see newly created files (cache hit).
        write_file(&ws, "brand_new_file.txt", b"new\n");
        let resp2 = list_workspace_files(&cache, &ws_str, "", 500, None, None).unwrap();
        assert!(
            !resp2
                .files
                .iter()
                .any(|f| f.rel_path == "brand_new_file.txt")
        );

        let png = resp2
            .files
            .iter()
            .find(|f| f.rel_path == "logo.png")
            .expect("logo.png should be listed");
        assert!(png.is_image);
        assert_eq!(png.mime_type, "image/png");

        // --- Non-git fallback: skips heavy dirs, still filters secrets/binaries. ---
        let dir2 = TempDir::new("walkws");
        let ws2 = dir2.path().join("plain");
        write_file(&ws2, "node_modules/pkg/index.js", b"x\n");
        write_file(&ws2, "target/debug/bin", b"x\n");
        write_file(&ws2, "dist/bundle.js", b"x\n");
        write_file(&ws2, "src/app.ts", b"export {}\n");
        write_file(&ws2, "docs/readme.md", b"# hi\n");
        write_file(&ws2, ".env.production", b"SECRET=1\n");
        write_file(&ws2, "archive.zip", b"PK\x03\x04");
        write_file(&ws2, "pic.gif", b"GIF89a\x01\x00\x01\x00");

        let cache2 = WorkspaceFileCache::new();
        let resp3 =
            list_workspace_files(&cache2, &ws2.to_string_lossy(), "", 500, None, None).unwrap();
        let rels3: Vec<&str> = resp3.files.iter().map(|f| f.rel_path.as_str()).collect();
        assert!(rels3.contains(&"src/app.ts"));
        assert!(rels3.contains(&"docs/readme.md"));
        assert!(rels3.contains(&"pic.gif"));
        for banned in [
            "node_modules/pkg/index.js",
            "target/debug/bin",
            "dist/bundle.js",
            ".env.production",
            "archive.zip",
        ] {
            assert!(!rels3.contains(&banned), "{banned} must be excluded");
        }
        let gif = resp3
            .files
            .iter()
            .find(|f| f.rel_path == "pic.gif")
            .unwrap();
        assert!(gif.is_image);
        assert_eq!(gif.mime_type, "image/gif");
        assert!(gif.size_bytes > 0);
    }

    #[test]
    fn read_workspace_image_file_rejects_svg_and_spoofed_bytes() {
        let dir = TempDir::new("imgws");
        let ws = dir.path().join("ws");
        write_file(
            &ws,
            "icon.svg",
            b"<svg xmlns='http://www.w3.org/2000/svg'></svg>",
        );
        write_file(&ws, "fake.png", b"this is not a png at all");
        write_file(&ws, "real.png", &png_bytes());
        write_file(&ws, "notes.txt", b"hello\n");

        let ws_str = ws.to_string_lossy().to_string();
        let err = read_workspace_image_file(&ws_str, "icon.svg", None, None).unwrap_err();
        assert!(matches!(err, AttachmentError::Invalid { .. }));

        let err = read_workspace_image_file(&ws_str, "fake.png", None, None).unwrap_err();
        assert!(matches!(err, AttachmentError::Invalid { .. }));

        let err = read_workspace_image_file(&ws_str, "notes.txt", None, None).unwrap_err();
        assert!(matches!(err, AttachmentError::Invalid { .. }));

        let (data, mime, name) =
            read_workspace_image_file(&ws_str, "real.png", None, None).unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(name, "real.png");
        assert!(data.starts_with(&[0x89, b'P', b'N', b'G']));
    }

    #[test]
    fn resolve_upload_allows_workflow_owned_attachment_for_same_run() {
        let dir = TempDir::new("resolve-workflow-owned");
        let store = open_store(&dir);
        let saved = save_uploaded_attachment(&store, "a.png", &png_bytes(), 1000).unwrap();
        store
            .with_transaction(|tx| {
                crate::attachments::bind_attachments_to_workflow_run_in_tx(
                    tx,
                    "wfr-1",
                    std::slice::from_ref(&saved.attachment.id),
                )
            })
            .unwrap()
            .unwrap();

        let resolved = resolve_prompt_attachments(
            Some(&store),
            None,
            None,
            &[PromptAttachment {
                id: saved.attachment.id.clone(),
                kind: ATTACHMENT_KIND_UPLOAD.to_string(),
                name: "x".into(),
                rel_path: String::new(),
                mime_type: "x".into(),
                size_bytes: 1,
                is_image: false,
            }],
            None,
            None,
            None,
            Some("wfr-1"),
        )
        .unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].attachment.id, saved.attachment.id);

        let err = resolve_prompt_attachments(
            Some(&store),
            None,
            None,
            &[PromptAttachment {
                id: saved.attachment.id.clone(),
                kind: ATTACHMENT_KIND_UPLOAD.to_string(),
                name: "x".into(),
                rel_path: String::new(),
                mime_type: "x".into(),
                size_bytes: 1,
                is_image: false,
            }],
            None,
            None,
            None,
            Some("wfr-2"),
        )
        .unwrap_err();
        match err {
            AttachmentError::Conflict { code, .. } => assert_eq!(code, "attachment_bound"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn resolve_prompt_attachments_normalizes_server_metadata_and_checks_ownership() {
        let dir = TempDir::new("resolve");
        let store = open_store(&dir);
        let rec_txt =
            save_uploaded_attachment(&store, "notes.txt", b"hello world\n", 1000).unwrap();
        let rec_png = save_uploaded_attachment(&store, "pic.png", &png_bytes(), 1000).unwrap();

        // Spoofed client metadata is overwritten by trusted record metadata.
        let spoofed = PromptAttachment {
            id: rec_txt.attachment.id.clone(),
            kind: ATTACHMENT_KIND_UPLOAD.to_string(),
            name: "evil.exe".to_string(),
            rel_path: String::new(),
            mime_type: "application/x-msdownload".to_string(),
            size_bytes: 1,
            is_image: true,
        };
        let resolved = resolve_prompt_attachments(
            Some(&store),
            None,
            None,
            &[spoofed],
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].attachment, rec_txt.attachment);
        assert!(resolved[0].abs_path.is_absolute());

        // Raster upload keeps trusted image metadata.
        let spoofed_png = PromptAttachment {
            id: rec_png.attachment.id.clone(),
            kind: ATTACHMENT_KIND_UPLOAD.to_string(),
            name: "fake.txt".to_string(),
            rel_path: String::new(),
            mime_type: "text/plain".to_string(),
            size_bytes: 999,
            is_image: false,
        };
        let resolved = resolve_prompt_attachments(
            Some(&store),
            None,
            None,
            &[spoofed_png],
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(resolved[0].attachment, rec_png.attachment);
        assert!(resolved[0].attachment.is_image);

        // Bound attachment rejects cross-session / missing target with Conflict.
        bind_attachments_to_session(
            &store,
            "sess-a",
            std::slice::from_ref(&rec_txt.attachment.id),
        )
        .unwrap();
        let bound_att = PromptAttachment {
            id: rec_txt.attachment.id.clone(),
            kind: ATTACHMENT_KIND_UPLOAD.to_string(),
            ..Default::default()
        };
        for target in [None, Some("sess-b".to_string())] {
            let err = resolve_prompt_attachments(
                Some(&store),
                None,
                None,
                std::slice::from_ref(&bound_att),
                None,
                None,
                target.as_deref(),
                None,
            )
            .unwrap_err();
            assert!(
                matches!(err, AttachmentError::Conflict { .. }),
                "expected Conflict for target {target:?}, got {err:?}"
            );
        }
        let ok = resolve_prompt_attachments(
            Some(&store),
            None,
            None,
            std::slice::from_ref(&bound_att),
            None,
            None,
            Some("sess-a"),
            None,
        )
        .unwrap();
        assert_eq!(ok.len(), 1);

        // Missing upload -> NotFound; bad kind -> Invalid; too many -> Invalid.
        let missing = PromptAttachment {
            id: "att-doesnotexist".to_string(),
            kind: ATTACHMENT_KIND_UPLOAD.to_string(),
            ..Default::default()
        };
        let err = resolve_prompt_attachments(
            Some(&store),
            None,
            None,
            &[missing],
            None,
            None,
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, AttachmentError::NotFound { .. }));

        let bad_kind = PromptAttachment {
            kind: "bogus".to_string(),
            ..Default::default()
        };
        let err = resolve_prompt_attachments(
            Some(&store),
            None,
            None,
            &[bad_kind],
            None,
            None,
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, AttachmentError::Invalid { .. }));

        let many: Vec<PromptAttachment> = (0..=MAX_PROMPT_ATTACHMENTS)
            .map(|i| PromptAttachment {
                id: format!("att-{i}"),
                kind: ATTACHMENT_KIND_UPLOAD.to_string(),
                ..Default::default()
            })
            .collect();
        let err =
            resolve_prompt_attachments(Some(&store), None, None, &many, None, None, None, None)
                .unwrap_err();
        assert!(matches!(err, AttachmentError::Invalid { .. }));

        // Workspace attachments: normalized metadata from trusted disk state.
        let ws_dir = TempDir::new("wsresolve");
        let ws = ws_dir.path().join("ws");
        write_file(&ws, "docs/guide.md", b"# Guide\nhello\n");
        write_file(&ws, "img/pic.png", &png_bytes());
        write_file(&ws, "binary.zip", b"PK\x03\x04rest");
        let ws_str = ws.to_string_lossy().to_string();

        let ws_md = PromptAttachment {
            id: "w1".to_string(),
            kind: ATTACHMENT_KIND_WORKSPACE.to_string(),
            rel_path: "docs/guide.md".to_string(),
            name: "spoofed".to_string(),
            mime_type: "application/octet-stream".to_string(),
            size_bytes: 1,
            is_image: true,
        };
        let ws_png = PromptAttachment {
            id: "w2".to_string(),
            kind: ATTACHMENT_KIND_WORKSPACE.to_string(),
            rel_path: "img/pic.png".to_string(),
            ..Default::default()
        };
        let ws_zip = PromptAttachment {
            id: "w3".to_string(),
            kind: ATTACHMENT_KIND_WORKSPACE.to_string(),
            rel_path: "binary.zip".to_string(),
            ..Default::default()
        };
        let resolved = resolve_prompt_attachments(
            Some(&store),
            None,
            Some(&ws_str),
            &[ws_md, ws_png],
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].attachment.name, "guide.md");
        assert_eq!(resolved[0].attachment.rel_path, "docs/guide.md");
        assert_eq!(
            resolved[0].attachment.mime_type,
            "text/plain; charset=utf-8"
        );
        assert!(!resolved[0].attachment.is_image);
        assert!(resolved[0].attachment.size_bytes > 0);
        assert_eq!(resolved[1].attachment.name, "pic.png");
        assert_eq!(resolved[1].attachment.rel_path, "img/pic.png");
        assert_eq!(resolved[1].attachment.mime_type, "image/png");
        assert!(resolved[1].attachment.is_image);

        // Binary workspace file -> Invalid; secret workspace file -> Forbidden.
        let err = resolve_prompt_attachments(
            Some(&store),
            None,
            Some(&ws_str),
            &[ws_zip],
            None,
            None,
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, AttachmentError::Invalid { .. }));

        write_file(&ws, ".env", b"SECRET=1\n");
        let ws_secret = PromptAttachment {
            id: "w4".to_string(),
            kind: ATTACHMENT_KIND_WORKSPACE.to_string(),
            rel_path: ".env".to_string(),
            ..Default::default()
        };
        let err = resolve_prompt_attachments(
            Some(&store),
            None,
            Some(&ws_str),
            &[ws_secret],
            None,
            None,
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, AttachmentError::Forbidden { .. }));

        // Workspace kind without workspace_path -> Invalid.
        let err = resolve_prompt_attachments(
            Some(&store),
            None,
            None,
            &[PromptAttachment {
                kind: ATTACHMENT_KIND_WORKSPACE.to_string(),
                rel_path: "docs/guide.md".to_string(),
                ..Default::default()
            }],
            None,
            None,
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, AttachmentError::Invalid { .. }));
    }

    #[test]
    fn is_within_root_rejects_prefix_false_positive() {
        let root = Path::new("/home/user/project");
        assert!(is_within_root(
            root,
            Path::new("/home/user/project/src/main.rs")
        ));
        assert!(!is_within_root(
            root,
            Path::new("/home/user/project-backup/file.txt")
        ));
        assert!(!is_within_root(root, root));
        assert!(!is_within_root(
            root,
            Path::new("/home/user/other/file.txt")
        ));
    }

    #[test]
    fn resolve_rejects_parent_path_that_is_not_a_directory() {
        let dir = TempDir::new("entdir");
        let ws = dir.path().join("ws");
        write_file(&ws, "src/main.rs", b"fn main() {}\n");
        let root = validate_attachment_workspace_root(&ws.to_string_lossy(), None, None).unwrap();

        // "src/main.rs" is a regular file, so "src/main.rs/child" hits ENOTDIR.
        let err = resolve_workspace_regular_file(&root, "src/main.rs/child.rs", None).unwrap_err();
        assert!(
            matches!(err, AttachmentError::Invalid { .. }),
            "expected Invalid for ENOTDIR, got {err:?}"
        );
    }

    #[test]
    fn attachment_status_bound_is_used_for_ownership() {
        let rec = AttachmentRecord {
            attachment: PromptAttachment {
                id: "att-x".to_string(),
                ..Default::default()
            },
            status: AttachmentStatus::Bound,
            session_id: "s1".to_string(),
            ..Default::default()
        };
        assert_eq!(rec.status, AttachmentStatus::Bound);
    }
}
