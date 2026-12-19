use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rand::RngCore as _;
use url::Url;

use crate::models::{
    DirEntry, DirListing, PROJECT_SOURCE_GIT_CLONE, PROJECT_SOURCE_GITHUB, PROJECT_SOURCE_GITLAB,
    Project, ProjectCloneJob, ProjectCloneStatus,
};

const MAX_SYMLINK_DEPTH: usize = 40;
const MAX_PROJECT_NAME_CHARS: usize = 100;
const DEFAULT_CLONE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const JOB_RETENTION_TTL_MS: i64 = 15 * 60 * 1000;
const MAX_GIT_OUTPUT_BYTES: usize = 8192;
const ASKPASS_TOKEN_ENV: &str = "AD_GIT_ASKPASS_TOKEN";
const SENSITIVE_REL_DIRS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".agent-manager",
    ".agent-desk",
    "Library/Keychains",
];

static CLONE_JOB_SEQ: AtomicU64 = AtomicU64::new(1);

/// Errors returned by `$HOME`-jailed filesystem operations and async Git cloning.
#[derive(Debug)]
pub enum ProjectFsError {
    OutsideHome,
    SensitivePath,
    NotDirectory,
    AlreadyExists,
    NotFound(String),
    InvalidProjectName(String),
    InvalidRemoteUrl(String),
    CloneInProgress,
    ClonerClosed,
    GitFailed(String),
    Io(io::Error),
}

impl ProjectFsError {
    /// Returns the machine-readable error code for REST API responses.
    pub fn code(&self) -> &'static str {
        match self {
            Self::OutsideHome => "outside_home",
            Self::SensitivePath => "sensitive_path",
            Self::NotDirectory => "not_directory",
            Self::AlreadyExists => "already_exists",
            Self::NotFound(_) => "not_found",
            Self::InvalidProjectName(_) => "invalid_project_name",
            Self::InvalidRemoteUrl(_) => "invalid_remote_url",
            Self::CloneInProgress => "clone_in_progress",
            Self::ClonerClosed => "cloner_closed",
            Self::GitFailed(_) => "git_failed",
            Self::Io(_) => "io_error",
        }
    }
}

impl fmt::Display for ProjectFsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutsideHome => f.write_str("path is outside home directory"),
            Self::SensitivePath => f.write_str("path is a protected sensitive directory"),
            Self::NotDirectory => f.write_str("path is not a directory"),
            Self::AlreadyExists => f.write_str("target path already exists"),
            Self::NotFound(msg) => write!(f, "path not found: {msg}"),
            Self::InvalidProjectName(msg) | Self::InvalidRemoteUrl(msg) | Self::GitFailed(msg) => {
                f.write_str(msg)
            }
            Self::CloneInProgress => f.write_str("clone already in progress for target path"),
            Self::ClonerClosed => f.write_str("clone manager is closed"),
            Self::Io(err) => write!(f, "I/O error: {err}"),
        }
    }
}

impl std::error::Error for ProjectFsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for ProjectFsError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Validates a new project folder name and returns the trimmed name.
pub fn validate_project_name(raw: &str) -> Result<String, ProjectFsError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ProjectFsError::InvalidProjectName(
            "Tên dự án không được để trống".to_string(),
        ));
    }
    if trimmed.chars().count() > MAX_PROJECT_NAME_CHARS {
        return Err(ProjectFsError::InvalidProjectName(format!(
            "Tên dự án tối đa {MAX_PROJECT_NAME_CHARS} ký tự"
        )));
    }
    if trimmed == "." || trimmed == ".." {
        return Err(ProjectFsError::InvalidProjectName(
            "Tên dự án không hợp lệ".to_string(),
        ));
    }
    if trimmed.starts_with('.') || trimmed.starts_with('-') {
        return Err(ProjectFsError::InvalidProjectName(
            "Tên dự án không được bắt đầu bằng '.' hoặc '-'".to_string(),
        ));
    }
    if trimmed
        .chars()
        .any(|ch| matches!(ch, '/' | '\\' | ':' | '\0') || ch.is_control())
    {
        return Err(ProjectFsError::InvalidProjectName(
            "Tên dự án chứa ký tự không hợp lệ".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Validated metadata derived from an HTTPS/HTTP/SSH/SCP Git clone URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedGitCloneUrl {
    pub normalized_url: String,
    pub provider: String,
    pub remote_full_name: String,
    pub default_folder_name: String,
}

/// Parses and validates a direct Git clone URL (HTTPS, HTTP, SSH, or SCP-like syntax).
pub fn parse_and_validate_clone_url(raw: &str) -> Result<ParsedGitCloneUrl, ProjectFsError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ProjectFsError::InvalidRemoteUrl(
            "Git URL không được để trống".to_string(),
        ));
    }
    if trimmed.starts_with('-') {
        return Err(ProjectFsError::InvalidRemoteUrl(
            "Git URL không được bắt đầu bằng '-'".to_string(),
        ));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '\0' || ch == '\\')
    {
        return Err(ProjectFsError::InvalidRemoteUrl(
            "Git URL chứa khoảng trắng hoặc ký tự không hợp lệ".to_string(),
        ));
    }
    if trimmed.contains("ext::") || trimmed.starts_with("file:") {
        return Err(ProjectFsError::InvalidRemoteUrl(
            "Giao thức Git này không được hỗ trợ".to_string(),
        ));
    }

    if trimmed.contains("://") {
        let parsed = Url::parse(trimmed).map_err(|err| {
            ProjectFsError::InvalidRemoteUrl(format!("Git URL không hợp lệ: {err}"))
        })?;
        let scheme = parsed.scheme();
        if !matches!(scheme, "https" | "http" | "ssh") {
            return Err(ProjectFsError::InvalidRemoteUrl(format!(
                "Chỉ hỗ trợ giao thức https, http, ssh (nhận '{scheme}')"
            )));
        }
        if parsed.password().is_some() {
            return Err(ProjectFsError::InvalidRemoteUrl(
                "Git URL không được chứa mật khẩu hoặc token nhúng sẵn".to_string(),
            ));
        }
        if matches!(scheme, "https" | "http") && !parsed.username().is_empty() {
            return Err(ProjectFsError::InvalidRemoteUrl(
                "Git HTTPS/HTTP URL không được chứa thông tin đăng nhập nhúng sẵn".to_string(),
            ));
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(ProjectFsError::InvalidRemoteUrl(
                "Git URL không được chứa query hoặc fragment".to_string(),
            ));
        }
        let Some(host) = parsed.host_str().filter(|h| !h.is_empty()) else {
            return Err(ProjectFsError::InvalidRemoteUrl(
                "Git URL thiếu tên máy chủ (host)".to_string(),
            ));
        };
        let raw_path = parsed.path().trim_start_matches('/');
        let segments = validate_remote_path_segments(raw_path)?;
        let remote_full_name = segments.join("/");
        let default_folder_name = segments
            .last()
            .cloned()
            .ok_or_else(|| ProjectFsError::InvalidRemoteUrl("Thiếu tên repository".to_string()))?;
        let provider = detect_provider_from_host(host);
        let mut normalized = trimmed.trim_end_matches('/').to_string();
        if !normalized.ends_with(".git") {
            normalized.push_str(".git");
        }
        return Ok(ParsedGitCloneUrl {
            normalized_url: normalized,
            provider,
            remote_full_name,
            default_folder_name,
        });
    }

    // SCP-like syntax: git@host:owner/repo[.git]
    let Some((user_host, path_part)) = trimmed.split_once(':') else {
        return Err(ProjectFsError::InvalidRemoteUrl(
            "Git URL phải dùng định dạng https://..., ssh://..., hoặc git@host:owner/repo.git"
                .to_string(),
        ));
    };
    if user_host.starts_with('/') || path_part.starts_with('/') {
        return Err(ProjectFsError::InvalidRemoteUrl(
            "Đường dẫn local hoặc SCP path bắt đầu bằng '/' không được hỗ trợ".to_string(),
        ));
    }
    if path_part.contains('?') || path_part.contains('#') {
        return Err(ProjectFsError::InvalidRemoteUrl(
            "Git URL không được chứa query hoặc fragment".to_string(),
        ));
    }
    let Some((user, host)) = user_host.split_once('@') else {
        return Err(ProjectFsError::InvalidRemoteUrl(
            "SCP Git URL phải có dạng user@host:owner/repo.git".to_string(),
        ));
    };
    if user.is_empty()
        || user.contains(':')
        || !user
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return Err(ProjectFsError::InvalidRemoteUrl(
            "Tên user trong SCP Git URL không hợp lệ".to_string(),
        ));
    }
    if host.is_empty()
        || host.contains('@')
        || !host
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-'))
    {
        return Err(ProjectFsError::InvalidRemoteUrl(
            "Tên host trong SCP Git URL không hợp lệ".to_string(),
        ));
    }

    let segments = validate_remote_path_segments(path_part)?;
    let remote_full_name = segments.join("/");
    let default_folder_name = segments
        .last()
        .cloned()
        .ok_or_else(|| ProjectFsError::InvalidRemoteUrl("Thiếu tên repository".to_string()))?;
    let provider = detect_provider_from_host(host);
    let normalized_url = format!("{user}@{host}:{remote_full_name}.git");

    Ok(ParsedGitCloneUrl {
        normalized_url,
        provider,
        remote_full_name,
        default_folder_name,
    })
}

fn validate_remote_path_segments(raw_path: &str) -> Result<Vec<String>, ProjectFsError> {
    let trimmed = raw_path.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(ProjectFsError::InvalidRemoteUrl(
            "Đường dẫn repository không được để trống".to_string(),
        ));
    }
    if trimmed.starts_with('/') {
        return Err(ProjectFsError::InvalidRemoteUrl(
            "Đường dẫn repository không hợp lệ".to_string(),
        ));
    }
    let clean = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let segments: Vec<String> = clean.split('/').map(ToString::to_string).collect();
    if segments.len() < 2 {
        return Err(ProjectFsError::InvalidRemoteUrl(
            "Đường dẫn repository phải gồm ít nhất owner/repo".to_string(),
        ));
    }
    for seg in &segments {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(ProjectFsError::InvalidRemoteUrl(
                "Đường dẫn repository chứa segment không hợp lệ".to_string(),
            ));
        }
        if seg.starts_with('-') {
            return Err(ProjectFsError::InvalidRemoteUrl(
                "Tên segment repository không được bắt đầu bằng '-'".to_string(),
            ));
        }
        if !seg
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
        {
            return Err(ProjectFsError::InvalidRemoteUrl(format!(
                "Đường dẫn repository chứa ký tự không hợp lệ trong '{seg}'"
            )));
        }
    }
    Ok(segments)
}

fn detect_provider_from_host(host: &str) -> String {
    let lower = host.to_ascii_lowercase();
    if lower == "github.com" || lower.ends_with(".github.com") {
        PROJECT_SOURCE_GITHUB.to_string()
    } else if lower == "gitlab.com" || lower.ends_with(".gitlab.com") || lower.contains("gitlab") {
        PROJECT_SOURCE_GITLAB.to_string()
    } else {
        PROJECT_SOURCE_GIT_CLONE.to_string()
    }
}

/// Redacts raw, trimmed, and percent-encoded occurrences of `secret` from `text`.
pub fn redact_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        return text.to_string();
    }
    let mut candidates = Vec::with_capacity(4);
    candidates.push(secret.to_string());
    let trimmed = secret.trim();
    if !trimmed.is_empty() && trimmed != secret {
        candidates.push(trimmed.to_string());
    }
    let upper_encoded = percent_encode_rfc3986(trimmed, true);
    if !upper_encoded.is_empty() && !candidates.contains(&upper_encoded) {
        candidates.push(upper_encoded);
    }
    let lower_encoded = percent_encode_rfc3986(trimmed, false);
    if !lower_encoded.is_empty() && !candidates.contains(&lower_encoded) {
        candidates.push(lower_encoded);
    }

    let mut out = text.to_string();
    for cand in candidates {
        if !cand.is_empty() {
            out = out.replace(&cand, "[REDACTED]");
        }
    }
    out
}

fn percent_encode_rfc3986(input: &str, uppercase: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else if uppercase {
            out.push_str(&format!("%{byte:02X}"));
        } else {
            out.push_str(&format!("%{byte:02x}"));
        }
    }
    out
}

/// `$HOME`-jailed filesystem service for folder browsing, project import, and local creation.
#[derive(Debug, Clone)]
pub struct ProjectFsService {
    home_dir: PathBuf,
}

impl ProjectFsService {
    /// Creates a new filesystem service jailed to `home_dir`.
    pub fn new(home_dir: PathBuf) -> Self {
        Self { home_dir }
    }

    /// Returns the configured (non-canonicalized) home directory.
    pub fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    /// Returns the canonicalized home directory path.
    pub fn resolved_home(&self) -> Result<PathBuf, ProjectFsError> {
        if self.home_dir.as_os_str().is_empty() {
            return Err(ProjectFsError::OutsideHome);
        }
        Ok(fs::canonicalize(&self.home_dir)?)
    }

    /// Returns `true` when `target` equals `$HOME` or resides in a protected sensitive directory.
    pub fn is_sensitive_path(&self, target: &Path) -> bool {
        let Ok(home_resolved) = self.resolved_home() else {
            return true;
        };
        let resolved_target = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
        is_sensitive_path_with_home(&home_resolved, &resolved_target)
    }

    /// Returns `true` when `target` resides in a protected sensitive subdirectory of `$HOME`.
    pub fn is_sensitive_subdir(&self, target: &Path) -> bool {
        let Ok(home_resolved) = self.resolved_home() else {
            return true;
        };
        let resolved_target = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
        is_sensitive_subdir_with_home(&home_resolved, &resolved_target)
    }

    /// Resolves `raw_path` within `$HOME`, following symlinks and optionally allowing a missing leaf.
    pub fn resolve_safe_dir(
        &self,
        raw_path: &str,
        allow_missing_leaf: bool,
    ) -> Result<PathBuf, ProjectFsError> {
        if raw_path.contains('\0') {
            return Err(ProjectFsError::OutsideHome);
        }
        let home_resolved = self.resolved_home()?;
        let expanded = expand_path(raw_path, &home_resolved);
        resolve_safe_dir_with_home(&home_resolved, &expanded, allow_missing_leaf, 0)
    }

    /// Lists visible subdirectories inside `raw_path` (jailed to `$HOME`).
    pub fn list_dirs(
        &self,
        raw_path: &str,
        registered_paths: &HashSet<String>,
    ) -> Result<DirListing, ProjectFsError> {
        let home_resolved = self.resolved_home()?;
        let dir = self.resolve_safe_dir(raw_path, false)?;
        if is_sensitive_subdir_with_home(&home_resolved, &dir) {
            return Err(ProjectFsError::SensitivePath);
        }

        let mut normalized_registered =
            HashSet::with_capacity(registered_paths.len().saturating_mul(2));
        for raw in registered_paths {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let cleaned = strip_trailing_slashes(trimmed);
            normalized_registered.insert(cleaned.to_string());
            if let Ok(canon) = fs::canonicalize(trimmed) {
                normalized_registered.insert(canon.to_string_lossy().into_owned());
            }
        }

        let mut entries = Vec::new();
        for item in fs::read_dir(&dir)? {
            let item = item?;
            let name = item.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let entry_path = dir.join(&name);
            let file_type = match item.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };

            let resolved_entry = if file_type.is_symlink() {
                let Ok(target) = fs::canonicalize(&entry_path) else {
                    continue;
                };
                if !target.starts_with(&home_resolved)
                    || is_sensitive_subdir_with_home(&home_resolved, &target)
                    || !target.is_dir()
                {
                    continue;
                }
                target
            } else if file_type.is_dir() {
                if is_sensitive_subdir_with_home(&home_resolved, &entry_path) {
                    continue;
                }
                entry_path.clone()
            } else {
                continue;
            };

            let is_git_repo = fs::symlink_metadata(entry_path.join(".git")).is_ok();
            let entry_str = entry_path.to_string_lossy().into_owned();
            let resolved_str = resolved_entry.to_string_lossy().into_owned();
            let imported = normalized_registered.contains(strip_trailing_slashes(&entry_str))
                || normalized_registered.contains(strip_trailing_slashes(&resolved_str));

            entries.push(DirEntry {
                name,
                path: entry_str,
                is_git_repo,
                imported,
            });
        }

        entries.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
        });

        let parent = if dir == home_resolved {
            String::new()
        } else {
            dir.parent()
                .filter(|p| p.starts_with(&home_resolved))
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default()
        };

        Ok(DirListing {
            path: dir.to_string_lossy().into_owned(),
            parent,
            entries,
        })
    }

    /// Validates an existing directory suitable for local project import.
    pub fn validate_import_dir(&self, raw_path: &str) -> Result<PathBuf, ProjectFsError> {
        let home_resolved = self.resolved_home()?;
        let resolved = self.resolve_safe_dir(raw_path, false)?;
        if is_sensitive_path_with_home(&home_resolved, &resolved) {
            return Err(ProjectFsError::SensitivePath);
        }
        Ok(resolved)
    }

    /// Validates a default workspace parent directory (`$HOME` itself is permitted).
    pub fn validate_workspace_dir(&self, raw_path: &str) -> Result<PathBuf, ProjectFsError> {
        let home_resolved = self.resolved_home()?;
        let resolved = self.resolve_safe_dir(raw_path, true)?;
        if is_sensitive_subdir_with_home(&home_resolved, &resolved) {
            return Err(ProjectFsError::SensitivePath);
        }
        Ok(resolved)
    }

    /// Creates `<parent_dir>/<name>` inside `$HOME`, optionally running `git init`.
    pub fn create_local_project(
        &self,
        parent_dir: &str,
        name: &str,
        init_git: bool,
    ) -> Result<PathBuf, ProjectFsError> {
        let clean_name = validate_project_name(name)?;
        let home_resolved = self.resolved_home()?;
        let resolved_parent = self.resolve_safe_dir(parent_dir, true)?;
        if is_sensitive_subdir_with_home(&home_resolved, &resolved_parent) {
            return Err(ProjectFsError::SensitivePath);
        }

        let target = resolved_parent.join(&clean_name);
        if !target.starts_with(&home_resolved) {
            return Err(ProjectFsError::OutsideHome);
        }
        if is_sensitive_path_with_home(&home_resolved, &target) {
            return Err(ProjectFsError::SensitivePath);
        }

        match fs::symlink_metadata(&target) {
            Ok(_) => return Err(ProjectFsError::AlreadyExists),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(ProjectFsError::Io(err)),
        }

        fs::create_dir_all(&resolved_parent)?;
        fs::create_dir(&target).map_err(|err| {
            if err.kind() == io::ErrorKind::AlreadyExists {
                ProjectFsError::AlreadyExists
            } else {
                ProjectFsError::Io(err)
            }
        })?;

        if init_git {
            let git_bin = resolve_git_binary();
            let output = Command::new(git_bin)
                .arg("init")
                .current_dir(&target)
                .output();
            match output {
                Ok(out) if out.status.success() => {}
                Ok(out) => {
                    let _ = fs::remove_dir_all(&target);
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    let detail = if !stderr.is_empty() { stderr } else { stdout };
                    return Err(ProjectFsError::GitFailed(format!(
                        "git init thất bại: {detail}"
                    )));
                }
                Err(err) => {
                    let _ = fs::remove_dir_all(&target);
                    return Err(ProjectFsError::GitFailed(format!(
                        "Không thể chạy git init: {err}"
                    )));
                }
            }
        }

        Ok(target)
    }
}

fn expand_path(raw_path: &str, home_resolved: &Path) -> PathBuf {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed == "~" {
        return home_resolved.to_path_buf();
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        return home_resolved.join(rest);
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        home_resolved.join(path)
    }
}

fn is_sensitive_subdir_with_home(home_resolved: &Path, target_resolved: &Path) -> bool {
    let Ok(rel) = target_resolved.strip_prefix(home_resolved) else {
        return false;
    };
    SENSITIVE_REL_DIRS
        .iter()
        .any(|sens| rel.starts_with(Path::new(sens)))
}

fn is_sensitive_path_with_home(home_resolved: &Path, target_resolved: &Path) -> bool {
    target_resolved == home_resolved
        || is_sensitive_subdir_with_home(home_resolved, target_resolved)
}

fn resolve_safe_dir_with_home(
    home_resolved: &Path,
    expanded: &Path,
    allow_missing_leaf: bool,
    depth: usize,
) -> Result<PathBuf, ProjectFsError> {
    if depth > MAX_SYMLINK_DEPTH {
        return Err(ProjectFsError::Io(io::Error::other(
            "too many levels of symbolic links",
        )));
    }

    if let Ok(resolved) = fs::canonicalize(expanded) {
        if !resolved.starts_with(home_resolved) {
            return Err(ProjectFsError::OutsideHome);
        }
        if !resolved.is_dir() {
            return Err(ProjectFsError::NotDirectory);
        }
        return Ok(resolved);
    }

    let mut cur = expanded.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let link_target = fs::read_link(&cur)?;
                    let mut next = if link_target.is_absolute() {
                        link_target
                    } else {
                        cur.parent().unwrap_or(Path::new("/")).join(link_target)
                    };
                    for segment in tail.iter().rev() {
                        next.push(segment);
                    }
                    return resolve_safe_dir_with_home(
                        home_resolved,
                        &next,
                        allow_missing_leaf,
                        depth.saturating_add(1),
                    );
                }

                let resolved_anc = fs::canonicalize(&cur)?;
                if !resolved_anc.starts_with(home_resolved) {
                    return Err(ProjectFsError::OutsideHome);
                }
                if !meta.is_dir() {
                    return Err(ProjectFsError::NotDirectory);
                }
                if !allow_missing_leaf {
                    return Err(ProjectFsError::NotFound(expanded.display().to_string()));
                }

                let mut candidate = resolved_anc.clone();
                for segment in tail.iter().rev() {
                    let seg_path = Path::new(segment);
                    for comp in seg_path.components() {
                        match comp {
                            Component::Normal(part) => candidate.push(part),
                            Component::CurDir => {}
                            Component::ParentDir => {
                                if candidate == *home_resolved {
                                    return Err(ProjectFsError::OutsideHome);
                                }
                                if !candidate.pop() {
                                    return Err(ProjectFsError::OutsideHome);
                                }
                            }
                            Component::RootDir | Component::Prefix(_) => {
                                return Err(ProjectFsError::OutsideHome);
                            }
                        }
                    }
                }
                if !candidate.starts_with(home_resolved) {
                    return Err(ProjectFsError::OutsideHome);
                }
                return Ok(candidate);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let Some(file_name) = cur.file_name().map(|n| n.to_os_string()) else {
                    return Err(ProjectFsError::OutsideHome);
                };
                let Some(parent) = cur.parent().map(Path::to_path_buf) else {
                    return Err(ProjectFsError::OutsideHome);
                };
                if parent == cur {
                    return Err(ProjectFsError::OutsideHome);
                }
                tail.push(file_name);
                cur = parent;
            }
            Err(err) => {
                if err.raw_os_error() == Some(libc::ENOTDIR) {
                    return Err(ProjectFsError::NotDirectory);
                }
                return Err(ProjectFsError::Io(err));
            }
        }
    }
}

fn strip_trailing_slashes(raw: &str) -> &str {
    if raw == "/" {
        raw
    } else {
        raw.trim_end_matches('/')
    }
}

fn resolve_git_binary() -> PathBuf {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("git");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    for fallback in [
        "/usr/bin/git",
        "/opt/homebrew/bin/git",
        "/usr/local/bin/git",
    ] {
        let candidate = PathBuf::from(fallback);
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("git")
}

/// Request payload to start an asynchronous Git clone job.
#[derive(Debug, Clone, Default)]
pub struct CloneStartRequest {
    pub url: String,
    pub parent_dir: String,
    pub folder_name: Option<String>,
    pub token: Option<String>,
    pub git_account_id: Option<String>,
    pub allowed_roots: Option<Vec<PathBuf>>,
}

/// Pluggable Git clone execution backend (mockable in tests).
pub trait GitCloneRunner: Send + Sync {
    fn clone_repo(
        &self,
        clone_url: &str,
        target_path: &Path,
        extra_env: &[(String, String)],
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<(), String>;
}

/// Default runner invoking `git -c credential.helper= clone -- <url> <target>`.
#[derive(Debug, Default)]
pub struct DefaultGitCloneRunner;

impl GitCloneRunner for DefaultGitCloneRunner {
    fn clone_repo(
        &self,
        clone_url: &str,
        target_path: &Path,
        extra_env: &[(String, String)],
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<(), String> {
        let mut cmd = Command::new(resolve_git_binary());
        if extra_env.iter().any(|(k, _)| k == "GIT_ASKPASS") {
            cmd.args(["-c", "credential.helper="]);
        }
        cmd.args(["clone", "--", clone_url])
            .arg(target_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .envs(extra_env.iter().map(|(k, v)| (k.as_str(), v.as_str())));

        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            cmd.process_group(0);
        }

        let mut child = cmd
            .spawn()
            .map_err(|err| format!("Không thể chạy git clone: {err}"))?;
        let pid = child.id();

        let stdout_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
        let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
        let stdout_thread = child
            .stdout
            .take()
            .map(|r| spawn_bounded_reader(r, Arc::clone(&stdout_buf)));
        let stderr_thread = child
            .stderr
            .take()
            .map(|r| spawn_bounded_reader(r, Arc::clone(&stderr_buf)));

        let deadline = Instant::now() + timeout;
        let exit_result = loop {
            if cancel.load(Ordering::SeqCst) {
                kill_process_group(pid);
                let _ = child.wait();
                break Err("Đã hủy quá trình clone".to_string());
            }
            if Instant::now() >= deadline {
                kill_process_group(pid);
                let _ = child.wait();
                break Err("Quá thời gian chờ git clone".to_string());
            }
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => thread::sleep(Duration::from_millis(25)),
                Err(err) => {
                    kill_process_group(pid);
                    let _ = child.wait();
                    break Err(format!("Lỗi theo dõi git clone: {err}"));
                }
            }
        };

        if let Some(h) = stdout_thread {
            let _ = h.join();
        }
        if let Some(h) = stderr_thread {
            let _ = h.join();
        }

        let status = exit_result?;
        if status.success() {
            return Ok(());
        }
        let stderr = buffer_to_trimmed_string(&stderr_buf);
        let stdout = buffer_to_trimmed_string(&stdout_buf);
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        if detail.is_empty() {
            Err(format!("git clone thất bại (mã thoát {status})"))
        } else {
            Err(format!("git clone thất bại: {detail}"))
        }
    }
}

fn spawn_bounded_reader<R: Read + Send + 'static>(
    mut reader: R,
    buf: Arc<Mutex<Vec<u8>>>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut chunk = [0u8; 1024];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut guard = buf.lock().unwrap_or_else(|p| p.into_inner());
                    if guard.len() < MAX_GIT_OUTPUT_BYTES {
                        let remaining = MAX_GIT_OUTPUT_BYTES.saturating_sub(guard.len());
                        let take = n.min(remaining);
                        guard.extend_from_slice(&chunk[..take]);
                    }
                }
            }
        }
    })
}

fn buffer_to_trimmed_string(buf: &Mutex<Vec<u8>>) -> String {
    let guard = buf.lock().unwrap_or_else(|p| p.into_inner());
    String::from_utf8_lossy(&guard).trim().to_string()
}

fn kill_process_group(pid: u32) {
    #[cfg(unix)]
    {
        if let Ok(pgid) = i32::try_from(pid)
            && pgid > 0
        {
            unsafe {
                let _ = libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

struct AskpassScriptGuard {
    path: PathBuf,
}

impl AskpassScriptGuard {
    fn create(provider: &str) -> Result<Self, String> {
        let username = if provider == PROJECT_SOURCE_GITLAB {
            "oauth2"
        } else {
            "x-access-token"
        };
        let script = format!(
            "#!/bin/sh\ncase \"$1\" in\n  *sername*|*SERNAME*)\n    printf '%s\\n' '{username}'\n    ;;\n  *)\n    printf '%s\\n' \"${ASKPASS_TOKEN_ENV}\"\n    ;;\nesac\n"
        );
        let temp_dir = std::env::temp_dir();
        for _ in 0..8 {
            let mut bytes = [0u8; 8];
            rand::thread_rng().fill_bytes(&mut bytes);
            let name = format!("ad-askpass-{}.sh", hex_encode(&bytes));
            let path = temp_dir.join(name);

            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                opts.mode(0o700);
            }
            match opts.open(&path) {
                Ok(mut file) => {
                    if let Err(err) = file.write_all(script.as_bytes()) {
                        let _ = fs::remove_file(&path);
                        return Err(format!("Không thể ghi askpass script: {err}"));
                    }
                    return Ok(Self { path });
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(format!("Không thể tạo askpass script: {err}")),
            }
        }
        Err("Không thể tạo tên askpass script duy nhất".to_string())
    }
}

impl Drop for AskpassScriptGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub type CloneCompleteCallback =
    Arc<dyn Fn(&ProjectCloneJob) -> Result<Project, String> + Send + Sync>;
pub type CloneChangeCallback = Arc<dyn Fn(Vec<ProjectCloneJob>) + Send + Sync>;

/// Configuration for [`ProjectCloneManager`].
pub struct CloneManagerConfig {
    pub fs: Arc<ProjectFsService>,
    pub runner: Option<Arc<dyn GitCloneRunner>>,
    pub timeout: Option<Duration>,
    pub on_complete: Option<CloneCompleteCallback>,
    pub on_change: Option<CloneChangeCallback>,
}

/// Manages asynchronous background Git clone jobs with ephemeral PAT askpass support.
pub struct ProjectCloneManager {
    fs: Arc<ProjectFsService>,
    runner: Arc<dyn GitCloneRunner>,
    timeout: Duration,
    on_complete: Option<CloneCompleteCallback>,
    on_change: Option<CloneChangeCallback>,
    cancel: Arc<AtomicBool>,
    jobs: Arc<Mutex<HashMap<String, ProjectCloneJob>>>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    closed: AtomicBool,
}

impl ProjectCloneManager {
    /// Creates a new clone manager with default runner and timeout when omitted.
    pub fn new(cfg: CloneManagerConfig) -> Self {
        Self {
            fs: cfg.fs,
            runner: cfg
                .runner
                .unwrap_or_else(|| Arc::new(DefaultGitCloneRunner)),
            timeout: cfg.timeout.unwrap_or(DEFAULT_CLONE_TIMEOUT),
            on_complete: cfg.on_complete,
            on_change: cfg.on_change,
            cancel: Arc::new(AtomicBool::new(false)),
            jobs: Arc::new(Mutex::new(HashMap::new())),
            workers: Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
        }
    }

    /// Validates `req`, registers a `Cloning` job, and executes the clone in a background thread.
    pub fn start_clone(&self, req: CloneStartRequest) -> Result<ProjectCloneJob, ProjectFsError> {
        let parsed = parse_and_validate_clone_url(&req.url)?;
        let raw_folder = req
            .folder_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(parsed.default_folder_name.as_str());
        let folder_name = validate_project_name(raw_folder)?;

        let home_resolved = self.fs.resolved_home()?;
        let resolved_parent = self.fs.resolve_safe_dir(&req.parent_dir, true)?;
        if is_sensitive_subdir_with_home(&home_resolved, &resolved_parent) {
            return Err(ProjectFsError::SensitivePath);
        }

        let target_path = resolved_parent.join(&folder_name);
        if !target_path.starts_with(&home_resolved) {
            return Err(ProjectFsError::OutsideHome);
        }
        if is_sensitive_path_with_home(&home_resolved, &target_path) {
            return Err(ProjectFsError::SensitivePath);
        }

        if let Some(roots) = req.allowed_roots.as_deref()
            && (!is_path_within_allowed_roots(&resolved_parent, roots)
                || !is_path_within_allowed_roots(&target_path, roots))
        {
            return Err(ProjectFsError::OutsideHome);
        }

        match fs::symlink_metadata(&target_path) {
            Ok(_) => return Err(ProjectFsError::AlreadyExists),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(ProjectFsError::Io(err)),
        }

        let now_ms = now_epoch_ms();
        let target_str = target_path.to_string_lossy().into_owned();
        let job = ProjectCloneJob {
            id: next_clone_job_id(),
            provider: parsed.provider.clone(),
            git_account_id: req
                .git_account_id
                .as_deref()
                .map(str::trim)
                .unwrap_or_default()
                .to_string(),
            remote_url: parsed.normalized_url.clone(),
            remote_full_name: parsed.remote_full_name.clone(),
            target_path: target_str.clone(),
            status: ProjectCloneStatus::Cloning,
            error: String::new(),
            project: None,
            started_at_ms: now_ms,
            finished_at_ms: None,
        };

        {
            if self.closed.load(Ordering::SeqCst) {
                return Err(ProjectFsError::ClonerClosed);
            }
            let mut guard = self.jobs.lock().unwrap_or_else(|p| p.into_inner());
            prune_jobs_locked(&mut guard, now_ms);
            if guard.values().any(|existing| {
                existing.status == ProjectCloneStatus::Cloning && existing.target_path == target_str
            }) {
                return Err(ProjectFsError::CloneInProgress);
            }
            guard.insert(job.id.clone(), job.clone());
        }

        self.emit_change();

        let jobs = Arc::clone(&self.jobs);
        let runner = Arc::clone(&self.runner);
        let cancel = Arc::clone(&self.cancel);
        let timeout = self.timeout;
        let on_complete = self.on_complete.clone();
        let on_change = self.on_change.clone();
        let job_for_thread = job.clone();
        let token = req.token.filter(|t| !t.trim().is_empty());

        let handle = thread::spawn(move || {
            run_clone_worker(
                job_for_thread,
                parsed.normalized_url,
                resolved_parent,
                target_path,
                token,
                runner,
                cancel,
                timeout,
                jobs,
                on_complete,
                on_change,
            );
        });

        let mut workers = self.workers.lock().unwrap_or_else(|p| p.into_inner());
        workers.retain(|h| !h.is_finished());
        workers.push(handle);

        Ok(job)
    }

    /// Returns all active and recently finished clone jobs (`started_at_ms DESC`, `id ASC`).
    pub fn list_jobs(&self) -> Vec<ProjectCloneJob> {
        let now_ms = now_epoch_ms();
        let mut guard = self.jobs.lock().unwrap_or_else(|p| p.into_inner());
        prune_jobs_locked(&mut guard, now_ms);
        sorted_jobs_from_map(&guard)
    }

    /// Cancels in-flight clones and joins all background worker threads.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.cancel.store(true, Ordering::SeqCst);
        let handles: Vec<JoinHandle<()>> = {
            let mut workers = self.workers.lock().unwrap_or_else(|p| p.into_inner());
            std::mem::take(&mut *workers)
        };
        for handle in handles {
            let _ = handle.join();
        }
    }

    fn emit_change(&self) {
        if let Some(cb) = &self.on_change {
            cb(self.list_jobs());
        }
    }
}

impl Drop for ProjectCloneManager {
    fn drop(&mut self) {
        self.close();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_clone_worker(
    job: ProjectCloneJob,
    clone_url: String,
    resolved_parent: PathBuf,
    target_path: PathBuf,
    token: Option<String>,
    runner: Arc<dyn GitCloneRunner>,
    cancel: Arc<AtomicBool>,
    timeout: Duration,
    jobs: Arc<Mutex<HashMap<String, ProjectCloneJob>>>,
    on_complete: Option<CloneCompleteCallback>,
    on_change: Option<CloneChangeCallback>,
) {
    let secret = token.as_deref().unwrap_or("");
    let sanitize = |msg: String| redact_secret(&msg, secret);

    let mut extra_env = vec![("GIT_TERMINAL_PROMPT".to_string(), "0".to_string())];
    let _askpass_guard = if let Some(ref tok) = token {
        match AskpassScriptGuard::create(&job.provider) {
            Ok(guard) => {
                extra_env.push((
                    "GIT_ASKPASS".to_string(),
                    guard.path.to_string_lossy().into_owned(),
                ));
                extra_env.push((ASKPASS_TOKEN_ENV.to_string(), tok.clone()));
                Some(guard)
            }
            Err(err) => {
                finish_job_failed(&jobs, &job.id, sanitize(err), on_change.as_ref());
                return;
            }
        }
    } else {
        None
    };

    if let Err(err) = fs::create_dir_all(&resolved_parent) {
        finish_job_failed(
            &jobs,
            &job.id,
            sanitize(format!("Không thể tạo thư mục cha: {err}")),
            on_change.as_ref(),
        );
        return;
    }

    if fs::symlink_metadata(&target_path).is_ok() {
        finish_job_failed(
            &jobs,
            &job.id,
            ProjectFsError::AlreadyExists.to_string(),
            on_change.as_ref(),
        );
        return;
    }

    if let Err(err) = runner.clone_repo(&clone_url, &target_path, &extra_env, &cancel, timeout) {
        let _ = fs::remove_dir_all(&target_path);
        finish_job_failed(&jobs, &job.id, sanitize(err), on_change.as_ref());
        return;
    }

    drop(_askpass_guard);

    let registered_project = if let Some(cb) = on_complete {
        match cb(&job) {
            Ok(proj) => Some(proj),
            Err(err) => {
                finish_job_failed(&jobs, &job.id, sanitize(err), on_change.as_ref());
                return;
            }
        }
    } else {
        None
    };

    let finished_ms = now_epoch_ms();
    let snapshot = {
        let mut guard = jobs.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = guard.get_mut(&job.id) {
            entry.status = ProjectCloneStatus::Done;
            entry.error.clear();
            entry.project = registered_project;
            entry.finished_at_ms = Some(finished_ms);
        }
        sorted_jobs_from_map(&guard)
    };
    if let Some(cb) = on_change {
        cb(snapshot);
    }
}

fn finish_job_failed(
    jobs: &Mutex<HashMap<String, ProjectCloneJob>>,
    job_id: &str,
    err_msg: String,
    on_change: Option<&CloneChangeCallback>,
) {
    let finished_ms = now_epoch_ms();
    let snapshot = {
        let mut guard = jobs.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = guard.get_mut(job_id) {
            entry.status = ProjectCloneStatus::Failed;
            entry.error = err_msg;
            entry.finished_at_ms = Some(finished_ms);
        }
        sorted_jobs_from_map(&guard)
    };
    if let Some(cb) = on_change {
        cb(snapshot);
    }
}

fn prune_jobs_locked(jobs: &mut HashMap<String, ProjectCloneJob>, now_ms: i64) {
    jobs.retain(|_, job| {
        if job.status == ProjectCloneStatus::Cloning {
            return true;
        }
        let Some(finished_ms) = job.finished_at_ms else {
            return true;
        };
        now_ms.saturating_sub(finished_ms) <= JOB_RETENTION_TTL_MS
    });
}

fn sorted_jobs_from_map(jobs: &HashMap<String, ProjectCloneJob>) -> Vec<ProjectCloneJob> {
    let mut out: Vec<ProjectCloneJob> = jobs.values().cloned().collect();
    out.sort_by(|a, b| {
        b.started_at_ms
            .cmp(&a.started_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

fn is_path_within_allowed_roots(candidate: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| {
        let raw = root.as_os_str();
        if raw.is_empty() || raw.as_encoded_bytes().contains(&0) {
            return false;
        }
        fs::canonicalize(root)
            .map(|canon| candidate.starts_with(&canon))
            .unwrap_or(false)
    })
}

fn next_clone_job_id() -> String {
    let mut bytes = [0u8; 6];
    rand::thread_rng().fill_bytes(&mut bytes);
    let seq = CLONE_JOB_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("clone-{}-{seq}", hex_encode(&bytes))
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn make_temp_home(tag: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "agent-desk-projectfs-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validate_project_name_rules() {
        assert_eq!(
            validate_project_name("  my-app_2.0  ").unwrap(),
            "my-app_2.0"
        );
        assert_eq!(validate_project_name("du-an").unwrap(), "du-an");
        for bad in [
            "", "   ", ".", "..", ".hidden", "-flag", "a/b", "a\\b", "a:b", "a\0b", "a\nb",
        ] {
            assert!(
                validate_project_name(bad).is_err(),
                "expected invalid name for {bad:?}"
            );
        }
        let too_long = "a".repeat(101);
        assert!(validate_project_name(&too_long).is_err());
    }

    #[test]
    fn home_jail_sensitive_paths_and_symlink_escapes() {
        let home = make_temp_home("jail");
        let outside = make_temp_home("outside");
        let ws = home.join("Documents/projects");
        let app = ws.join("alpha");
        let ssh = home.join(".ssh");
        let ad = home.join(".agent-desk");
        let am = home.join(".agent-manager");
        let keychains = home.join("Library/Keychains");
        for d in [&app, &ssh, &ad, &am, &keychains] {
            fs::create_dir_all(d).unwrap();
        }
        let file = app.join("README.md");
        fs::write(&file, "hi").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, ws.join("escape")).unwrap();
            std::os::unix::fs::symlink(outside.join("missing-leaf"), ws.join("dangling-escape"))
                .unwrap();
        }

        let svc = ProjectFsService::new(home.clone());
        let resolved_home = svc.resolved_home().unwrap();
        assert!(svc.validate_workspace_dir("~").unwrap() == resolved_home);
        assert!(matches!(
            svc.validate_import_dir("~"),
            Err(ProjectFsError::SensitivePath)
        ));
        for sens in [&ssh, &ad, &am, &keychains] {
            assert!(
                matches!(
                    svc.validate_import_dir(&sens.to_string_lossy()),
                    Err(ProjectFsError::SensitivePath)
                ),
                "expected sensitive path rejected: {}",
                sens.display()
            );
            assert!(svc.is_sensitive_subdir(sens));
        }
        assert!(matches!(
            svc.resolve_safe_dir(&outside.to_string_lossy(), true),
            Err(ProjectFsError::OutsideHome)
        ));
        assert!(matches!(
            svc.resolve_safe_dir(&file.to_string_lossy(), false),
            Err(ProjectFsError::NotDirectory)
        ));
        #[cfg(unix)]
        {
            assert!(matches!(
                svc.resolve_safe_dir(&ws.join("escape").to_string_lossy(), false),
                Err(ProjectFsError::OutsideHome)
            ));
            assert!(matches!(
                svc.resolve_safe_dir(&ws.join("dangling-escape/new").to_string_lossy(), true),
                Err(ProjectFsError::OutsideHome)
            ));
        }

        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn list_dirs_marks_git_imported_and_skips_hidden_and_sensitive() {
        let home = make_temp_home("list");
        let ws = home.join("ws");
        let alpha = ws.join("alpha");
        let beta = ws.join("Beta");
        let hidden = ws.join(".secret");
        fs::create_dir_all(alpha.join(".git")).unwrap();
        fs::create_dir_all(&beta).unwrap();
        fs::create_dir_all(&hidden).unwrap();
        fs::create_dir_all(home.join(".ssh")).unwrap();

        let svc = ProjectFsService::new(home.clone());
        let mut registered = HashSet::new();
        registered.insert(alpha.to_string_lossy().into_owned());

        let listing = svc.list_dirs(&ws.to_string_lossy(), &registered).unwrap();
        assert_eq!(listing.entries.len(), 2);
        assert_eq!(listing.entries[0].name, "alpha");
        assert!(listing.entries[0].is_git_repo);
        assert!(listing.entries[0].imported);
        assert_eq!(listing.entries[1].name, "Beta");
        assert!(!listing.entries[1].is_git_repo);
        assert!(!listing.entries[1].imported);
        assert!(!listing.parent.is_empty());

        let root_listing = svc.list_dirs("~", &registered).unwrap();
        assert!(root_listing.parent.is_empty());
        assert_eq!(root_listing.entries.len(), 1);
        assert_eq!(root_listing.entries[0].name, "ws");

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn create_local_project_creates_and_inits_git_and_rejects_existing() {
        let home = make_temp_home("create");
        let parent = home.join("projects");
        let svc = ProjectFsService::new(home.clone());

        let created = svc
            .create_local_project(&parent.to_string_lossy(), "demo-app", true)
            .unwrap();
        assert!(created.is_dir());
        assert!(created.join(".git").exists());

        assert!(matches!(
            svc.create_local_project(&parent.to_string_lossy(), "demo-app", false),
            Err(ProjectFsError::AlreadyExists)
        ));

        let plain = svc
            .create_local_project(&parent.to_string_lossy(), "plain-app", false)
            .unwrap();
        assert!(plain.is_dir());
        assert!(!plain.join(".git").exists());

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn parse_clone_url_and_redact_secret() {
        let gh = parse_and_validate_clone_url("https://github.com/acme/my-repo.git").unwrap();
        assert_eq!(gh.provider, PROJECT_SOURCE_GITHUB);
        assert_eq!(gh.remote_full_name, "acme/my-repo");
        assert_eq!(gh.default_folder_name, "my-repo");

        let gl = parse_and_validate_clone_url("https://gitlab.com/group/sub/service").unwrap();
        assert_eq!(gl.provider, PROJECT_SOURCE_GITLAB);
        assert_eq!(gl.remote_full_name, "group/sub/service");
        assert_eq!(gl.default_folder_name, "service");
        assert!(gl.normalized_url.ends_with(".git"));

        let ssh = parse_and_validate_clone_url("git@github.com:acme/tool.git").unwrap();
        assert_eq!(ssh.provider, PROJECT_SOURCE_GITHUB);
        assert_eq!(ssh.remote_full_name, "acme/tool");
        assert_eq!(ssh.default_folder_name, "tool");

        let ssh_url = parse_and_validate_clone_url("ssh://git@example.com/team/app.git").unwrap();
        assert_eq!(ssh_url.provider, PROJECT_SOURCE_GIT_CLONE);
        assert_eq!(ssh_url.remote_full_name, "team/app");

        for bad in [
            "",
            "file:///tmp/repo",
            "ext::sh -c id",
            "https://user:pass@github.com/acme/repo.git",
            "https://github.com/acme/repo.git?token=abc",
            "https://github.com/acme/repo.git#frag",
            "https://github.com/acme/../repo.git",
            "-u/upload-pack",
            "/local/path/repo",
            "https://github.com/acme/repo with spaces.git",
        ] {
            assert!(
                parse_and_validate_clone_url(bad).is_err(),
                "expected invalid url for {bad:?}"
            );
        }

        let secret = "ghp_abc+123=secret";
        let encoded = "ghp_abc%2B123%3Dsecret";
        let raw_msg = format!("fatal: auth failed for {secret} and {encoded}");
        let redacted = redact_secret(&raw_msg, secret);
        assert!(!redacted.contains(secret));
        assert!(!redacted.contains(encoded));
        assert!(redacted.contains("[REDACTED]"));
    }

    struct MockCloneRunner {
        fail_msg: Option<String>,
        delay: Duration,
        captured_env: Mutex<Vec<(String, String)>>,
        saw_askpass_file_mode: Mutex<Option<u32>>,
    }

    impl GitCloneRunner for MockCloneRunner {
        fn clone_repo(
            &self,
            _clone_url: &str,
            target_path: &Path,
            extra_env: &[(String, String)],
            cancel: &AtomicBool,
            _timeout: Duration,
        ) -> Result<(), String> {
            if !self.delay.is_zero() {
                thread::sleep(self.delay);
            }
            if cancel.load(Ordering::SeqCst) {
                return Err("cancelled".to_string());
            }
            *self.captured_env.lock().unwrap() = extra_env.to_vec();
            if let Some((_, script_path)) = extra_env.iter().find(|(k, _)| k == "GIT_ASKPASS") {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let mode = fs::metadata(script_path).unwrap().permissions().mode() & 0o777;
                    *self.saw_askpass_file_mode.lock().unwrap() = Some(mode);
                }
            }
            if let Some(msg) = &self.fail_msg {
                fs::create_dir_all(target_path).unwrap();
                return Err(msg.clone());
            }
            fs::create_dir_all(target_path.join(".git")).unwrap();
            Ok(())
        }
    }

    #[test]
    fn clone_manager_async_success_duplicate_guard_and_token_redaction() {
        let home = make_temp_home("cloner");
        let parent = home.join("ws");
        fs::create_dir_all(&parent).unwrap();
        let fs_svc = Arc::new(ProjectFsService::new(home.clone()));
        let runner = Arc::new(MockCloneRunner {
            fail_msg: None,
            delay: Duration::from_millis(80),
            captured_env: Mutex::new(Vec::new()),
            saw_askpass_file_mode: Mutex::new(None),
        });
        let registered = Arc::new(Mutex::new(Vec::<String>::new()));
        let reg_clone = Arc::clone(&registered);
        let mgr = ProjectCloneManager::new(CloneManagerConfig {
            fs: Arc::clone(&fs_svc),
            runner: Some(runner.clone()),
            timeout: Some(Duration::from_secs(5)),
            on_complete: Some(Arc::new(move |job| {
                reg_clone.lock().unwrap().push(job.target_path.clone());
                Ok(Project {
                    id: "proj-1".to_string(),
                    name: "demo".to_string(),
                    path: job.target_path.clone(),
                    source: job.provider.clone(),
                    remote_full_name: job.remote_full_name.clone(),
                    ..Project::default()
                })
            })),
            on_change: None,
        });

        let secret = "glpat_super_secret+99";
        let job = mgr
            .start_clone(CloneStartRequest {
                url: "https://gitlab.com/team/demo.git".to_string(),
                parent_dir: parent.to_string_lossy().into_owned(),
                folder_name: Some("demo".to_string()),
                token: Some(secret.to_string()),
                git_account_id: None,
                allowed_roots: None,
            })
            .unwrap();
        assert_eq!(job.status, ProjectCloneStatus::Cloning);

        let dup = mgr.start_clone(CloneStartRequest {
            url: "https://gitlab.com/team/demo.git".to_string(),
            parent_dir: parent.to_string_lossy().into_owned(),
            folder_name: Some("demo".to_string()),
            token: None,
            git_account_id: None,
            allowed_roots: None,
        });
        assert!(matches!(dup, Err(ProjectFsError::CloneInProgress)));

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let jobs = mgr.list_jobs();
            if jobs
                .first()
                .is_some_and(|j| j.status == ProjectCloneStatus::Done)
            {
                assert_eq!(registered.lock().unwrap().len(), 1);
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for clone job");
            thread::sleep(Duration::from_millis(15));
        }

        let captured = runner.captured_env.lock().unwrap().clone();
        let askpass = captured
            .iter()
            .find(|(k, _)| k == "GIT_ASKPASS")
            .map(|(_, v)| v.clone())
            .expect("GIT_ASKPASS env");
        assert!(
            !Path::new(&askpass).exists(),
            "askpass script must be deleted"
        );
        #[cfg(unix)]
        assert_eq!(*runner.saw_askpass_file_mode.lock().unwrap(), Some(0o700));
        mgr.close();

        // Failure redacts PAT and cleans partial target directory.
        let fail_runner = Arc::new(MockCloneRunner {
            fail_msg: Some(format!("fatal: denied for {secret}")),
            delay: Duration::ZERO,
            captured_env: Mutex::new(Vec::new()),
            saw_askpass_file_mode: Mutex::new(None),
        });
        let fail_mgr = ProjectCloneManager::new(CloneManagerConfig {
            fs: fs_svc,
            runner: Some(fail_runner),
            timeout: Some(Duration::from_secs(5)),
            on_complete: None,
            on_change: None,
        });
        let failed_job = fail_mgr
            .start_clone(CloneStartRequest {
                url: "https://github.com/acme/fail-repo.git".to_string(),
                parent_dir: parent.to_string_lossy().into_owned(),
                folder_name: None,
                token: Some(secret.to_string()),
                git_account_id: None,
                allowed_roots: None,
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let jobs = fail_mgr.list_jobs();
            if let Some(j) = jobs.iter().find(|j| j.id == failed_job.id)
                && j.status == ProjectCloneStatus::Failed
            {
                assert!(!j.error.contains(secret), "secret leaked: {}", j.error);
                assert!(j.error.contains("[REDACTED]"));
                assert!(!Path::new(&j.target_path).exists());
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for failed job"
            );
            thread::sleep(Duration::from_millis(15));
        }
        fail_mgr.close();

        let _ = fs::remove_dir_all(&home);
    }
}
