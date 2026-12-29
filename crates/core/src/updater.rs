use std::cmp::Ordering;
use std::ffi::OsStr;
use std::fmt::{self, Write as _};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

/// Key under the `setting` bucket in `state.db` for persisted app updater preferences.
pub const UPDATE_SETTINGS_KEY: &str = "app_update_settings_v1";

/// Maximum accepted size for a downloaded `latest.json` release manifest (256 KiB).
pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;

/// Maximum accepted size for a downloaded `.zip` update archive (512 MiB).
pub const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum UTF-8 byte length retained for release notes displayed in the UI (8 KiB).
pub const MAX_NOTES_BYTES: usize = 8 * 1024;

const MANIFEST_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
const SHA256_CHUNK_BYTES: usize = 64 * 1024;
const REQUIRED_ARCH: &str = "arm64";
const REQUIRED_SCHEMA: u32 = 1;
const DITTO_PATH: &str = "/usr/bin/ditto";
const OPEN_PATH: &str = "/usr/bin/open";
const PLIST_BUDDY_PATH: &str = "/usr/libexec/PlistBuddy";
const CODESIGN_PATH: &str = "/usr/bin/codesign";
const EXPECTED_BUNDLE_ID: &str = "com.agentdesk.desktop";

static PROBE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// User preferences controlling GitHub Releases update checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSettings {
    #[serde(default)]
    pub repo: String,
    #[serde(default = "default_auto_check")]
    pub auto_check: bool,
    #[serde(default)]
    pub dismissed_version: Option<String>,
}

fn default_auto_check() -> bool {
    true
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            repo: String::new(),
            auto_check: true,
            dismissed_version: None,
        }
    }
}

impl UpdateSettings {
    /// Trims string fields and turns blank `dismissed_version` values into `None`.
    pub fn normalize(&mut self) {
        self.repo = self.repo.trim().to_string();
        self.dismissed_version = self
            .dismissed_version
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string);
    }
}

/// Semantic version (`major.minor.patch[-prerelease]`) with SemVer 2.0.0 ordering.
#[derive(Debug, Clone)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Option<String>,
}

impl SemVer {
    /// Parses a version string (`"0.2.0"`, `"v0.2.0"`, `"0.2.0-rc.1"`) strictly.
    pub fn parse(raw: &str) -> Result<Self, UpdateError> {
        let trimmed = raw.trim();
        let without_prefix = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);

        if without_prefix.is_empty() {
            return Err(UpdateError::InvalidManifest(
                "version string is empty".to_string(),
            ));
        }

        let (core, prerelease) = match without_prefix.split_once('-') {
            Some((core, pre)) => {
                validate_prerelease(pre)?;
                (core, Some(pre.to_string()))
            }
            None => (without_prefix, None),
        };

        let mut parts = core.split('.');
        let major = parse_numeric_component(parts.next(), raw)?;
        let minor = parse_numeric_component(parts.next(), raw)?;
        let patch = parse_numeric_component(parts.next(), raw)?;
        if parts.next().is_some() {
            return Err(UpdateError::InvalidManifest(format!(
                "invalid semver version '{raw}': expected major.minor.patch"
            )));
        }

        Ok(Self {
            major,
            minor,
            patch,
            prerelease,
        })
    }
}

fn parse_numeric_component(part: Option<&str>, raw: &str) -> Result<u64, UpdateError> {
    let seg = part.ok_or_else(|| {
        UpdateError::InvalidManifest(format!(
            "invalid semver version '{raw}': expected major.minor.patch"
        ))
    })?;
    if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
        return Err(UpdateError::InvalidManifest(format!(
            "invalid semver version '{raw}': non-numeric component '{seg}'"
        )));
    }
    seg.parse::<u64>().map_err(|err| {
        UpdateError::InvalidManifest(format!("invalid semver version '{raw}': {err}"))
    })
}

fn validate_prerelease(pre: &str) -> Result<(), UpdateError> {
    if pre.is_empty() {
        return Err(UpdateError::InvalidManifest(
            "invalid semver prerelease: cannot be empty".to_string(),
        ));
    }
    for ident in pre.split('.') {
        if ident.is_empty()
            || !ident
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(UpdateError::InvalidManifest(format!(
                "invalid semver prerelease identifier '{ident}'"
            )));
        }
    }
    Ok(())
}

fn compare_numeric_str(a: &str, b: &str) -> Ordering {
    let a_trimmed = a.trim_start_matches('0');
    let b_trimmed = b.trim_start_matches('0');
    a_trimmed
        .len()
        .cmp(&b_trimmed.len())
        .then_with(|| a_trimmed.cmp(b_trimmed))
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let a_parts: Vec<&str> = a.split('.').collect();
    let b_parts: Vec<&str> = b.split('.').collect();

    for (a_id, b_id) in a_parts.iter().zip(b_parts.iter()) {
        let a_num = a_id.bytes().all(|c| c.is_ascii_digit());
        let b_num = b_id.bytes().all(|c| c.is_ascii_digit());
        let ord = match (a_num, b_num) {
            (true, true) => compare_numeric_str(a_id, b_id),
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => a_id.cmp(b_id),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }

    a_parts.len().cmp(&b_parts.len())
}

impl PartialEq for SemVer {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for SemVer {}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| match (&self.prerelease, &other.prerelease) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => compare_prerelease(a, b),
            })
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.prerelease {
            Some(pre) => write!(f, "{}.{}.{}-{}", self.major, self.minor, self.patch, pre),
            None => write!(f, "{}.{}.{}", self.major, self.minor, self.patch),
        }
    }
}

/// Schema v1 release manifest (`latest.json`) produced by `scripts/package-macos.sh`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateManifest {
    pub schema: u32,
    pub version: String,
    pub tag: String,
    pub arch: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub notes: String,
    pub download_url: String,
    #[serde(default)]
    pub dmg_url: Option<String>,
    pub sha256: String,
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

/// Validated release metadata surfaced to UI and staging routines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateReleaseInfo {
    pub version: String,
    pub tag: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub notes: String,
    pub download_url: String,
    #[serde(default)]
    pub dmg_url: Option<String>,
    pub sha256: String,
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

impl From<UpdateManifest> for UpdateReleaseInfo {
    fn from(m: UpdateManifest) -> Self {
        Self {
            version: m.version,
            tag: m.tag,
            published_at: m.published_at,
            notes: m.notes,
            download_url: m.download_url,
            dmg_url: m.dmg_url,
            sha256: m.sha256,
            size_bytes: m.size_bytes,
        }
    }
}

/// Outcome of checking GitHub Releases for a newer version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckResult {
    UpToDate { current: String, latest: String },
    UpdateAvailable(UpdateReleaseInfo),
    Unconfigured,
}

/// Reason self-update is unavailable in the current runtime environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManualOnlyReason {
    NotRunningFromAppBundle,
    BundleDirectoryNotWritable { dir: PathBuf },
}

/// Whether the running binary can replace its own `.app` bundle or must fall back to DMG download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallCapability {
    SelfUpdate { app_bundle_path: PathBuf },
    ManualDownloadOnly { reason: ManualOnlyReason },
}

/// Verified and extracted `.app` bundle ready to swap into `target_app_path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedUpdate {
    pub version: String,
    pub staged_app_path: PathBuf,
    pub target_app_path: PathBuf,
    pub staging_root: PathBuf,
}

/// Errors returned by the updater engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    InvalidRepo(String),
    Network(String),
    InvalidManifest(String),
    ChecksumMismatch { expected: String, actual: String },
    ExtractionFailed(String),
    InvalidBundle(String),
    NotSelfUpdatable(String),
    Io(String),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRepo(msg) => write!(f, "invalid update repository: {msg}"),
            Self::Network(msg) => write!(f, "update network error: {msg}"),
            Self::InvalidManifest(msg) => write!(f, "invalid update manifest: {msg}"),
            Self::ChecksumMismatch { expected, actual } => {
                write!(
                    f,
                    "update checksum mismatch: expected {expected}, got {actual}"
                )
            }
            Self::ExtractionFailed(msg) => write!(f, "update extraction failed: {msg}"),
            Self::InvalidBundle(msg) => write!(f, "invalid app bundle: {msg}"),
            Self::NotSelfUpdatable(msg) => write!(f, "cannot self-update: {msg}"),
            Self::Io(msg) => write!(f, "update I/O error: {msg}"),
        }
    }
}

impl std::error::Error for UpdateError {}

impl From<std::io::Error> for UpdateError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// HTTP transport abstraction implemented by `crates/server::update_bridge`.
pub trait UpdateHttpTransport: Send + Sync {
    fn fetch_text(
        &self,
        url: &str,
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<String, UpdateError>;

    fn download_to_file(
        &self,
        url: &str,
        dest: &Path,
        timeout: Duration,
        max_bytes: u64,
        on_progress: &dyn Fn(u64, Option<u64>),
    ) -> Result<u64, UpdateError>;
}

/// Fallback transport that always reports network unavailability.
pub struct UnavailableUpdateTransport;

impl UpdateHttpTransport for UnavailableUpdateTransport {
    fn fetch_text(
        &self,
        _url: &str,
        _timeout: Duration,
        _max_bytes: usize,
    ) -> Result<String, UpdateError> {
        Err(UpdateError::Network(
            "update HTTP transport is unavailable".to_string(),
        ))
    }

    fn download_to_file(
        &self,
        _url: &str,
        _dest: &Path,
        _timeout: Duration,
        _max_bytes: u64,
        _on_progress: &dyn Fn(u64, Option<u64>),
    ) -> Result<u64, UpdateError> {
        Err(UpdateError::Network(
            "update HTTP transport is unavailable".to_string(),
        ))
    }
}

/// Progress updates emitted while downloading and verifying an update archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StagingProgress {
    Downloading {
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Verifying,
}

/// Validates a GitHub `<owner>/<repo>` slug against path traversal and injection characters.
pub fn validate_repo_slug(raw: &str) -> Result<String, UpdateError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(UpdateError::InvalidRepo(
            "repository slug cannot be empty".to_string(),
        ));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(UpdateError::InvalidRepo(format!(
            "repository slug '{trimmed}' contains whitespace or control characters"
        )));
    }

    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() != 2 {
        return Err(UpdateError::InvalidRepo(format!(
            "expected 'owner/repo', got '{trimmed}'"
        )));
    }

    for seg in &parts {
        if seg.is_empty() || *seg == "." || *seg == ".." {
            return Err(UpdateError::InvalidRepo(format!(
                "invalid repository segment '{seg}'"
            )));
        }
        if !seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(UpdateError::InvalidRepo(format!(
                "repository segment '{seg}' contains unsupported characters"
            )));
        }
    }

    Ok(trimmed.to_string())
}

/// Builds the static GitHub Releases redirect URL for `latest.json`.
pub fn build_latest_manifest_url(repo: &str) -> Result<String, UpdateError> {
    let slug = validate_repo_slug(repo)?;
    Ok(format!(
        "https://github.com/{slug}/releases/latest/download/latest.json"
    ))
}

/// Validates a release artifact URL, enforcing HTTPS (with optional loopback HTTP for tests).
pub fn validate_release_url(raw: &str, allow_loopback_http: bool) -> Result<String, UpdateError> {
    if raw.is_empty() || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(UpdateError::InvalidManifest(
            "release URL is empty or contains whitespace/control characters".to_string(),
        ));
    }

    let parsed = Url::parse(raw).map_err(|err| {
        UpdateError::InvalidManifest(format!("invalid release URL '{raw}': {err}"))
    })?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(UpdateError::InvalidManifest(
            "release URL must not contain embedded credentials".to_string(),
        ));
    }

    let host = parsed.host_str().ok_or_else(|| {
        UpdateError::InvalidManifest(format!("release URL '{raw}' is missing a host"))
    })?;

    match parsed.scheme() {
        "https" => {}
        "http" if allow_loopback_http && matches!(host, "127.0.0.1" | "localhost") => {}
        scheme => {
            return Err(UpdateError::InvalidManifest(format!(
                "disallowed URL scheme '{scheme}' for '{raw}'"
            )));
        }
    }

    Ok(parsed.to_string())
}

/// Parses and validates a schema v1 `latest.json` payload.
pub fn parse_and_validate_manifest(
    raw_json: &str,
    allow_loopback_http: bool,
) -> Result<UpdateManifest, UpdateError> {
    if raw_json.len() > MAX_MANIFEST_BYTES {
        return Err(UpdateError::InvalidManifest(format!(
            "manifest exceeds {MAX_MANIFEST_BYTES} bytes"
        )));
    }

    let mut manifest: UpdateManifest = serde_json::from_str(raw_json.trim()).map_err(|err| {
        UpdateError::InvalidManifest(format!("failed to parse manifest JSON: {err}"))
    })?;

    if manifest.schema != REQUIRED_SCHEMA {
        return Err(UpdateError::InvalidManifest(format!(
            "unsupported manifest schema {}; expected {REQUIRED_SCHEMA}",
            manifest.schema
        )));
    }

    if manifest.arch != REQUIRED_ARCH {
        return Err(UpdateError::InvalidManifest(format!(
            "unsupported architecture '{}'; expected '{REQUIRED_ARCH}'",
            manifest.arch
        )));
    }

    let parsed_version = SemVer::parse(&manifest.version)?;
    manifest.version = parsed_version.to_string();

    let tag = manifest.tag.trim();
    if tag.is_empty() || tag.chars().any(char::is_control) {
        return Err(UpdateError::InvalidManifest(
            "manifest tag is empty or contains control characters".to_string(),
        ));
    }
    manifest.tag = tag.to_string();

    manifest.download_url = validate_release_url(&manifest.download_url, allow_loopback_http)?;
    manifest.dmg_url = match manifest.dmg_url.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(url) => Some(validate_release_url(url, allow_loopback_http)?),
    };

    manifest.sha256 = normalize_and_validate_sha256(&manifest.sha256)?;

    if let Some(size) = manifest.size_bytes
        && (size == 0 || size > MAX_ARCHIVE_BYTES)
    {
        return Err(UpdateError::InvalidManifest(format!(
            "manifest sizeBytes {size} out of valid range 1..={MAX_ARCHIVE_BYTES}"
        )));
    }

    manifest.notes = truncate_utf8_bytes(&manifest.notes, MAX_NOTES_BYTES);
    manifest.published_at = manifest
        .published_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    Ok(manifest)
}

/// Checks GitHub Releases for a newer version than `current_version`.
pub fn check_for_update(
    current_version: &str,
    repo: Option<&str>,
    transport: &dyn UpdateHttpTransport,
) -> Result<UpdateCheckResult, UpdateError> {
    let Some(raw_repo) = repo.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(UpdateCheckResult::Unconfigured);
    };

    let current = SemVer::parse(current_version)?;
    let url = build_latest_manifest_url(raw_repo)?;
    let raw_json = transport.fetch_text(&url, MANIFEST_TIMEOUT, MAX_MANIFEST_BYTES)?;
    let manifest = parse_and_validate_manifest(&raw_json, false)?;
    let latest = SemVer::parse(&manifest.version)?;

    if latest > current {
        Ok(UpdateCheckResult::UpdateAvailable(UpdateReleaseInfo::from(
            manifest,
        )))
    } else {
        Ok(UpdateCheckResult::UpToDate {
            current: current_version.trim().to_string(),
            latest: manifest.version,
        })
    }
}

/// Inspects `current_exe` to determine whether in-place `.app` replacement is safe and writable.
pub fn detect_install_capability(current_exe: &Path) -> InstallCapability {
    let exe = fs::canonicalize(current_exe).unwrap_or_else(|_| current_exe.to_path_buf());

    let Some(macos_dir) = exe.parent() else {
        return InstallCapability::ManualDownloadOnly {
            reason: ManualOnlyReason::NotRunningFromAppBundle,
        };
    };
    if macos_dir.file_name() != Some(OsStr::new("MacOS")) {
        return InstallCapability::ManualDownloadOnly {
            reason: ManualOnlyReason::NotRunningFromAppBundle,
        };
    }

    let Some(contents_dir) = macos_dir.parent() else {
        return InstallCapability::ManualDownloadOnly {
            reason: ManualOnlyReason::NotRunningFromAppBundle,
        };
    };
    if contents_dir.file_name() != Some(OsStr::new("Contents")) {
        return InstallCapability::ManualDownloadOnly {
            reason: ManualOnlyReason::NotRunningFromAppBundle,
        };
    }

    let Some(app_bundle_path) = contents_dir.parent() else {
        return InstallCapability::ManualDownloadOnly {
            reason: ManualOnlyReason::NotRunningFromAppBundle,
        };
    };
    if !is_app_bundle_path(app_bundle_path) {
        return InstallCapability::ManualDownloadOnly {
            reason: ManualOnlyReason::NotRunningFromAppBundle,
        };
    }

    let Some(parent_dir) = app_bundle_path.parent() else {
        return InstallCapability::ManualDownloadOnly {
            reason: ManualOnlyReason::NotRunningFromAppBundle,
        };
    };
    if parent_dir.as_os_str().is_empty() {
        return InstallCapability::ManualDownloadOnly {
            reason: ManualOnlyReason::NotRunningFromAppBundle,
        };
    }

    if is_dir_writable_via_probe(parent_dir) {
        InstallCapability::SelfUpdate {
            app_bundle_path: app_bundle_path.to_path_buf(),
        }
    } else {
        InstallCapability::ManualDownloadOnly {
            reason: ManualOnlyReason::BundleDirectoryNotWritable {
                dir: parent_dir.to_path_buf(),
            },
        }
    }
}

/// Computes the streaming SHA-256 hex digest of `path` and verifies it matches `expected_hex`.
pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<String, UpdateError> {
    let expected = normalize_and_validate_sha256(expected_hex)?;
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; SHA256_CHUNK_BYTES];

    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }

    let digest = hasher.finalize();
    let mut actual = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut actual, "{byte:02x}");
    }

    if actual != expected {
        return Err(UpdateError::ChecksumMismatch { expected, actual });
    }

    Ok(actual)
}

/// Best-effort removal of stale `staging-*` directories under `updates_root`.
pub fn cleanup_stale_staging_dirs(updates_root: &Path) {
    let Ok(entries) = fs::read_dir(updates_root) else {
        return;
    };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("staging-") {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() && !file_type.is_symlink() {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Downloads, SHA-256 verifies, extracts, and validates a release `.zip` into a staging directory.
pub fn prepare_staged_update(
    release: &UpdateReleaseInfo,
    target_app_path: &Path,
    updates_root: &Path,
    transport: &dyn UpdateHttpTransport,
    on_progress: &dyn Fn(StagingProgress),
) -> Result<StagedUpdate, UpdateError> {
    if !is_app_bundle_path(target_app_path)
        || target_app_path
            .parent()
            .is_none_or(|p| p.as_os_str().is_empty())
    {
        return Err(UpdateError::NotSelfUpdatable(format!(
            "target path '{}' is not a valid .app bundle path",
            target_app_path.display()
        )));
    }

    let download_url = validate_release_url(&release.download_url, false)?;
    let expected_sha = normalize_and_validate_sha256(&release.sha256)?;
    let parsed_version = SemVer::parse(&release.version)?;

    cleanup_stale_staging_dirs(updates_root);

    let staging_root =
        updates_root.join(format!("staging-{parsed_version}-{}", std::process::id()));
    if staging_root.exists() {
        fs::remove_dir_all(&staging_root)?;
    }
    fs::create_dir_all(&staging_root)?;

    let result = stage_into_dir(
        &parsed_version,
        &download_url,
        &expected_sha,
        release.size_bytes,
        target_app_path,
        &staging_root,
        transport,
        on_progress,
    );

    if result.is_err() {
        let _ = fs::remove_dir_all(&staging_root);
    }

    result
}

#[allow(clippy::too_many_arguments)]
fn stage_into_dir(
    parsed_version: &SemVer,
    download_url: &str,
    expected_sha: &str,
    expected_size: Option<u64>,
    target_app_path: &Path,
    staging_root: &Path,
    transport: &dyn UpdateHttpTransport,
    on_progress: &dyn Fn(StagingProgress),
) -> Result<StagedUpdate, UpdateError> {
    let zip_path = staging_root.join("update.zip");
    let downloaded = transport.download_to_file(
        download_url,
        &zip_path,
        DOWNLOAD_TIMEOUT,
        MAX_ARCHIVE_BYTES,
        &|downloaded_bytes, total_bytes| {
            on_progress(StagingProgress::Downloading {
                downloaded_bytes,
                total_bytes: total_bytes.or(expected_size),
            });
        },
    )?;

    if downloaded > MAX_ARCHIVE_BYTES {
        return Err(UpdateError::Network(format!(
            "downloaded archive exceeds {MAX_ARCHIVE_BYTES} bytes"
        )));
    }
    let file_len = fs::metadata(&zip_path)?.len();
    if file_len > MAX_ARCHIVE_BYTES {
        return Err(UpdateError::Network(format!(
            "downloaded archive on disk exceeds {MAX_ARCHIVE_BYTES} bytes"
        )));
    }

    on_progress(StagingProgress::Verifying);
    if let Err(err) = verify_file_sha256(&zip_path, expected_sha) {
        let _ = fs::remove_file(&zip_path);
        return Err(err);
    }

    let extracted_dir = staging_root.join("extracted");
    fs::create_dir_all(&extracted_dir)?;

    let output = Command::new(DITTO_PATH)
        .args(["-x", "-k"])
        .arg(&zip_path)
        .arg(&extracted_dir)
        .output()
        .map_err(|err| UpdateError::ExtractionFailed(format!("failed to invoke ditto: {err}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("exit status {}", output.status)
        } else {
            stderr
        };
        return Err(UpdateError::ExtractionFailed(detail));
    }

    let _ = fs::remove_file(&zip_path);

    let staged_app_path = validate_extracted_bundle(&extracted_dir)?;

    Ok(StagedUpdate {
        version: parsed_version.to_string(),
        staged_app_path,
        target_app_path: target_app_path.to_path_buf(),
        staging_root: staging_root.to_path_buf(),
    })
}

fn validate_extracted_bundle(extracted_dir: &Path) -> Result<PathBuf, UpdateError> {
    let mut bundles = Vec::new();
    for entry in fs::read_dir(extracted_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str == "__MACOSX" || name_str == ".DS_Store" {
            continue;
        }
        if name_str.ends_with(".app") && name_str != ".app" {
            let ft = entry.file_type()?;
            if ft.is_symlink() || !ft.is_dir() {
                return Err(UpdateError::InvalidBundle(format!(
                    "bundle entry '{name_str}' is not a regular directory"
                )));
            }
            bundles.push(entry.path());
        }
    }

    if bundles.is_empty() {
        return Err(UpdateError::InvalidBundle(
            "archive contains no .app bundle".to_string(),
        ));
    }
    if bundles.len() > 1 {
        return Err(UpdateError::InvalidBundle(format!(
            "archive contains {} .app bundles; expected exactly 1",
            bundles.len()
        )));
    }

    let staged_app = bundles.swap_remove(0);
    let canonical_extracted = fs::canonicalize(extracted_dir)?;
    let canonical_app = fs::canonicalize(&staged_app)?;
    if !canonical_app.starts_with(&canonical_extracted) {
        return Err(UpdateError::InvalidBundle(
            "staged .app bundle escapes extraction directory".to_string(),
        ));
    }

    let contents_dir = staged_app.join("Contents");
    let contents_meta = fs::symlink_metadata(&contents_dir).map_err(|_| {
        UpdateError::InvalidBundle("missing Contents directory inside .app bundle".to_string())
    })?;
    if contents_meta.file_type().is_symlink() || !contents_meta.is_dir() {
        return Err(UpdateError::InvalidBundle(
            "Contents must be a regular directory".to_string(),
        ));
    }

    let plist_path = contents_dir.join("Info.plist");
    let plist_meta = fs::symlink_metadata(&plist_path).map_err(|_| {
        UpdateError::InvalidBundle("missing Contents/Info.plist in .app bundle".to_string())
    })?;
    if plist_meta.file_type().is_symlink() || !plist_meta.is_file() {
        return Err(UpdateError::InvalidBundle(
            "Contents/Info.plist must be a regular file".to_string(),
        ));
    }
    let canonical_plist = fs::canonicalize(&plist_path)?;
    if !canonical_plist.starts_with(&canonical_app) {
        return Err(UpdateError::InvalidBundle(
            "Contents/Info.plist escapes .app bundle".to_string(),
        ));
    }

    let macos_dir = contents_dir.join("MacOS");
    let macos_meta = fs::symlink_metadata(&macos_dir).map_err(|_| {
        UpdateError::InvalidBundle("missing Contents/MacOS directory in .app bundle".to_string())
    })?;
    if macos_meta.file_type().is_symlink() || !macos_meta.is_dir() {
        return Err(UpdateError::InvalidBundle(
            "Contents/MacOS must be a regular directory".to_string(),
        ));
    }

    let exe_path = macos_dir.join("agent-desk");
    let exe_meta = fs::symlink_metadata(&exe_path).map_err(|_| {
        UpdateError::InvalidBundle("missing Contents/MacOS/agent-desk executable".to_string())
    })?;
    if exe_meta.file_type().is_symlink() || !exe_meta.is_file() {
        return Err(UpdateError::InvalidBundle(
            "Contents/MacOS/agent-desk must be a regular file".to_string(),
        ));
    }
    let canonical_exe = fs::canonicalize(&exe_path)?;
    if !canonical_exe.starts_with(&canonical_app) {
        return Err(UpdateError::InvalidBundle(
            "Contents/MacOS/agent-desk escapes .app bundle".to_string(),
        ));
    }
    if exe_meta.permissions().mode() & 0o111 == 0 {
        return Err(UpdateError::InvalidBundle(
            "Contents/MacOS/agent-desk is not executable".to_string(),
        ));
    }

    ensure_no_escaping_symlinks(&staged_app, &canonical_app)?;
    verify_bundle_identifier(&plist_path)?;
    verify_bundle_codesign(&staged_app)?;

    Ok(staged_app)
}

fn verify_bundle_identifier(plist_path: &Path) -> Result<(), UpdateError> {
    let output = Command::new(PLIST_BUDDY_PATH)
        .args(["-c", "Print :CFBundleIdentifier"])
        .arg(plist_path)
        .output()
        .map_err(|err| UpdateError::InvalidBundle(format!("failed to invoke PlistBuddy: {err}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("exit status {}", output.status)
        } else {
            stderr
        };
        return Err(UpdateError::InvalidBundle(format!(
            "invalid Contents/Info.plist or missing CFBundleIdentifier: {detail}"
        )));
    }
    let bundle_id = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if bundle_id != EXPECTED_BUNDLE_ID {
        return Err(UpdateError::InvalidBundle(format!(
            "unexpected CFBundleIdentifier '{bundle_id}'; expected '{EXPECTED_BUNDLE_ID}'"
        )));
    }
    Ok(())
}

fn verify_bundle_codesign(staged_app: &Path) -> Result<(), UpdateError> {
    let output = Command::new(CODESIGN_PATH)
        .args(["--verify", "--deep", "--strict"])
        .arg(staged_app)
        .output()
        .map_err(|err| UpdateError::InvalidBundle(format!("failed to invoke codesign: {err}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("exit status {}", output.status)
        } else {
            stderr
        };
        return Err(UpdateError::InvalidBundle(format!(
            "app bundle code signature verification failed: {detail}"
        )));
    }
    Ok(())
}

fn ensure_no_escaping_symlinks(dir: &Path, canonical_root: &Path) -> Result<(), UpdateError> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in fs::read_dir(&current)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            let ft = meta.file_type();
            if ft.is_symlink() {
                let raw_target = fs::read_link(&path)?;
                if raw_target.is_absolute() {
                    return Err(UpdateError::InvalidBundle(format!(
                        "symlink '{}' points to absolute path '{}'",
                        path.display(),
                        raw_target.display()
                    )));
                }
                let resolved = fs::canonicalize(&path).map_err(|_| {
                    UpdateError::InvalidBundle(format!(
                        "dangling or unresolvable symlink '{}'",
                        path.display()
                    ))
                })?;
                if !resolved.starts_with(canonical_root) {
                    return Err(UpdateError::InvalidBundle(format!(
                        "symlink '{}' escapes .app bundle",
                        path.display()
                    )));
                }
            } else if ft.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(())
}

/// Generates a POSIX `/bin/sh` helper script that waits for `old_pid`, swaps `.app` bundles atomically with rollback, and optionally relaunches.
pub fn generate_apply_script(
    old_pid: u32,
    staged: &StagedUpdate,
    log_path: &Path,
    relaunch: bool,
) -> String {
    let target_str = strip_trailing_slashes(&staged.target_app_path.to_string_lossy());
    let backup_str = format!("{target_str}.update-backup");
    let staged_str = strip_trailing_slashes(&staged.staged_app_path.to_string_lossy());
    let staging_root_str = strip_trailing_slashes(&staged.staging_root.to_string_lossy());
    let log_str = log_path.to_string_lossy();

    let relaunch_block = if relaunch {
        format!("{OPEN_PATH} \"$TARGET\" || log \"WARNING: failed to relaunch $TARGET\"\n")
    } else {
        String::new()
    };

    format!(
        r#"#!/bin/sh
set -eu

OLD_PID={old_pid}
VERSION={version}
TARGET={target}
BACKUP={backup}
STAGED={staged}
STAGING_ROOT={staging_root}
LOG_FILE={log_file}
SCRIPT_PATH="$0"

mkdir -p "$(dirname "$LOG_FILE")" 2>/dev/null || true

log() {{
    printf '[%s] %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$1" >> "$LOG_FILE" 2>/dev/null || true
}}

if [ -z "$TARGET" ] || [ -z "$BACKUP" ] || [ -z "$STAGING_ROOT" ]; then
    log "ERROR: empty update path; aborting"
    exit 1
fi

log "Starting update swap to v$VERSION (waiting for PID $OLD_PID)"

if [ "$OLD_PID" -gt 0 ]; then
    i=0
    while kill -0 "$OLD_PID" 2>/dev/null; do
        i=$((i + 1))
        if [ "$i" -ge 100 ]; then
            log "WARNING: PID $OLD_PID did not exit cleanly within 20s; sending SIGTERM"
            kill -TERM "$OLD_PID" 2>/dev/null || true
            break
        fi
        sleep 0.2
    done
    j=0
    while kill -0 "$OLD_PID" 2>/dev/null; do
        j=$((j + 1))
        if [ "$j" -ge 50 ]; then
            log "ERROR: PID $OLD_PID did not exit within 30s (even after SIGTERM); aborting without modifying $TARGET"
            exit 1
        fi
        sleep 0.2
    done
fi

if [ ! -d "$STAGED" ]; then
    log "ERROR: staged app missing at $STAGED; aborting without modifying $TARGET"
    exit 1
fi

rm -rf "$BACKUP"

HAD_TARGET=0
if [ -e "$TARGET" ] || [ -L "$TARGET" ]; then
    HAD_TARGET=1
    if ! mv "$TARGET" "$BACKUP"; then
        log "ERROR: failed to move $TARGET to backup $BACKUP"
        exit 1
    fi
fi

if ! mv "$STAGED" "$TARGET" 2>/dev/null; then
    log "mv failed (possibly cross-volume); falling back to ditto"
    rm -rf "$TARGET"
    if ! {ditto} "$STAGED" "$TARGET"; then
        log "ERROR: ditto failed; rolling back"
        rm -rf "$TARGET"
        if [ "$HAD_TARGET" -eq 1 ] && [ -e "$BACKUP" ]; then
            mv "$BACKUP" "$TARGET" || log "CRITICAL: rollback move failed"
        fi
        exit 1
    fi
fi

rm -rf "$BACKUP" || log "WARNING: failed to remove backup $BACKUP"
rm -rf "$STAGING_ROOT" || log "WARNING: failed to remove staging root $STAGING_ROOT"
log "Update swap complete: $TARGET"
{relaunch_block}rm -f "$SCRIPT_PATH" || log "WARNING: failed to remove update script $SCRIPT_PATH"
"#,
        version = single_quote_sh(&staged.version),
        target = single_quote_sh(&target_str),
        backup = single_quote_sh(&backup_str),
        staged = single_quote_sh(&staged_str),
        staging_root = single_quote_sh(&staging_root_str),
        log_file = single_quote_sh(&log_str),
        ditto = DITTO_PATH,
        relaunch_block = relaunch_block,
    )
}

/// Writes `apply-<pid>.sh` (`0o700`) and spawns it detached in its own process group.
pub fn spawn_apply_and_relaunch_helper(
    old_pid: u32,
    staged: &StagedUpdate,
    updates_root: &Path,
) -> Result<PathBuf, UpdateError> {
    if !is_app_bundle_path(&staged.target_app_path) {
        return Err(UpdateError::NotSelfUpdatable(format!(
            "target path '{}' is not a valid .app bundle",
            staged.target_app_path.display()
        )));
    }
    if !staged.staged_app_path.is_dir() {
        return Err(UpdateError::InvalidBundle(format!(
            "staged bundle '{}' does not exist",
            staged.staged_app_path.display()
        )));
    }
    fs::create_dir_all(updates_root)?;
    validate_staging_root_bounds(&staged.staging_root, updates_root, &staged.target_app_path)?;
    let script_path = updates_root.join(format!("apply-{old_pid}.sh"));
    let log_path = updates_root.join("last-update.log");
    let script = generate_apply_script(old_pid, staged, &log_path, true);

    fs::write(&script_path, script)?;
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700))?;

    let log_stdout = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    let log_stderr = log_stdout.try_clone()?;

    Command::new("/bin/sh")
        .arg(&script_path)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_stdout))
        .stderr(Stdio::from(log_stderr))
        .process_group(0)
        .spawn()
        .map_err(|err| UpdateError::Io(format!("failed to spawn update helper: {err}")))?;

    Ok(script_path)
}

fn canonicalize_existing_prefix(path: &Path) -> Result<PathBuf, UpdateError> {
    if let Ok(canon) = fs::canonicalize(path) {
        return Ok(canon);
    }
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(UpdateError::InvalidBundle(format!(
            "target path '{}' contains unresolved '..'",
            path.display()
        )));
    }
    let mut tail = Vec::new();
    let mut cur = path;
    while let Some(name) = cur.file_name() {
        tail.push(name);
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent;
        if let Ok(mut canon) = fs::canonicalize(cur) {
            for part in tail.into_iter().rev() {
                canon.push(part);
            }
            return Ok(canon);
        }
    }
    Err(UpdateError::InvalidBundle(format!(
        "cannot resolve path '{}'",
        path.display()
    )))
}

fn validate_staging_root_bounds(
    staging_root: &Path,
    updates_root: &Path,
    target_app_path: &Path,
) -> Result<(), UpdateError> {
    if staging_root.as_os_str().is_empty() || staging_root == target_app_path {
        return Err(UpdateError::InvalidBundle(
            "invalid staging root path".to_string(),
        ));
    }
    let staging_meta = fs::symlink_metadata(staging_root).map_err(|_| {
        UpdateError::InvalidBundle(format!(
            "staging root '{}' does not exist",
            staging_root.display()
        ))
    })?;
    if staging_meta.file_type().is_symlink() || !staging_meta.is_dir() {
        return Err(UpdateError::InvalidBundle(format!(
            "staging root '{}' must be a regular directory",
            staging_root.display()
        )));
    }
    let canonical_updates = fs::canonicalize(updates_root).map_err(|err| {
        UpdateError::InvalidBundle(format!(
            "updates root '{}' is invalid: {err}",
            updates_root.display()
        ))
    })?;
    let canonical_staging = fs::canonicalize(staging_root)?;
    if !canonical_staging.starts_with(&canonical_updates) || canonical_staging == canonical_updates
    {
        return Err(UpdateError::InvalidBundle(format!(
            "staging root '{}' must be strictly nested inside updates root '{}'",
            staging_root.display(),
            updates_root.display()
        )));
    }
    let canonical_target = canonicalize_existing_prefix(target_app_path)?;
    if canonical_target.starts_with(&canonical_staging) {
        return Err(UpdateError::InvalidBundle(format!(
            "staging root '{}' must not be equal to or an ancestor of target '{}'",
            staging_root.display(),
            target_app_path.display()
        )));
    }
    Ok(())
}

fn single_quote_sh(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn strip_trailing_slashes(s: &str) -> String {
    if s == "/" {
        return "/".to_string();
    }
    let trimmed = s.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

fn normalize_and_validate_sha256(raw: &str) -> Result<String, UpdateError> {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.len() != 64 || !normalized.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(UpdateError::InvalidManifest(
            "sha256 must be exactly 64 hexadecimal characters".to_string(),
        ));
    }
    Ok(normalized)
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn is_app_bundle_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    name.ends_with(".app") && name.len() > 4
}

fn is_dir_writable_via_probe(dir: &Path) -> bool {
    let id = PROBE_COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
    let probe = dir.join(format!(
        ".agent-desk-write-probe-{}-{id}",
        std::process::id()
    ));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::Mutex;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
        restore_modes: Vec<(PathBuf, u32)>,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = TEST_COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-updater-test-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self {
                path: dir,
                restore_modes: Vec::new(),
            }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn restore_mode_on_drop(&mut self, p: PathBuf, mode: u32) {
            self.restore_modes.push((p, mode));
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            for (path, mode) in self.restore_modes.drain(..) {
                let _ = fs::set_permissions(&path, fs::Permissions::from_mode(mode));
            }
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    struct MockTransport {
        manifest_json: Result<String, UpdateError>,
        archive_bytes: Result<Vec<u8>, UpdateError>,
        recorded_fetch_url: Mutex<Option<String>>,
    }

    impl MockTransport {
        fn with_archive(bytes: Vec<u8>) -> Self {
            Self {
                manifest_json: Err(UpdateError::Network("unused".to_string())),
                archive_bytes: Ok(bytes),
                recorded_fetch_url: Mutex::new(None),
            }
        }

        fn with_manifest(json: &str) -> Self {
            Self {
                manifest_json: Ok(json.to_string()),
                archive_bytes: Err(UpdateError::Network("unused".to_string())),
                recorded_fetch_url: Mutex::new(None),
            }
        }
    }

    impl UpdateHttpTransport for MockTransport {
        fn fetch_text(
            &self,
            url: &str,
            _timeout: Duration,
            _max_bytes: usize,
        ) -> Result<String, UpdateError> {
            *self.recorded_fetch_url.lock().unwrap() = Some(url.to_string());
            self.manifest_json.clone()
        }

        fn download_to_file(
            &self,
            _url: &str,
            dest: &Path,
            _timeout: Duration,
            max_bytes: u64,
            on_progress: &dyn Fn(u64, Option<u64>),
        ) -> Result<u64, UpdateError> {
            let bytes = self.archive_bytes.clone()?;
            let len = bytes.len() as u64;
            if len > max_bytes {
                return Err(UpdateError::Network("archive exceeds max_bytes".into()));
            }
            fs::write(dest, &bytes)?;
            on_progress(len, Some(len));
            Ok(len)
        }
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let digest = hasher.finalize();
        let mut out = String::with_capacity(64);
        for b in digest {
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }

    fn create_app_bundle_with_options(
        parent: &Path,
        name: &str,
        marker: &str,
        bundle_id: &str,
        sign: bool,
    ) -> PathBuf {
        let app = parent.join(name);
        let macos = app.join("Contents/MacOS");
        fs::create_dir_all(&macos).unwrap();
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleIdentifier</key>
	<string>{bundle_id}</string>
	<key>CFBundleName</key>
	<string>Agent Desk {marker}</string>
	<key>CFBundleExecutable</key>
	<string>agent-desk</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>0.2.0</string>
	<key>CFBundleVersion</key>
	<string>0.2.0</string>
</dict>
</plist>
"#
        );
        fs::write(app.join("Contents/Info.plist"), plist).unwrap();
        let bin = macos.join("agent-desk");
        fs::write(&bin, format!("#!/bin/sh\necho {marker}\n")).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        if sign {
            let status = Command::new(CODESIGN_PATH)
                .args(["--force", "--deep", "--sign", "-"])
                .arg(&app)
                .status()
                .unwrap();
            assert!(status.success(), "codesign failed to sign fixture bundle");
        }
        app
    }

    fn create_app_bundle(parent: &Path, name: &str, marker: &str) -> PathBuf {
        create_app_bundle_with_options(parent, name, marker, EXPECTED_BUNDLE_ID, true)
    }

    fn zip_app_bundle(app_dir: &Path, zip_path: &Path) {
        let status = Command::new(DITTO_PATH)
            .args(["-c", "-k", "--sequesterRsrc", "--keepParent"])
            .arg(app_dir)
            .arg(zip_path)
            .status()
            .unwrap();
        assert!(status.success(), "ditto failed to create zip");
    }

    fn zip_dir_contents(dir: &Path, zip_path: &Path) {
        let status = Command::new(DITTO_PATH)
            .args(["-c", "-k"])
            .arg(dir)
            .arg(zip_path)
            .status()
            .unwrap();
        assert!(status.success(), "ditto failed to create zip");
    }

    #[test]
    fn semver_ordering_handles_v_prefix_and_prerelease() {
        let v020 = SemVer::parse("v0.2.0").unwrap();
        let v019 = SemVer::parse("0.1.9").unwrap();
        let rc1 = SemVer::parse("0.2.0-rc.1").unwrap();
        let beta2 = SemVer::parse("0.2.0-beta.2").unwrap();
        let beta1 = SemVer::parse("0.2.0-beta.1").unwrap();
        let beta10 = SemVer::parse("0.2.0-beta.10").unwrap();
        let alpha = SemVer::parse("0.2.0-alpha.1").unwrap();
        let num_pre = SemVer::parse("0.2.0-1").unwrap();
        let alpha_pre = SemVer::parse("0.2.0-alpha").unwrap();

        assert!(v020 > v019);
        assert!(v020 > rc1);
        assert!(rc1 > beta2);
        assert!(beta2 > beta1);
        assert!(beta10 > beta2);
        assert!(beta1 > alpha);
        assert!(alpha_pre > num_pre);
        assert_eq!(v020, SemVer::parse("0.2.0").unwrap());
        assert_eq!(v020.to_string(), "0.2.0");
        assert_eq!(rc1.to_string(), "0.2.0-rc.1");

        assert!(SemVer::parse("abc").is_err());
        assert!(SemVer::parse("1.2").is_err());
        assert!(SemVer::parse("1.2.3.4").is_err());
        assert!(SemVer::parse("1.2.3-").is_err());
        assert!(SemVer::parse("1.2.3-rc..1").is_err());
        assert!(SemVer::parse("").is_err());
    }

    #[test]
    fn validate_repo_slug_and_manifest_url_reject_injection() {
        assert_eq!(
            validate_repo_slug("  owner/agent-desk  ").unwrap(),
            "owner/agent-desk"
        );
        assert_eq!(
            build_latest_manifest_url("owner/agent-desk").unwrap(),
            "https://github.com/owner/agent-desk/releases/latest/download/latest.json"
        );

        for bad in [
            "../evil/repo",
            "owner/repo/extra",
            "owner/repo?x=1",
            "owner/repo#frag",
            "owner/repo with space",
            "owner/..",
            "./repo",
            "",
            "justone",
        ] {
            assert!(validate_repo_slug(bad).is_err(), "expected err for {bad:?}");
            assert!(
                build_latest_manifest_url(bad).is_err(),
                "expected err for {bad:?}"
            );
        }
    }

    #[test]
    fn parse_manifest_rejects_bad_schema_arch_http_url_and_bad_sha() {
        let valid_sha = "a".repeat(64);
        let valid_json = serde_json::json!({
            "schema": 1,
            "version": "0.2.0",
            "tag": "v0.2.0",
            "arch": "arm64",
            "publishedAt": "2026-12-22T10:00:00Z",
            "notes": "Fixes & polish",
            "downloadUrl": "https://github.com/owner/repo/releases/download/v0.2.0/Agent-Desk-0.2.0-arm64.zip",
            "dmgUrl": "https://github.com/owner/repo/releases/download/v0.2.0/Agent-Desk-0.2.0-arm64.dmg",
            "sha256": valid_sha.to_ascii_uppercase(),
            "sizeBytes": 12345
        })
        .to_string();

        let parsed = parse_and_validate_manifest(&valid_json, false).unwrap();
        assert_eq!(parsed.schema, 1);
        assert_eq!(parsed.version, "0.2.0");
        assert_eq!(parsed.sha256, valid_sha);

        // schema: 2 rejected
        let bad_schema = valid_json.replace("\"schema\":1", "\"schema\":2");
        assert!(parse_and_validate_manifest(&bad_schema, false).is_err());

        // arch: x86_64 rejected
        let bad_arch = valid_json.replace("\"arm64\"", "\"x86_64\"");
        assert!(parse_and_validate_manifest(&bad_arch, false).is_err());

        // http://evil.com rejected even with allow_loopback_http = true
        let bad_http = valid_json.replace(
            "https://github.com/owner/repo/releases/download/v0.2.0/Agent-Desk-0.2.0-arm64.zip",
            "http://evil.com/a.zip",
        );
        assert!(parse_and_validate_manifest(&bad_http, false).is_err());
        assert!(parse_and_validate_manifest(&bad_http, true).is_err());

        // loopback http allowed ONLY when allow_loopback_http == true
        let loopback_http = valid_json.replace(
            "https://github.com/owner/repo/releases/download/v0.2.0/Agent-Desk-0.2.0-arm64.zip",
            "http://127.0.0.1:8080/a.zip",
        );
        assert!(parse_and_validate_manifest(&loopback_http, false).is_err());
        assert!(parse_and_validate_manifest(&loopback_http, true).is_ok());

        // embedded credentials rejected
        let creds_url = valid_json.replace(
            "https://github.com/owner/repo/releases/download/v0.2.0/Agent-Desk-0.2.0-arm64.zip",
            "https://user:pass@github.com/a.zip",
        );
        assert!(parse_and_validate_manifest(&creds_url, false).is_err());

        // short sha rejected
        let bad_sha = serde_json::json!({
            "schema": 1,
            "version": "0.2.0",
            "tag": "v0.2.0",
            "arch": "arm64",
            "downloadUrl": "https://github.com/owner/repo/releases/download/v0.2.0/a.zip",
            "sha256": "short",
        })
        .to_string();
        assert!(parse_and_validate_manifest(&bad_sha, false).is_err());

        // long UTF-8 notes are safely truncated on a char boundary
        let long_notes = "é".repeat(MAX_NOTES_BYTES);
        let long_notes_json = serde_json::json!({
            "schema": 1,
            "version": "0.2.0",
            "tag": "v0.2.0",
            "arch": "arm64",
            "notes": long_notes,
            "downloadUrl": "https://github.com/owner/repo/releases/download/v0.2.0/a.zip",
            "sha256": valid_sha,
        })
        .to_string();
        let truncated = parse_and_validate_manifest(&long_notes_json, false).unwrap();
        assert!(truncated.notes.len() <= MAX_NOTES_BYTES);

        // check_for_update returns Unconfigured, UpToDate, and UpdateAvailable
        let transport = MockTransport::with_manifest(&valid_json);
        assert_eq!(
            check_for_update("0.1.0", None, &transport).unwrap(),
            UpdateCheckResult::Unconfigured
        );
        assert_eq!(
            check_for_update("0.1.0", Some("owner/repo"), &transport).unwrap(),
            UpdateCheckResult::UpdateAvailable(UpdateReleaseInfo::from(parsed.clone()))
        );
        assert_eq!(
            *transport.recorded_fetch_url.lock().unwrap(),
            Some("https://github.com/owner/repo/releases/latest/download/latest.json".to_string())
        );
        assert_eq!(
            check_for_update("0.2.0", Some("owner/repo"), &transport).unwrap(),
            UpdateCheckResult::UpToDate {
                current: "0.2.0".to_string(),
                latest: "0.2.0".to_string(),
            }
        );

        let unavailable = UnavailableUpdateTransport;
        assert!(matches!(
            check_for_update("0.1.0", Some("owner/repo"), &unavailable),
            Err(UpdateError::Network(_))
        ));
    }

    #[test]
    fn detect_install_capability_distinguishes_dev_writable_and_readonly() {
        let dev = detect_install_capability(Path::new("/repo/target/debug/agent-desk"));
        assert_eq!(
            dev,
            InstallCapability::ManualDownloadOnly {
                reason: ManualOnlyReason::NotRunningFromAppBundle
            }
        );

        let writable_tmp = TempDir::new("cap-writable");
        let writable_app = create_app_bundle(writable_tmp.path(), "Agent Desk.app", "v1");
        let writable_exe = writable_app.join("Contents/MacOS/agent-desk");
        let expected_writable_app = fs::canonicalize(&writable_app).unwrap();
        assert_eq!(
            detect_install_capability(&writable_exe),
            InstallCapability::SelfUpdate {
                app_bundle_path: expected_writable_app
            }
        );

        let mut ro_tmp = TempDir::new("cap-readonly");
        let ro_parent = ro_tmp.path().join("locked");
        fs::create_dir_all(&ro_parent).unwrap();
        let ro_app = create_app_bundle(&ro_parent, "Agent Desk.app", "v1");
        let ro_exe = ro_app.join("Contents/MacOS/agent-desk");
        fs::set_permissions(&ro_parent, fs::Permissions::from_mode(0o555)).unwrap();
        ro_tmp.restore_mode_on_drop(ro_parent.clone(), 0o755);

        let expected_ro_parent = fs::canonicalize(&ro_parent).unwrap();
        assert_eq!(
            detect_install_capability(&ro_exe),
            InstallCapability::ManualDownloadOnly {
                reason: ManualOnlyReason::BundleDirectoryNotWritable {
                    dir: expected_ro_parent
                }
            }
        );
    }

    #[test]
    fn prepare_staged_update_verifies_sha_and_rejects_mismatch() {
        let tmp = TempDir::new("stage-bad-sha");
        let updates_root = tmp.path().join("updates");
        let target_app = tmp.path().join("Agent Desk.app");
        let bytes = b"not-even-a-real-zip".to_vec();
        let transport = MockTransport::with_archive(bytes.clone());

        let release = UpdateReleaseInfo {
            version: "0.2.0".to_string(),
            tag: "v0.2.0".to_string(),
            published_at: None,
            notes: String::new(),
            download_url: "https://github.com/owner/repo/releases/download/v0.2.0/update.zip"
                .to_string(),
            dmg_url: None,
            sha256: "0".repeat(64),
            size_bytes: Some(bytes.len() as u64),
        };

        let progress_events = Mutex::new(Vec::new());
        let err = prepare_staged_update(&release, &target_app, &updates_root, &transport, &|p| {
            progress_events.lock().unwrap().push(p);
        })
        .unwrap_err();

        let expected_actual = sha256_hex(&bytes);
        assert_eq!(
            err,
            UpdateError::ChecksumMismatch {
                expected: "0".repeat(64),
                actual: expected_actual,
            }
        );

        let events = progress_events.lock().unwrap();
        assert!(events.contains(&StagingProgress::Verifying));
        assert!(events.contains(&StagingProgress::Downloading {
            downloaded_bytes: bytes.len() as u64,
            total_bytes: Some(bytes.len() as u64),
        }));

        // Ensure downloaded zip was deleted.
        let staging_dir = updates_root.join(format!("staging-0.2.0-{}", std::process::id()));
        assert!(!staging_dir.join("update.zip").exists());
    }

    #[test]
    fn prepare_staged_update_extracts_valid_bundle_and_rejects_symlink_escape() {
        let tmp = TempDir::new("stage-extract");
        let src_dir = tmp.path().join("src");
        fs::create_dir_all(&src_dir).unwrap();
        let app = create_app_bundle(&src_dir, "Agent Desk.app", "v2");
        let zip_path = tmp.path().join("valid.zip");
        zip_app_bundle(&app, &zip_path);
        let zip_bytes = fs::read(&zip_path).unwrap();

        let updates_root = tmp.path().join("updates");
        let target_app = tmp.path().join("installed/Agent Desk.app");

        // Drop a stale staging directory to verify cleanup.
        let stale = updates_root.join("staging-0.1.0-99999");
        fs::create_dir_all(&stale).unwrap();

        let valid_release = UpdateReleaseInfo {
            version: "0.2.0".to_string(),
            tag: "v0.2.0".to_string(),
            published_at: None,
            notes: String::new(),
            download_url: "https://github.com/owner/repo/releases/download/v0.2.0/update.zip"
                .to_string(),
            dmg_url: None,
            sha256: sha256_hex(&zip_bytes),
            size_bytes: Some(zip_bytes.len() as u64),
        };

        let staged = prepare_staged_update(
            &valid_release,
            &target_app,
            &updates_root,
            &MockTransport::with_archive(zip_bytes),
            &|_| {},
        )
        .unwrap();

        assert!(!stale.exists(), "stale staging dir should be removed");
        assert_eq!(staged.version, "0.2.0");
        assert_eq!(staged.target_app_path, target_app);
        assert!(staged.staged_app_path.join("Contents/Info.plist").is_file());
        assert!(
            staged
                .staged_app_path
                .join("Contents/MacOS/agent-desk")
                .is_file()
        );

        // Symlink escape bundle: Contents/MacOS/agent-desk -> /bin/sh
        let evil_src = tmp.path().join("evil-src");
        fs::create_dir_all(&evil_src).unwrap();
        let evil_app = create_app_bundle(&evil_src, "Agent Desk.app", "evil");
        let evil_bin = evil_app.join("Contents/MacOS/agent-desk");
        fs::remove_file(&evil_bin).unwrap();
        symlink("/bin/sh", &evil_bin).unwrap();
        let evil_zip = tmp.path().join("evil.zip");
        zip_app_bundle(&evil_app, &evil_zip);
        let evil_bytes = fs::read(&evil_zip).unwrap();

        let evil_release = UpdateReleaseInfo {
            sha256: sha256_hex(&evil_bytes),
            size_bytes: Some(evil_bytes.len() as u64),
            version: "0.2.1".to_string(),
            ..valid_release.clone()
        };
        let err = prepare_staged_update(
            &evil_release,
            &target_app,
            &updates_root,
            &MockTransport::with_archive(evil_bytes),
            &|_| {},
        )
        .unwrap_err();
        assert!(
            matches!(err, UpdateError::InvalidBundle(_)),
            "expected InvalidBundle, got {err:?}"
        );

        // Non-executable binary rejected.
        let nonexec_src = tmp.path().join("nonexec-src");
        fs::create_dir_all(&nonexec_src).unwrap();
        let nonexec_app = create_app_bundle(&nonexec_src, "Agent Desk.app", "noexec");
        fs::set_permissions(
            nonexec_app.join("Contents/MacOS/agent-desk"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let nonexec_zip = tmp.path().join("nonexec.zip");
        zip_app_bundle(&nonexec_app, &nonexec_zip);
        let nonexec_bytes = fs::read(&nonexec_zip).unwrap();
        let nonexec_release = UpdateReleaseInfo {
            sha256: sha256_hex(&nonexec_bytes),
            size_bytes: Some(nonexec_bytes.len() as u64),
            version: "0.2.2".to_string(),
            ..valid_release.clone()
        };
        assert!(matches!(
            prepare_staged_update(
                &nonexec_release,
                &target_app,
                &updates_root,
                &MockTransport::with_archive(nonexec_bytes),
                &|_| {},
            ),
            Err(UpdateError::InvalidBundle(_))
        ));

        // Zero .app bundles rejected.
        let empty_src = tmp.path().join("empty-src");
        fs::create_dir_all(&empty_src).unwrap();
        fs::write(empty_src.join("README.txt"), "hi").unwrap();
        let empty_zip = tmp.path().join("empty.zip");
        zip_dir_contents(&empty_src, &empty_zip);
        let empty_bytes = fs::read(&empty_zip).unwrap();
        let empty_release = UpdateReleaseInfo {
            sha256: sha256_hex(&empty_bytes),
            size_bytes: Some(empty_bytes.len() as u64),
            version: "0.2.3".to_string(),
            ..valid_release.clone()
        };
        assert!(matches!(
            prepare_staged_update(
                &empty_release,
                &target_app,
                &updates_root,
                &MockTransport::with_archive(empty_bytes),
                &|_| {},
            ),
            Err(UpdateError::InvalidBundle(_))
        ));

        // Multiple .app bundles rejected.
        let multi_src = tmp.path().join("multi-src");
        fs::create_dir_all(&multi_src).unwrap();
        create_app_bundle(&multi_src, "One.app", "1");
        create_app_bundle(&multi_src, "Two.app", "2");
        let multi_zip = tmp.path().join("multi.zip");
        zip_dir_contents(&multi_src, &multi_zip);
        let multi_bytes = fs::read(&multi_zip).unwrap();
        let multi_release = UpdateReleaseInfo {
            sha256: sha256_hex(&multi_bytes),
            size_bytes: Some(multi_bytes.len() as u64),
            version: "0.2.4".to_string(),
            ..valid_release
        };
        assert!(matches!(
            prepare_staged_update(
                &multi_release,
                &target_app,
                &updates_root,
                &MockTransport::with_archive(multi_bytes),
                &|_| {},
            ),
            Err(UpdateError::InvalidBundle(_))
        ));
    }

    #[test]
    fn generate_apply_script_quotes_spaces_and_executes_atomic_swap_with_rollback() {
        let preview_staged = StagedUpdate {
            version: "0.2.0".to_string(),
            staged_app_path: PathBuf::from("/tmp/stage dir/Agent Desk.app"),
            target_app_path: PathBuf::from("/Applications/Agent Desk.app"),
            staging_root: PathBuf::from("/tmp/stage dir"),
        };
        let preview = generate_apply_script(
            4242,
            &preview_staged,
            Path::new("/tmp/my logs/last-update.log"),
            true,
        );
        assert!(preview.contains("'/Applications/Agent Desk.app'"));
        assert!(preview.contains("'/tmp/stage dir/Agent Desk.app'"));
        assert!(preview.contains("'/Applications/Agent Desk.app.update-backup'"));
        assert!(preview.contains("kill -0"));
        assert!(preview.contains("100"));
        assert!(preview.contains("sleep 0.2"));
        assert!(preview.contains("mv \"$BACKUP\" \"$TARGET\""));
        assert!(preview.contains("/usr/bin/open \"$TARGET\""));
        let rm_backup_pos = preview
            .find("rm -rf \"$BACKUP\" || log \"WARNING:")
            .expect("backup rm should be warning-guarded");
        let rm_staging_pos = preview
            .find("rm -rf \"$STAGING_ROOT\" || log \"WARNING:")
            .expect("staging rm should be warning-guarded");
        let open_pos = preview
            .find("/usr/bin/open \"$TARGET\"")
            .expect("relaunch open should be present");
        let rm_script_pos = preview
            .find("rm -f \"$SCRIPT_PATH\" || log \"WARNING:")
            .expect("self-delete rm should be warning-guarded");
        assert!(rm_backup_pos < open_pos);
        assert!(rm_staging_pos < open_pos);
        assert!(open_pos < rm_script_pos);

        // Execute against a real temp directory containing spaces and an apostrophe in paths.
        let tmp = TempDir::new("apply-swap");
        let apps_dir = tmp.path().join("My's Apps");
        fs::create_dir_all(&apps_dir).unwrap();
        let target_app = create_app_bundle(&apps_dir, "Agent Desk.app", "v1");

        let staging_root = tmp.path().join("staging root");
        fs::create_dir_all(&staging_root).unwrap();
        let staged_app = create_app_bundle(&staging_root, "Agent Desk.app", "v2");

        let log_path = tmp.path().join("update logs/last-update.log");
        let script_path = tmp.path().join("apply.sh");
        let staged = StagedUpdate {
            version: "0.2.0".to_string(),
            staged_app_path: staged_app,
            target_app_path: target_app.clone(),
            staging_root: staging_root.clone(),
        };

        // Pick a PID guaranteed not to be running by spawning and waiting on `/usr/bin/true`.
        let mut exited = Command::new("/usr/bin/true").spawn().unwrap();
        let dead_pid = exited.id();
        let _ = exited.wait().unwrap();

        let script = generate_apply_script(dead_pid, &staged, &log_path, false);
        assert!(!script.contains("/usr/bin/open \"$TARGET\""));
        fs::write(&script_path, script).unwrap();
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700)).unwrap();

        let status = Command::new("/bin/sh").arg(&script_path).status().unwrap();
        assert!(status.success(), "apply script failed");

        let plist = fs::read_to_string(target_app.join("Contents/Info.plist")).unwrap();
        assert!(plist.contains("v2"), "expected v2 after swap, got: {plist}");
        let backup = apps_dir.join("Agent Desk.app.update-backup");
        assert!(!backup.exists(), "backup should be removed on success");
        assert!(
            !staging_root.exists(),
            "staging root should be removed on success"
        );
        assert!(
            !script_path.exists(),
            "script should self-delete on success"
        );
        assert!(log_path.exists(), "log file should be created");

        // Missing staged bundle leaves existing target untouched and exits non-zero.
        let missing_staged = StagedUpdate {
            version: "0.3.0".to_string(),
            staged_app_path: tmp.path().join("does-not-exist/Agent Desk.app"),
            target_app_path: target_app.clone(),
            staging_root: tmp.path().join("does-not-exist"),
        };
        let abort_script_path = tmp.path().join("apply-abort.sh");
        let abort_script = generate_apply_script(dead_pid, &missing_staged, &log_path, false);
        fs::write(&abort_script_path, abort_script).unwrap();
        fs::set_permissions(&abort_script_path, fs::Permissions::from_mode(0o700)).unwrap();
        let abort_status = Command::new("/bin/sh")
            .arg(&abort_script_path)
            .status()
            .unwrap();
        assert!(!abort_status.success());
        let plist_after_abort = fs::read_to_string(target_app.join("Contents/Info.plist")).unwrap();
        assert!(plist_after_abort.contains("v2"));
    }

    #[test]
    fn generate_apply_script_sends_sigterm_when_old_pid_exceeds_graceful_wait() {
        let preview_staged = StagedUpdate {
            version: "0.7.2".to_string(),
            staged_app_path: PathBuf::from("/tmp/stage/Agent Desk.app"),
            target_app_path: PathBuf::from("/Applications/Agent Desk.app"),
            staging_root: PathBuf::from("/tmp/stage"),
        };
        let preview = generate_apply_script(
            4242,
            &preview_staged,
            Path::new("/tmp/last-update.log"),
            true,
        );
        assert!(
            preview.contains("kill -TERM \"$OLD_PID\""),
            "expected graceful SIGTERM fallback in apply script, got:\n{preview}"
        );
        assert!(
            preview.contains("did not exit cleanly within 20s; sending SIGTERM"),
            "expected diagnostic log before SIGTERM"
        );
    }

    #[test]
    fn prepare_staged_update_rejects_bad_bundle_id_corrupt_plist_unsigned_and_tampered_bundle() {
        let tmp = TempDir::new("stage-bundle-verify");
        let updates_root = tmp.path().join("updates");
        let target_app = tmp.path().join("installed/Agent Desk.app");
        let base_release = |version: &str, bytes: &[u8]| UpdateReleaseInfo {
            version: version.to_string(),
            tag: format!("v{version}"),
            published_at: None,
            notes: String::new(),
            download_url: "https://github.com/owner/repo/releases/download/v0.2.0/update.zip"
                .to_string(),
            dmg_url: None,
            sha256: sha256_hex(bytes),
            size_bytes: Some(bytes.len() as u64),
        };

        // 1. Signed bundle with wrong CFBundleIdentifier is rejected.
        let wrong_id_src = tmp.path().join("wrong-id-src");
        fs::create_dir_all(&wrong_id_src).unwrap();
        let wrong_id_app = create_app_bundle_with_options(
            &wrong_id_src,
            "Agent Desk.app",
            "wrong",
            "com.evil.impostor",
            true,
        );
        let wrong_id_zip = tmp.path().join("wrong-id.zip");
        zip_app_bundle(&wrong_id_app, &wrong_id_zip);
        let wrong_id_bytes = fs::read(&wrong_id_zip).unwrap();
        let err = prepare_staged_update(
            &base_release("0.2.1", &wrong_id_bytes),
            &target_app,
            &updates_root,
            &MockTransport::with_archive(wrong_id_bytes),
            &|_| {},
        )
        .unwrap_err();
        assert!(
            matches!(&err, UpdateError::InvalidBundle(msg) if msg.contains("CFBundleIdentifier")),
            "expected CFBundleIdentifier InvalidBundle error, got {err:?}"
        );

        // 2. Corrupt Info.plist is rejected.
        let corrupt_src = tmp.path().join("corrupt-src");
        fs::create_dir_all(&corrupt_src).unwrap();
        let corrupt_app = create_app_bundle(&corrupt_src, "Agent Desk.app", "corrupt");
        fs::write(corrupt_app.join("Contents/Info.plist"), "<plist>broken").unwrap();
        let corrupt_zip = tmp.path().join("corrupt.zip");
        zip_app_bundle(&corrupt_app, &corrupt_zip);
        let corrupt_bytes = fs::read(&corrupt_zip).unwrap();
        let err = prepare_staged_update(
            &base_release("0.2.2", &corrupt_bytes),
            &target_app,
            &updates_root,
            &MockTransport::with_archive(corrupt_bytes),
            &|_| {},
        )
        .unwrap_err();
        assert!(
            matches!(err, UpdateError::InvalidBundle(_)),
            "expected InvalidBundle for corrupt Info.plist, got {err:?}"
        );

        // 3. Unsigned bundle with valid CFBundleIdentifier is rejected.
        let unsigned_src = tmp.path().join("unsigned-src");
        fs::create_dir_all(&unsigned_src).unwrap();
        let unsigned_app = create_app_bundle_with_options(
            &unsigned_src,
            "Agent Desk.app",
            "unsigned",
            EXPECTED_BUNDLE_ID,
            false,
        );
        let unsigned_zip = tmp.path().join("unsigned.zip");
        zip_app_bundle(&unsigned_app, &unsigned_zip);
        let unsigned_bytes = fs::read(&unsigned_zip).unwrap();
        let err = prepare_staged_update(
            &base_release("0.2.3", &unsigned_bytes),
            &target_app,
            &updates_root,
            &MockTransport::with_archive(unsigned_bytes),
            &|_| {},
        )
        .unwrap_err();
        assert!(
            matches!(&err, UpdateError::InvalidBundle(msg) if msg.contains("code signature")),
            "expected code signature InvalidBundle error, got {err:?}"
        );

        // 4. Signed bundle tampered with after signing is rejected.
        let tampered_src = tmp.path().join("tampered-src");
        fs::create_dir_all(&tampered_src).unwrap();
        let tampered_app = create_app_bundle(&tampered_src, "Agent Desk.app", "ok");
        fs::write(
            tampered_app.join("Contents/MacOS/agent-desk"),
            "#!/bin/sh\necho tampered\n",
        )
        .unwrap();
        let tampered_zip = tmp.path().join("tampered.zip");
        zip_app_bundle(&tampered_app, &tampered_zip);
        let tampered_bytes = fs::read(&tampered_zip).unwrap();
        let err = prepare_staged_update(
            &base_release("0.2.4", &tampered_bytes),
            &target_app,
            &updates_root,
            &MockTransport::with_archive(tampered_bytes),
            &|_| {},
        )
        .unwrap_err();
        assert!(
            matches!(&err, UpdateError::InvalidBundle(msg) if msg.contains("code signature")),
            "expected code signature InvalidBundle error for tampered bundle, got {err:?}"
        );
    }

    #[test]
    fn validate_staging_root_bounds_enforces_strict_nesting_and_non_ancestor() {
        let tmp = TempDir::new("staging-bounds");
        let updates_root = tmp.path().join("updates");
        let sibling_updates = tmp.path().join("updates-evil");
        let valid_stage = updates_root.join("staging-0.2.0-1");
        let evil_stage = sibling_updates.join("staging-0.2.0-1");
        let symlink_stage = updates_root.join("staging-symlink");
        fs::create_dir_all(&valid_stage).unwrap();
        fs::create_dir_all(&evil_stage).unwrap();
        symlink(&evil_stage, &symlink_stage).unwrap();

        let external_target = tmp.path().join("Applications/Agent Desk.app");
        assert!(
            validate_staging_root_bounds(&valid_stage, &updates_root, &external_target).is_ok()
        );

        // Equal to updates_root rejected.
        assert!(matches!(
            validate_staging_root_bounds(&updates_root, &updates_root, &external_target),
            Err(UpdateError::InvalidBundle(_))
        ));

        // Outside updates_root (even with matching string prefix) rejected.
        assert!(matches!(
            validate_staging_root_bounds(&evil_stage, &updates_root, &external_target),
            Err(UpdateError::InvalidBundle(_))
        ));

        // Symlink staging_root rejected.
        assert!(matches!(
            validate_staging_root_bounds(&symlink_stage, &updates_root, &external_target),
            Err(UpdateError::InvalidBundle(_))
        ));

        // Target nested inside staging_root (staging_root is ancestor of target) rejected.
        let nested_target = valid_stage.join("extracted/Agent Desk.app");
        assert!(matches!(
            validate_staging_root_bounds(&valid_stage, &updates_root, &nested_target),
            Err(UpdateError::InvalidBundle(_))
        ));

        // staging_root equal to target rejected.
        let app_stage = updates_root.join("Agent Desk.app");
        fs::create_dir_all(&app_stage).unwrap();
        assert!(matches!(
            validate_staging_root_bounds(&app_stage, &updates_root, &app_stage),
            Err(UpdateError::InvalidBundle(_))
        ));
    }

    #[test]
    fn apply_script_continues_past_post_swap_cleanup_failure() {
        let mut tmp = TempDir::new("apply-cleanup-warn");
        let apps_dir = tmp.path().join("Apps");
        fs::create_dir_all(&apps_dir).unwrap();
        let target_app = create_app_bundle(&apps_dir, "Agent Desk.app", "v1");
        let locked_dir = target_app.join("Contents/Resources/locked");
        fs::create_dir_all(&locked_dir).unwrap();
        fs::write(locked_dir.join("keep.txt"), "locked").unwrap();
        fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o555)).unwrap();
        tmp.restore_mode_on_drop(locked_dir, 0o755);
        tmp.restore_mode_on_drop(
            apps_dir.join("Agent Desk.app.update-backup/Contents/Resources/locked"),
            0o755,
        );

        let updates_root = tmp.path().join("updates");
        let staging_root = updates_root.join("staging-0.2.0-1");
        fs::create_dir_all(&staging_root).unwrap();
        let staged_app = create_app_bundle(&staging_root, "Agent Desk.app", "v2");

        let log_path = updates_root.join("last-update.log");
        let script_path = updates_root.join("apply.sh");
        let staged = StagedUpdate {
            version: "0.2.0".to_string(),
            staged_app_path: staged_app,
            target_app_path: target_app.clone(),
            staging_root,
        };

        let mut exited = Command::new("/usr/bin/true").spawn().unwrap();
        let dead_pid = exited.id();
        let _ = exited.wait().unwrap();

        let script = generate_apply_script(dead_pid, &staged, &log_path, false);
        fs::write(&script_path, script).unwrap();
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700)).unwrap();

        let status = Command::new("/bin/sh").arg(&script_path).status().unwrap();
        assert!(
            status.success(),
            "apply script should succeed even when post-swap backup cleanup fails"
        );
        let plist = fs::read_to_string(target_app.join("Contents/Info.plist")).unwrap();
        assert!(plist.contains("v2"), "expected v2 after swap, got: {plist}");
        let log_text = fs::read_to_string(&log_path).unwrap();
        assert!(
            log_text.contains("WARNING: failed to remove backup"),
            "expected backup removal warning in log, got: {log_text}"
        );
        assert!(
            log_text.contains("Update swap complete"),
            "expected completion line in log, got: {log_text}"
        );
    }
}
