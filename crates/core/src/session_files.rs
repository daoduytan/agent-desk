//! Session-scoped Markdown & code file discovery, containment, read/save with
//! SHA-256 optimistic concurrency, file-link parsing (`#L10-L20`), Markdown
//! semantic block splitting, and inline review prompt formatting.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::gitdiff::{collect_session_diff_scope, resolve_git_repo_root};
use crate::models::{ChatMessage, Session};
use crate::workspace::WorkspacePaths;
use crate::workspace_files::validate_attachment_workspace_root;

/// Maximum readable or writable session file size (2 MiB).
pub const MAX_SESSION_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum HTTP `PUT` save body size (2 MiB + 64 KiB JSON overhead).
pub const MAX_SESSION_FILE_SAVE_BODY_BYTES: usize = (2 << 20) + (64 << 10);
/// Maximum number of discovered session files returned by [`list_session_files`].
pub const MAX_DISCOVERED_SESSION_FILES: usize = 200;
/// Maximum directory depth walked inside a session's brain artifact directory.
pub const MAX_BRAIN_MARKDOWN_DEPTH: usize = 4;

const MAX_SYMLINK_DEPTH: usize = 40;
const MAX_BLOCK_EXCERPT_CHARS: usize = 180;
const MAX_REVIEW_QUOTE_CHARS: usize = 240;

static SAVE_MUTEX: Mutex<()> = Mutex::new(());
static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Scope where a session file resides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionFileScope {
    Workspace,
    Artifact,
}

/// Logical kind of a session file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionFileKind {
    Markdown,
    Code,
}

impl SessionFileKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Code => "code",
        }
    }
}

/// One discovered file entry associated with a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionFileEntry {
    pub path: String,
    pub display_path: String,
    pub agent_path: String,
    pub name: String,
    pub scope: SessionFileScope,
    pub kind: SessionFileKind,
    pub language: String,
    pub read_only: bool,
    pub exists: bool,
    pub size_bytes: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(skip)]
    pub updated_at_ms: i64,
    pub touched_by_tool: bool,
    pub mentioned_in_chat: bool,
}

/// Response payload for `GET /api/sessions/{id}/markdown`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionFileListResponse {
    pub session_id: String,
    pub files: Vec<SessionFileEntry>,
}

/// Response payload for `GET /api/sessions/{id}/markdown/file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionFileContentResponse {
    pub session_id: String,
    pub path: String,
    pub display_path: String,
    pub agent_path: String,
    pub name: String,
    pub scope: SessionFileScope,
    pub kind: SessionFileKind,
    pub language: String,
    pub read_only: bool,
    pub content: String,
    pub hash: String,
    pub size_bytes: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    pub exists: bool,
}

/// Request payload for `PUT /api/sessions/{id}/markdown/file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveSessionFileRequest {
    pub path: String,
    pub content: String,
    #[serde(default)]
    pub expected_hash: String,
    #[serde(default)]
    pub force: bool,
}

/// Response payload for `PUT /api/sessions/{id}/markdown/file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveSessionFileResponse {
    pub ok: bool,
    pub path: String,
    pub hash: String,
    pub size_bytes: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// Domain errors returned by session file operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionFileError {
    InvalidPath(String),
    UnsupportedExt(String),
    Forbidden(String),
    NotFound(String),
    TooLarge(String),
    Binary(String),
    Conflict {
        current: Box<SessionFileContentResponse>,
    },
    Io(String),
}

impl fmt::Display for SessionFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath(msg)
            | Self::UnsupportedExt(msg)
            | Self::Forbidden(msg)
            | Self::NotFound(msg)
            | Self::TooLarge(msg)
            | Self::Binary(msg)
            | Self::Io(msg) => write!(f, "{msg}"),
            Self::Conflict { .. } => write!(f, "markdown file was modified on disk"),
        }
    }
}

impl std::error::Error for SessionFileError {}

/// Execution context passed to [`list_session_files`], [`read_session_file`],
/// and [`save_session_file`].
pub struct SessionFileContext<'a> {
    pub paths: &'a WorkspacePaths,
    pub session: &'a Session,
    pub messages: &'a [ChatMessage],
    pub allowed_workspace_roots: Option<&'a [PathBuf]>,
    pub home_dir: Option<&'a Path>,
}

/// Parsed local/artifact file link target with optional 1-based line or range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSessionFileHref {
    pub path: String,
    pub line: Option<usize>,
    pub end_line: Option<usize>,
    pub kind: SessionFileKind,
}

/// Semantic review block inside a Markdown document with exact 1-based line spans.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkdownReviewBlock {
    pub id: String,
    pub start_line: usize,
    pub end_line: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<String>,
    pub raw_markdown: String,
    pub plain_excerpt: String,
}

/// One inline review comment anchored to a Markdown block or code line range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewComment {
    pub id: String,
    pub file_path: String,
    pub start_line: usize,
    pub end_line: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<String>,
    pub quote: String,
    pub body: String,
    pub created_at: i64,
}

fn has_control_chars(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7f)
}

fn base_file_name(path: &str) -> &str {
    let normalized = path.trim();
    normalized
        .rsplit(['/', '\\'])
        .find(|seg| !seg.is_empty())
        .unwrap_or("")
}

fn file_ext_lower(path: &str) -> Option<String> {
    let base = base_file_name(path);
    let dot = base.rfind('.')?;
    if dot == 0 || dot + 1 >= base.len() {
        return None;
    }
    Some(base[dot..].to_ascii_lowercase())
}

/// Returns `true` when `path` points to a `.md` or `.markdown` file (case-insensitive).
pub fn is_markdown_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || has_control_chars(trimmed)
        || trimmed.ends_with('/')
        || trimmed.ends_with('\\')
    {
        return false;
    }
    matches!(file_ext_lower(trimmed).as_deref(), Some(".md" | ".markdown"))
}

fn clean_posix_slashes(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    let is_abs = replaced.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if let Some(&last) = parts.last() {
                    if last != ".." {
                        parts.pop();
                    } else if !is_abs {
                        parts.push("..");
                    }
                } else if !is_abs {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if is_abs {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

fn has_git_dir_segment(path: &str) -> bool {
    let cleaned = clean_posix_slashes(path);
    cleaned
        .split('/')
        .any(|seg| seg.eq_ignore_ascii_case(".git"))
}

/// Returns `true` for `.git/` paths, `.env` secrets, SSH keys, and private key stores.
pub fn is_secret_workspace_file(path: &str) -> bool {
    if has_git_dir_segment(path) {
        return true;
    }
    let cleaned = clean_posix_slashes(path);
    let base = base_file_name(&cleaned).to_ascii_lowercase();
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
    matches!(
        file_ext_lower(&base).as_deref(),
        Some(".pem" | ".key" | ".p12" | ".pfx" | ".jks" | ".keystore" | ".kdbx")
    )
}

/// Returns `true` for known binary extensions matching Go's `knownBinaryExtensions`.
pub fn is_known_binary_ext(path: &str) -> bool {
    matches!(
        file_ext_lower(path).as_deref(),
        Some(
            ".png"
                | ".jpg"
                | ".jpeg"
                | ".gif"
                | ".webp"
                | ".ico"
                | ".bmp"
                | ".tiff"
                | ".tif"
                | ".avif"
                | ".heic"
                | ".pdf"
                | ".zip"
                | ".tar"
                | ".gz"
                | ".tgz"
                | ".bz2"
                | ".xz"
                | ".7z"
                | ".rar"
                | ".wasm"
                | ".exe"
                | ".dll"
                | ".so"
                | ".dylib"
                | ".bin"
                | ".o"
                | ".a"
                | ".class"
                | ".jar"
                | ".db"
                | ".sqlite"
                | ".sqlite3"
                | ".woff"
                | ".woff2"
                | ".ttf"
                | ".otf"
                | ".eot"
                | ".mp3"
                | ".mp4"
                | ".mov"
                | ".avi"
                | ".mkv"
                | ".wav"
                | ".flac"
                | ".ogg"
                | ".webm"
        )
    )
}

/// Returns `true` for supported non-Markdown code, config, or text files.
pub fn is_supported_code_or_text_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || has_control_chars(trimmed)
        || trimmed.ends_with('/')
        || trimmed.ends_with('\\')
    {
        return false;
    }
    if is_markdown_path(trimmed) || is_secret_workspace_file(trimmed) {
        return false;
    }
    let base = base_file_name(trimmed).to_ascii_lowercase();
    if base.is_empty() || base == "." || base == ".." {
        return false;
    }
    if matches!(
        base.as_str(),
        "makefile"
            | "gnumakefile"
            | "dockerfile"
            | "justfile"
            | "procfile"
            | "jenkinsfile"
            | "gemfile"
            | "rakefile"
            | "vagrantfile"
            | "license"
            | "readme"
            | "changelog"
            | ".gitignore"
            | ".gitattributes"
            | ".editorconfig"
            | ".dockerignore"
            | ".prettierrc"
            | ".eslintrc"
            | ".env.example"
            | ".env.sample"
            | ".env.template"
    ) || base.starts_with("dockerfile.")
    {
        return true;
    }

    matches!(
        file_ext_lower(&base).as_deref(),
        Some(
            ".go"
                | ".ts"
                | ".mts"
                | ".cts"
                | ".tsx"
                | ".js"
                | ".mjs"
                | ".cjs"
                | ".jsx"
                | ".py"
                | ".pyi"
                | ".rs"
                | ".java"
                | ".kt"
                | ".kts"
                | ".swift"
                | ".c"
                | ".h"
                | ".cpp"
                | ".cc"
                | ".cxx"
                | ".hpp"
                | ".hh"
                | ".hxx"
                | ".cs"
                | ".rb"
                | ".php"
                | ".sh"
                | ".bash"
                | ".zsh"
                | ".fish"
                | ".sql"
                | ".html"
                | ".htm"
                | ".css"
                | ".scss"
                | ".less"
                | ".json"
                | ".jsonc"
                | ".yaml"
                | ".yml"
                | ".toml"
                | ".xml"
                | ".svg"
                | ".proto"
                | ".graphql"
                | ".gql"
                | ".dockerfile"
                | ".mk"
                | ".vue"
                | ".svelte"
                | ".astro"
                | ".prisma"
                | ".tf"
                | ".tfvars"
                | ".ini"
                | ".cfg"
                | ".conf"
                | ".txt"
                | ".log"
                | ".csv"
                | ".tsv"
                | ".diff"
                | ".patch"
                | ".mod"
                | ".sum"
                | ".lock"
                | ".gradle"
                | ".properties"
                | ".scala"
                | ".clj"
                | ".cljs"
                | ".ex"
                | ".exs"
                | ".erl"
                | ".hrl"
                | ".hs"
                | ".ml"
                | ".mli"
                | ".lua"
                | ".r"
                | ".pl"
                | ".pm"
                | ".dart"
                | ".zig"
                | ".nim"
                | ".v"
                | ".sol"
                | ".groovy"
                | ".mdx"
                | ".rst"
                | ".tex"
                | ".ps1"
                | ".bat"
                | ".cmd"
                | ".cmake"
                | ".nix"
                | ".hcl"
        )
    )
}

/// Returns `true` when `path` is a supported Markdown or code/text file and not a secret.
pub fn is_supported_session_file_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || has_control_chars(trimmed)
        || trimmed.ends_with('/')
        || trimmed.ends_with('\\')
        || is_secret_workspace_file(trimmed)
    {
        return false;
    }
    is_markdown_path(trimmed) || is_supported_code_or_text_path(trimmed)
}

fn detect_code_language(path: &str) -> &'static str {
    let base = base_file_name(path).to_ascii_lowercase();
    if base == "makefile" || base == "gnumakefile" {
        return "makefile";
    }
    if base == "dockerfile" || base.starts_with("dockerfile.") {
        return "dockerfile";
    }
    if matches!(base.as_str(), "gemfile" | "rakefile" | "vagrantfile") {
        return "ruby";
    }
    if base == "jenkinsfile" {
        return "groovy";
    }

    match file_ext_lower(&base).as_deref() {
        Some(".go") => "go",
        Some(".ts" | ".mts" | ".cts") => "typescript",
        Some(".tsx") => "tsx",
        Some(".js" | ".mjs" | ".cjs") => "javascript",
        Some(".jsx") => "jsx",
        Some(".py" | ".pyi") => "python",
        Some(".rs") => "rust",
        Some(".java") => "java",
        Some(".kt" | ".kts") => "kotlin",
        Some(".swift") => "swift",
        Some(".c" | ".h") => "c",
        Some(".cpp" | ".cc" | ".cxx" | ".hpp" | ".hh" | ".hxx") => "cpp",
        Some(".cs") => "csharp",
        Some(".rb") => "ruby",
        Some(".php") => "php",
        Some(".sh" | ".bash" | ".zsh" | ".fish") => "shell",
        Some(".sql") => "sql",
        Some(".html" | ".htm") => "html",
        Some(".css") => "css",
        Some(".scss") => "scss",
        Some(".less") => "less",
        Some(".json" | ".jsonc") => "json",
        Some(".yaml" | ".yml") => "yaml",
        Some(".toml") => "toml",
        Some(".xml" | ".svg") => "xml",
        Some(".proto") => "protobuf",
        Some(".graphql" | ".gql") => "graphql",
        Some(".dockerfile") => "dockerfile",
        Some(".mk") => "makefile",
        Some(".vue") => "vue",
        Some(".svelte") => "svelte",
        Some(".astro") => "astro",
        Some(".prisma") => "prisma",
        Some(".tf" | ".tfvars") => "terraform",
        Some(".ini" | ".cfg" | ".conf") => "ini",
        _ => "text",
    }
}

/// Classifies a path into `(SessionFileKind, language_id)`.
pub fn classify_session_file(path: &str) -> (SessionFileKind, &'static str) {
    if is_markdown_path(path) {
        (SessionFileKind::Markdown, "markdown")
    } else {
        (SessionFileKind::Code, detect_code_language(path))
    }
}

/// Formats a backend language identifier (or file path fallback) into a clean display label.
pub fn format_language_label(language: Option<&str>, path: Option<&str>) -> &'static str {
    let lang = language
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let resolved = lang
        .as_deref()
        .or_else(|| path.map(|p| classify_session_file(p).1));
    match resolved {
        Some("markdown" | "md") => "Markdown",
        Some("go") => "Go",
        Some("typescript" | "ts") => "TypeScript",
        Some("tsx") => "TSX",
        Some("javascript" | "js") => "JavaScript",
        Some("jsx") => "JSX",
        Some("python" | "py") => "Python",
        Some("rust" | "rs") => "Rust",
        Some("java") => "Java",
        Some("kotlin" | "kt") => "Kotlin",
        Some("swift") => "Swift",
        Some("c") => "C",
        Some("cpp" | "c++") => "C++",
        Some("csharp" | "cs") => "C#",
        Some("ruby" | "rb") => "Ruby",
        Some("php") => "PHP",
        Some("shell" | "sh" | "bash" | "zsh" | "fish") => "Shell",
        Some("sql") => "SQL",
        Some("html") => "HTML",
        Some("css") => "CSS",
        Some("scss") => "SCSS",
        Some("less") => "Less",
        Some("json") => "JSON",
        Some("yaml" | "yml") => "YAML",
        Some("toml") => "TOML",
        Some("xml") => "XML",
        Some("protobuf" | "proto") => "Protobuf",
        Some("graphql") => "GraphQL",
        Some("dockerfile") => "Dockerfile",
        Some("makefile") => "Makefile",
        Some("vue") => "Vue",
        Some("svelte") => "Svelte",
        Some("astro") => "Astro",
        Some("prisma") => "Prisma",
        Some("terraform" | "tf") => "Terraform",
        Some("ini") => "INI",
        Some("text" | "txt") => "Text",
        _ => "Code",
    }
}

fn has_url_scheme(s: &str) -> bool {
    let bytes = s.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    for &b in &bytes[1..] {
        if b == b':' {
            return true;
        }
        if !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-' | b' ' | b'\t')) {
            return false;
        }
    }
    false
}

fn has_disallowed_target_prefix(target: &str) -> bool {
    target.starts_with("//") || has_url_scheme(target)
}

fn normalize_line_range(
    raw_line: Option<usize>,
    raw_end_line: Option<usize>,
) -> (Option<usize>, Option<usize>) {
    let Some(mut start) = raw_line.filter(|&n| n >= 1) else {
        return (None, None);
    };
    if let Some(mut end) = raw_end_line.filter(|&n| n >= 1) {
        if end < start {
            std::mem::swap(&mut start, &mut end);
        }
        if end > start {
            return (Some(start), Some(end));
        }
    }
    (Some(start), None)
}

fn parse_line_range_fragment(raw_fragment: &str) -> (Option<usize>, Option<usize>) {
    let frag = raw_fragment.trim();
    if frag.len() < 2 {
        return (None, None);
    }
    let bytes = frag.as_bytes();
    if !matches!(bytes[0], b'L' | b'l') {
        return (None, None);
    }
    let rest = &frag[1..];
    if let Some((a, b)) = rest.split_once('-') {
        if a.is_empty() || !a.bytes().all(|c| c.is_ascii_digit()) {
            return (None, None);
        }
        let b_digits = b
            .strip_prefix('L')
            .or_else(|| b.strip_prefix('l'))
            .unwrap_or(b);
        if b_digits.is_empty() || !b_digits.bytes().all(|c| c.is_ascii_digit()) {
            return (None, None);
        }
        let start = a.parse::<usize>().ok();
        let end = b_digits.parse::<usize>().ok();
        normalize_line_range(start, end)
    } else {
        if !rest.bytes().all(|c| c.is_ascii_digit()) {
            return (None, None);
        }
        let start = rest.parse::<usize>().ok();
        normalize_line_range(start, None)
    }
}

fn percent_decode_utf8(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Parses a Markdown link href into a supported local/artifact session file target
/// with optional 1-based line or line range (`#L10`, `#L10-L20`, `#L10-20`).
pub fn parse_session_file_href(href: &str) -> Option<ParsedSessionFileHref> {
    let trimmed = href.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || has_control_chars(trimmed) {
        return None;
    }

    let (raw_target, raw_fragment) = match trimmed.find('#') {
        Some(idx) => (trimmed[..idx].trim(), &trimmed[idx + 1..]),
        None => (trimmed, ""),
    };
    if raw_target.is_empty() {
        return None;
    }

    let (line, end_line) = parse_line_range_fragment(raw_fragment);

    if raw_target.len() >= 7 && raw_target[..7].eq_ignore_ascii_case("file://") {
        let parsed = Url::parse(raw_target).ok()?;
        if parsed.scheme() != "file" || parsed.query().is_some() {
            return None;
        }
        if let Some(host) = parsed.host_str()
            && !host.is_empty()
            && !host.eq_ignore_ascii_case("localhost")
        {
            return None;
        }
        let decoded_path = percent_decode_utf8(parsed.path());
        if decoded_path.is_empty()
            || has_control_chars(&decoded_path)
            || has_disallowed_target_prefix(&decoded_path)
            || !is_supported_session_file_path(&decoded_path)
        {
            return None;
        }
        let kind = if is_markdown_path(&decoded_path) {
            SessionFileKind::Markdown
        } else {
            SessionFileKind::Code
        };
        return Some(ParsedSessionFileHref {
            path: decoded_path,
            line,
            end_line,
            kind,
        });
    }

    if has_disallowed_target_prefix(raw_target) || raw_target.contains('?') {
        return None;
    }

    let decoded = percent_decode_utf8(raw_target);
    let decoded = decoded.trim();
    if decoded.is_empty()
        || has_control_chars(decoded)
        || has_disallowed_target_prefix(decoded)
        || decoded.contains('?')
        || !is_supported_session_file_path(decoded)
    {
        return None;
    }

    let kind = if is_markdown_path(decoded) {
        SessionFileKind::Markdown
    } else {
        SessionFileKind::Code
    };
    Some(ParsedSessionFileHref {
        path: decoded.to_string(),
        line,
        end_line,
        kind,
    })
}

fn truncate_with_ellipsis(text: &str, max_chars: usize) -> String {
    let char_count = text.chars().count();
    if char_count <= max_chars {
        return text.to_string();
    }
    if max_chars <= 1 {
        return text.chars().take(max_chars).collect();
    }
    let prefix: String = text.chars().take(max_chars - 1).collect();
    format!("{}…", prefix.trim_end())
}

fn build_plain_excerpt(raw_markdown: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    for line in raw_markdown.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            continue;
        }
        let stripped = t
            .trim_start_matches('#')
            .trim_start_matches('>')
            .trim_start();
        let stripped = strip_list_marker(stripped).unwrap_or(stripped);
        let cleaned = strip_inline_md_for_excerpt(stripped);
        if !cleaned.is_empty() {
            parts.push(cleaned);
        }
    }
    let joined = parts.join(" ");
    let collapsed: String = joined.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_with_ellipsis(&collapsed, MAX_BLOCK_EXCERPT_CHARS)
}

fn strip_list_marker(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    if bytes.len() >= 2 && matches!(bytes[0], b'-' | b'*' | b'+') && bytes[1].is_ascii_whitespace() {
        return Some(line[2..].trim_start());
    }
    let mut digits = 0;
    while digits < bytes.len() && digits < 9 && bytes[digits].is_ascii_digit() {
        digits += 1;
    }
    if digits > 0
        && digits + 1 < bytes.len()
        && matches!(bytes[digits], b'.' | b')')
        && bytes[digits + 1].is_ascii_whitespace()
    {
        return Some(line[digits + 2..].trim_start());
    }
    None
}

fn strip_inline_md_for_excerpt(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '['
            && let Some(mid) = (i + 1..chars.len()).find(|&j| chars[j] == ']')
            && mid + 1 < chars.len()
            && chars[mid + 1] == '('
            && let Some(end) = (mid + 2..chars.len()).find(|&j| chars[j] == ')')
        {
            for &c in &chars[i + 1..mid] {
                if c != '`' && c != '*' {
                    out.push(c);
                }
            }
            i = end + 1;
            continue;
        }
        if chars[i] != '`' && chars[i] != '*' {
            out.push(chars[i]);
        }
        i += 1;
    }
    out
}

fn parse_fence_open(line: &str) -> Option<(char, usize)> {
    let trimmed = strip_up_to_3_spaces(line)?;
    let ch = trimmed.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let len = trimmed.chars().take_while(|&c| c == ch).count();
    if len < 3 {
        return None;
    }
    let info = &trimmed[len..];
    if ch == '`' && info.contains('`') {
        return None;
    }
    Some((ch, len))
}

fn is_fence_close(line: &str, fence: (char, usize)) -> bool {
    let Some(trimmed) = strip_up_to_3_spaces(line) else {
        return false;
    };
    let len = trimmed.chars().take_while(|&c| c == fence.0).count();
    len >= fence.1 && trimmed[len..].trim().is_empty()
}

fn strip_up_to_3_spaces(line: &str) -> Option<&str> {
    let spaces = line.bytes().take_while(|&b| b == b' ').count();
    if spaces > 3 {
        None
    } else {
        Some(&line[spaces..])
    }
}

fn is_atx_heading(line: &str) -> bool {
    let Some(t) = strip_up_to_3_spaces(line) else {
        return false;
    };
    let hashes = t.bytes().take_while(|&b| b == b'#').count();
    (1..=6).contains(&hashes)
        && t.as_bytes()
            .get(hashes)
            .is_some_and(|b| b.is_ascii_whitespace())
        && !t[hashes..].trim().is_empty()
}

fn normalize_heading_text(line: &str) -> String {
    let trimmed = line.trim();
    let stripped = trimmed.trim_end_matches('#');
    if stripped.len() < trimmed.len() && stripped.ends_with(char::is_whitespace) {
        stripped.trim().to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_thematic_break(line: &str) -> bool {
    let Some(t) = strip_up_to_3_spaces(line) else {
        return false;
    };
    let compact: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && (compact.chars().all(|c| c == '*')
            || compact.chars().all(|c| c == '-')
            || compact.chars().all(|c| c == '_'))
}

fn is_blockquote_line(line: &str) -> bool {
    strip_up_to_3_spaces(line).is_some_and(|t| t.starts_with('>'))
}

fn is_list_item_line(line: &str) -> bool {
    strip_up_to_3_spaces(line).is_some_and(|t| strip_list_marker(t).is_some())
}

fn is_table_separator_line(line: &str) -> bool {
    let Some(t) = strip_up_to_3_spaces(line) else {
        return false;
    };
    let trimmed = t.trim().trim_start_matches('|').trim_end_matches('|');
    if trimmed.is_empty() {
        return false;
    }
    trimmed.split('|').all(|cell| {
        let c = cell.trim();
        let inner = c
            .strip_prefix(':')
            .unwrap_or(c)
            .strip_suffix(':')
            .unwrap_or(c);
        inner.len() >= 3 && inner.bytes().all(|b| b == b'-')
    })
}

fn is_table_start(lines: &[&str], idx: usize) -> bool {
    let line = lines[idx];
    if !line.contains('|') {
        return false;
    }
    if strip_up_to_3_spaces(line).is_some_and(|t| t.starts_with('|')) {
        return true;
    }
    lines
        .get(idx + 1)
        .is_some_and(|next| is_table_separator_line(next))
}

fn is_block_boundary(lines: &[&str], idx: usize) -> bool {
    let line = lines[idx];
    line.trim().is_empty()
        || parse_fence_open(line).is_some()
        || is_atx_heading(line)
        || is_blockquote_line(line)
        || is_list_item_line(line)
        || is_thematic_break(line)
        || is_table_start(lines, idx)
}

/// Splits a Markdown document into semantic review blocks with exact 1-based line spans
/// and nearest preceding heading context.
pub fn split_markdown_blocks_with_lines(content: &str) -> Vec<MarkdownReviewBlock> {
    if content.trim().is_empty() {
        return Vec::new();
    }
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut blocks: Vec<MarkdownReviewBlock> = Vec::new();
    let mut current_heading: Option<String> = None;
    let mut i = 0;

    let push_block =
        |blocks: &mut Vec<MarkdownReviewBlock>, start_idx: usize, end_idx: usize, heading: &Option<String>| {
            let start_line = start_idx + 1;
            let end_line = end_idx + 1;
            let raw_markdown = lines[start_idx..=end_idx].join("\n");
            let plain_excerpt = build_plain_excerpt(&raw_markdown);
            blocks.push(MarkdownReviewBlock {
                id: format!("block-{start_line}-{end_line}"),
                start_line,
                end_line,
                heading: heading.clone(),
                raw_markdown,
                plain_excerpt,
            });
        };

    // Optional YAML frontmatter
    if lines.first().is_some_and(|l| l.trim() == "---")
        && let Some(close_idx) = (1..lines.len()).find(|&j| {
            let t = lines[j].trim();
            t == "---" || t == "..."
        })
    {
        push_block(&mut blocks, 0, close_idx, &None);
        i = close_idx + 1;
    }

    while i < lines.len() {
        let line = lines[i];
        if line.trim().is_empty() {
            i += 1;
            continue;
        }

        if let Some(fence) = parse_fence_open(line) {
            let mut end_idx = i;
            while end_idx + 1 < lines.len() {
                end_idx += 1;
                if is_fence_close(lines[end_idx], fence) {
                    break;
                }
            }
            push_block(&mut blocks, i, end_idx, &current_heading);
            i = end_idx + 1;
            continue;
        }

        if is_atx_heading(line) {
            current_heading = Some(normalize_heading_text(line));
            push_block(&mut blocks, i, i, &current_heading);
            i += 1;
            continue;
        }

        if is_thematic_break(line) {
            push_block(&mut blocks, i, i, &current_heading);
            i += 1;
            continue;
        }

        if is_table_start(&lines, i) {
            let mut end_idx = i;
            while end_idx + 1 < lines.len() {
                let next = lines[end_idx + 1];
                if next.trim().is_empty()
                    || parse_fence_open(next).is_some()
                    || is_atx_heading(next)
                    || !next.contains('|')
                {
                    break;
                }
                end_idx += 1;
            }
            push_block(&mut blocks, i, end_idx, &current_heading);
            i = end_idx + 1;
            continue;
        }

        if is_blockquote_line(line) {
            let mut end_idx = i;
            while end_idx + 1 < lines.len() {
                let next = lines[end_idx + 1];
                if next.trim().is_empty() {
                    break;
                }
                if !is_blockquote_line(next) && is_block_boundary(&lines, end_idx + 1) {
                    break;
                }
                end_idx += 1;
            }
            push_block(&mut blocks, i, end_idx, &current_heading);
            i = end_idx + 1;
            continue;
        }

        if is_list_item_line(line) {
            let mut end_idx = i;
            while end_idx + 1 < lines.len() {
                let next = lines[end_idx + 1];
                if next.trim().is_empty() {
                    break;
                }
                let indented = next.starts_with("  ") || next.starts_with('\t');
                if !is_list_item_line(next) && !indented && is_block_boundary(&lines, end_idx + 1) {
                    break;
                }
                end_idx += 1;
            }
            push_block(&mut blocks, i, end_idx, &current_heading);
            i = end_idx + 1;
            continue;
        }

        let mut end_idx = i;
        while end_idx + 1 < lines.len() && !is_block_boundary(&lines, end_idx + 1) {
            end_idx += 1;
        }
        push_block(&mut blocks, i, end_idx, &current_heading);
        i = end_idx + 1;
    }

    blocks
}

fn format_line_label(start_line: usize, end_line: usize) -> String {
    if end_line > start_line {
        format!("Lines {start_line}–{end_line}")
    } else {
        format!("Line {start_line}")
    }
}

fn format_blockquote_snippet(quote: &str) -> String {
    let normalized = quote.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let capped = truncate_with_ellipsis(trimmed, MAX_REVIEW_QUOTE_CHARS);
    capped
        .lines()
        .map(|l| format!("> {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Formats inline review comments and an optional overall note into a structured prompt
/// identical to `../agent-manager/web/src/lib/markdownReview.ts`.
pub fn format_review_prompt(
    agent_path: &str,
    comments: &[ReviewComment],
    overall_note: Option<&str>,
) -> String {
    let clean_note = overall_note.map(str::trim).unwrap_or("");
    if comments.is_empty() && clean_note.is_empty() {
        return String::new();
    }
    let target = if agent_path.trim().is_empty() {
        "document.md"
    } else {
        agent_path.trim()
    };
    let mut sections: Vec<String> = vec![format!(
        "Please address the following review comments on `{target}`:"
    )];

    for (idx, comment) in comments.iter().enumerate() {
        let line_label = format_line_label(comment.start_line, comment.end_line);
        let heading_suffix = comment
            .heading
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(|h| format!(" ({h})"))
            .unwrap_or_default();
        let mut item_lines = vec![format!("{}. **{line_label}**{heading_suffix}", idx + 1)];
        let quote_block = format_blockquote_snippet(&comment.quote);
        if !quote_block.is_empty() {
            item_lines.push(quote_block);
        }
        let body = comment.body.trim();
        if !body.is_empty() {
            item_lines.push(body.to_string());
        }
        sections.push(item_lines.join("\n"));
    }

    if !clean_note.is_empty() {
        sections.push(format!("Overall note: {clean_note}"));
    }

    sections.join("\n\n")
}

// ---------------------------------------------------------------------------
// Containment, root resolution, read/save, and 3-source session discovery
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct AllowedRoot {
    root_dir: PathBuf,
    scope: SessionFileScope,
    is_primary_ws: bool,
    subagent_id: Option<String>,
    root_exists: bool,
}

#[derive(Debug, Clone)]
struct ResolvedTarget {
    abs_path: PathBuf,
    canonical_path: String,
    display_path: String,
    agent_path: String,
    name: String,
    scope: SessionFileScope,
    kind: SessionFileKind,
    language: String,
    read_only: bool,
    exists: bool,
}

fn is_safe_session_segment(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains('\0')
}

fn is_system_generated_rel_path(rel_slash: &str) -> bool {
    clean_posix_slashes(rel_slash)
        .split('/')
        .any(|seg| seg.eq_ignore_ascii_case(".system_generated"))
}

fn is_path_within_root(root: &Path, candidate: &Path) -> bool {
    candidate == root || candidate.starts_with(root)
}

fn clean_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.is_absolute() {
                    out.push("..");
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

fn effective_home_dir(home_override: Option<&Path>) -> Option<PathBuf> {
    if let Some(h) = home_override
        && !h.as_os_str().is_empty()
    {
        return Some(h.to_path_buf());
    }
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(val) = std::env::var(var)
            && !val.trim().is_empty()
        {
            return Some(PathBuf::from(val.trim()));
        }
    }
    None
}

fn is_sensitive_home_path(resolved_path: &Path, home_override: Option<&Path>) -> bool {
    let Some(home) = effective_home_dir(home_override) else {
        return false;
    };
    let resolved_home = fs::canonicalize(&home).unwrap_or_else(|_| clean_lexical_path(&home));
    let cleaned = clean_lexical_path(resolved_path);
    let Ok(rel) = cleaned.strip_prefix(&resolved_home) else {
        return false;
    };
    let rel_slash = path_to_slash(rel).to_ascii_lowercase();
    if rel_slash.is_empty() || rel_slash == "." {
        return false;
    }
    const SENSITIVE: [&str; 4] = [".ssh", ".gnupg", ".agent-manager", "library/keychains"];
    SENSITIVE
        .iter()
        .any(|sub| rel_slash == *sub || rel_slash.starts_with(&format!("{sub}/")))
}

fn path_to_slash(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn validate_session_target_path(
    scope: SessionFileScope,
    requested_path: &str,
    resolved_path: &str,
    markdown_only: bool,
) -> Result<(), SessionFileError> {
    if markdown_only {
        if !is_markdown_path(requested_path)
            || (!resolved_path.is_empty() && !is_markdown_path(resolved_path))
        {
            return Err(SessionFileError::UnsupportedExt(
                "unsupported file extension: only .md and .markdown files are allowed".to_string(),
            ));
        }
        if scope == SessionFileScope::Workspace
            && (is_secret_workspace_file(requested_path)
                || (!resolved_path.is_empty() && is_secret_workspace_file(resolved_path)))
        {
            return Err(SessionFileError::Forbidden(
                "access to file is forbidden".to_string(),
            ));
        }
        return Ok(());
    }

    if scope == SessionFileScope::Artifact {
        if !is_markdown_path(requested_path)
            || (!resolved_path.is_empty() && !is_markdown_path(resolved_path))
        {
            return Err(SessionFileError::Forbidden(
                "only markdown artifacts are accessible".to_string(),
            ));
        }
        return Ok(());
    }

    if is_secret_workspace_file(requested_path)
        || (!resolved_path.is_empty() && is_secret_workspace_file(resolved_path))
    {
        return Err(SessionFileError::Forbidden(
            "access to secret or .git file is forbidden".to_string(),
        ));
    }
    if is_known_binary_ext(requested_path)
        || (!resolved_path.is_empty() && is_known_binary_ext(resolved_path))
    {
        return Err(SessionFileError::Binary(
            "file contains binary content".to_string(),
        ));
    }
    Ok(())
}

fn normalize_incoming_path(raw: &str) -> Result<String, SessionFileError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(SessionFileError::InvalidPath(
            "invalid file path".to_string(),
        ));
    }

    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("file://") {
        let no_frag = trimmed.split('#').next().unwrap_or(trimmed);
        let parsed = Url::parse(no_frag)
            .map_err(|_| SessionFileError::InvalidPath("invalid file URL".to_string()))?;
        if parsed.scheme() != "file" || parsed.query().is_some() {
            return Err(SessionFileError::InvalidPath(
                "invalid file URL".to_string(),
            ));
        }
        if let Some(host) = parsed.host_str()
            && !host.is_empty()
            && !host.eq_ignore_ascii_case("localhost")
        {
            return Err(SessionFileError::InvalidPath(
                "non-local file URL is not allowed".to_string(),
            ));
        }
        let decoded = percent_decode_utf8(parsed.path());
        if decoded.is_empty() || decoded.contains('\0') {
            return Err(SessionFileError::InvalidPath(
                "invalid file URL path".to_string(),
            ));
        }
        return Ok(decoded);
    }

    let lower = trimmed.to_ascii_lowercase();
    if trimmed.contains("://")
        || lower.starts_with("mailto:")
        || lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
    {
        return Err(SessionFileError::InvalidPath(
            "URL scheme is not a local file path".to_string(),
        ));
    }

    let no_frag = trimmed.split('#').next().unwrap_or(trimmed);
    if no_frag.is_empty() || no_frag.contains('\0') {
        return Err(SessionFileError::InvalidPath(
            "invalid file path".to_string(),
        ));
    }
    Ok(no_frag.to_string())
}

fn resolve_path_via_nearest_ancestor(target: &Path, depth: usize) -> Result<PathBuf, SessionFileError> {
    if depth > MAX_SYMLINK_DEPTH {
        return Err(SessionFileError::Forbidden(
            "symlink depth exceeded".to_string(),
        ));
    }
    let mut cur = clean_lexical_path(target);
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    if let Ok(resolved) = fs::canonicalize(&cur) {
                        let mut out = clean_lexical_path(&resolved);
                        for seg in tail.iter().rev() {
                            out.push(seg);
                        }
                        return Ok(clean_lexical_path(&out));
                    }
                    let link_target = fs::read_link(&cur).map_err(|_| {
                        SessionFileError::Forbidden("cannot read symlink".to_string())
                    })?;
                    let mut next = if link_target.is_absolute() {
                        link_target
                    } else {
                        let parent = cur.parent().ok_or_else(|| {
                            SessionFileError::Forbidden("invalid symlink parent".to_string())
                        })?;
                        let eval_parent = fs::canonicalize(parent).map_err(|_| {
                            SessionFileError::Forbidden("cannot resolve symlink parent".to_string())
                        })?;
                        eval_parent.join(link_target)
                    };
                    for seg in tail.iter().rev() {
                        next.push(seg);
                    }
                    return resolve_path_via_nearest_ancestor(&next, depth + 1);
                }
                let eval_anc = fs::canonicalize(&cur).map_err(|_| {
                    SessionFileError::Forbidden("cannot resolve ancestor".to_string())
                })?;
                let mut out = clean_lexical_path(&eval_anc);
                for seg in tail.iter().rev() {
                    out.push(seg);
                }
                return Ok(clean_lexical_path(&out));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let Some(name) = cur.file_name().map(std::ffi::OsStr::to_os_string) else {
                    return Err(SessionFileError::Forbidden(
                        "path has no existing ancestor".to_string(),
                    ));
                };
                let Some(parent) = cur.parent() else {
                    return Err(SessionFileError::Forbidden(
                        "path has no parent".to_string(),
                    ));
                };
                if parent == cur {
                    return Err(SessionFileError::Forbidden(
                        "path reached filesystem root".to_string(),
                    ));
                }
                tail.push(name);
                cur = parent.to_path_buf();
            }
            Err(_) => {
                return Err(SessionFileError::Forbidden(
                    "cannot inspect path".to_string(),
                ));
            }
        }
    }
}

fn allowed_roots(ctx: &SessionFileContext<'_>) -> (Vec<AllowedRoot>, Vec<AllowedRoot>) {
    let mut ws_roots: Vec<AllowedRoot> = Vec::new();
    let mut artifact_roots: Vec<AllowedRoot> = Vec::new();

    let ws_raw = ctx.session.workspace_path.trim();
    if !ws_raw.is_empty() {
        let mut ws_root: Option<PathBuf> = None;
        if let Ok(valid_ws) = validate_attachment_workspace_root(
            ws_raw,
            ctx.allowed_workspace_roots,
            ctx.home_dir,
        ) && let Ok(eval_ws) = fs::canonicalize(&valid_ws)
            && eval_ws.is_dir()
        {
            ws_root = Some(clean_lexical_path(&eval_ws));
        }

        let repo_root = resolve_git_repo_root(Path::new(ws_raw), ctx.allowed_workspace_roots)
            .ok()
            .flatten()
            .and_then(|p| fs::canonicalize(&p).ok())
            .map(|p| clean_lexical_path(&p));

        if let Some(ref primary) = ws_root {
            ws_roots.push(AllowedRoot {
                root_dir: primary.clone(),
                scope: SessionFileScope::Workspace,
                is_primary_ws: true,
                subagent_id: None,
                root_exists: true,
            });
        }
        if let Some(repo) = repo_root
            && ws_root.as_ref() != Some(&repo)
        {
            ws_roots.push(AllowedRoot {
                root_dir: repo,
                scope: SessionFileScope::Workspace,
                is_primary_ws: ws_root.is_none(),
                subagent_id: None,
                root_exists: true,
            });
        }
    }

    let brain_dir = &ctx.paths.antigravity_brain_dir;
    if !brain_dir.as_os_str().is_empty() {
        let resolved_brain = fs::canonicalize(brain_dir)
            .or_else(|_| resolve_path_via_nearest_ancestor(brain_dir, 0))
            .unwrap_or_else(|_| clean_lexical_path(brain_dir));

        let mut add_brain_root = |id: &str, subagent_id: Option<String>| {
            if !is_safe_session_segment(id) {
                return;
            }
            let candidate = resolved_brain.join(id);
            match fs::symlink_metadata(&candidate) {
                Ok(_) => {
                    if let Ok(eval_dir) = fs::canonicalize(&candidate) {
                        let eval_dir = clean_lexical_path(&eval_dir);
                        if eval_dir != resolved_brain
                            && is_path_within_root(&resolved_brain, &eval_dir)
                            && eval_dir.is_dir()
                        {
                            artifact_roots.push(AllowedRoot {
                                root_dir: eval_dir,
                                scope: SessionFileScope::Artifact,
                                is_primary_ws: false,
                                subagent_id,
                                root_exists: true,
                            });
                        }
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    artifact_roots.push(AllowedRoot {
                        root_dir: clean_lexical_path(&candidate),
                        scope: SessionFileScope::Artifact,
                        is_primary_ws: false,
                        subagent_id,
                        root_exists: false,
                    });
                }
                Err(_) => {}
            }
        };

        add_brain_root(&ctx.session.id, None);
        let mut seen_subs: HashSet<String> = HashSet::new();
        for sub in &ctx.session.subagents {
            if sub.id.is_empty()
                || sub.id == ctx.session.id
                || !seen_subs.insert(sub.id.clone())
            {
                continue;
            }
            add_brain_root(&sub.id, Some(sub.id.clone()));
        }
    }

    (ws_roots, artifact_roots)
}

fn build_resolved_target(
    root: &AllowedRoot,
    abs_path: PathBuf,
    rel_slash: &str,
    exists: bool,
) -> ResolvedTarget {
    let name = base_file_name(rel_slash).to_string();
    let (kind, language) = classify_session_file(rel_slash);
    let read_only = kind == SessionFileKind::Code;
    let abs_str = abs_path.to_string_lossy().into_owned();

    if root.scope == SessionFileScope::Artifact {
        if let Some(ref sub_id) = root.subagent_id {
            return ResolvedTarget {
                abs_path,
                canonical_path: format!("@artifact/subagents/{sub_id}/{rel_slash}"),
                display_path: format!("subagents/{sub_id}/{rel_slash}"),
                agent_path: abs_str,
                name,
                scope: SessionFileScope::Artifact,
                kind,
                language: language.to_string(),
                read_only,
                exists,
            };
        }
        return ResolvedTarget {
            abs_path,
            canonical_path: format!("@artifact/{rel_slash}"),
            display_path: rel_slash.to_string(),
            agent_path: abs_str,
            name,
            scope: SessionFileScope::Artifact,
            kind,
            language: language.to_string(),
            read_only,
            exists,
        };
    }

    if !root.is_primary_ws {
        return ResolvedTarget {
            abs_path,
            canonical_path: abs_str.clone(),
            display_path: rel_slash.to_string(),
            agent_path: abs_str,
            name,
            scope: SessionFileScope::Workspace,
            kind,
            language: language.to_string(),
            read_only,
            exists,
        };
    }

    ResolvedTarget {
        abs_path,
        canonical_path: rel_slash.to_string(),
        display_path: rel_slash.to_string(),
        agent_path: rel_slash.to_string(),
        name,
        scope: SessionFileScope::Workspace,
        kind,
        language: language.to_string(),
        read_only,
        exists,
    }
}

fn resolve_candidate_in_root(
    root: &AllowedRoot,
    rel_slash: &str,
    allow_missing: bool,
    markdown_only: bool,
    home_dir: Option<&Path>,
) -> Result<ResolvedTarget, SessionFileError> {
    let cleaned_rel = clean_posix_slashes(rel_slash);
    if cleaned_rel.is_empty() || cleaned_rel == "." || cleaned_rel.starts_with('/') {
        return Err(SessionFileError::InvalidPath(
            "invalid relative file path".to_string(),
        ));
    }
    if cleaned_rel == ".." || cleaned_rel.starts_with("../") {
        return Err(SessionFileError::Forbidden(
            "path escapes allowed root".to_string(),
        ));
    }
    if root.scope == SessionFileScope::Artifact && is_system_generated_rel_path(&cleaned_rel) {
        return Err(SessionFileError::Forbidden(
            "system-generated artifact files are forbidden".to_string(),
        ));
    }
    validate_session_target_path(root.scope, &cleaned_rel, "", markdown_only)?;

    let mut joined = root.root_dir.clone();
    for seg in cleaned_rel.split('/') {
        joined.push(seg);
    }
    if !is_path_within_root(&root.root_dir, &joined) {
        return Err(SessionFileError::Forbidden(
            "path escapes allowed root".to_string(),
        ));
    }

    match fs::symlink_metadata(&joined) {
        Ok(_) => match fs::canonicalize(&joined) {
            Ok(resolved) => {
                let resolved = clean_lexical_path(&resolved);
                if !is_path_within_root(&root.root_dir, &resolved) {
                    return Err(SessionFileError::Forbidden(
                        "symlink escapes allowed root".to_string(),
                    ));
                }
                let Ok(rel) = resolved.strip_prefix(&root.root_dir) else {
                    return Err(SessionFileError::Forbidden(
                        "path escapes allowed root".to_string(),
                    ));
                };
                let resolved_rel_slash = path_to_slash(rel);
                if resolved_rel_slash.is_empty() {
                    return Err(SessionFileError::InvalidPath(
                        "target resolves to root directory".to_string(),
                    ));
                }
                if root.scope == SessionFileScope::Artifact
                    && is_system_generated_rel_path(&resolved_rel_slash)
                {
                    return Err(SessionFileError::Forbidden(
                        "system-generated artifact files are forbidden".to_string(),
                    ));
                }
                if is_sensitive_home_path(&resolved, home_dir) {
                    return Err(SessionFileError::Forbidden(
                        "sensitive home directory path is forbidden".to_string(),
                    ));
                }
                validate_session_target_path(
                    root.scope,
                    &cleaned_rel,
                    &resolved_rel_slash,
                    markdown_only,
                )?;
                let meta = fs::metadata(&resolved).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        SessionFileError::NotFound("file not found".to_string())
                    } else {
                        SessionFileError::Forbidden("cannot stat file".to_string())
                    }
                })?;
                if !meta.is_file() {
                    return Err(SessionFileError::InvalidPath(
                        "target is not a regular file".to_string(),
                    ));
                }
                Ok(build_resolved_target(
                    root,
                    resolved,
                    &resolved_rel_slash,
                    true,
                ))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // Broken symlink: verify its target stays inside root before returning NotFound.
                let resolved_broken = resolve_path_via_nearest_ancestor(&joined, 0)?;
                if !is_path_within_root(&root.root_dir, &resolved_broken) {
                    return Err(SessionFileError::Forbidden(
                        "broken symlink escapes allowed root".to_string(),
                    ));
                }
                let Ok(rel) = resolved_broken.strip_prefix(&root.root_dir) else {
                    return Err(SessionFileError::Forbidden(
                        "broken symlink escapes allowed root".to_string(),
                    ));
                };
                let rel_slash = path_to_slash(rel);
                if rel_slash.is_empty() {
                    return Err(SessionFileError::Forbidden(
                        "invalid symlink target".to_string(),
                    ));
                }
                if root.scope == SessionFileScope::Artifact
                    && is_system_generated_rel_path(&rel_slash)
                {
                    return Err(SessionFileError::Forbidden(
                        "system-generated artifact files are forbidden".to_string(),
                    ));
                }
                if is_sensitive_home_path(&resolved_broken, home_dir) {
                    return Err(SessionFileError::Forbidden(
                        "sensitive home directory path is forbidden".to_string(),
                    ));
                }
                validate_session_target_path(root.scope, &cleaned_rel, &rel_slash, markdown_only)?;
                if !allow_missing {
                    return Err(SessionFileError::NotFound("file not found".to_string()));
                }
                Ok(build_resolved_target(
                    root,
                    resolved_broken,
                    &rel_slash,
                    false,
                ))
            }
            Err(_) => Err(SessionFileError::Forbidden(
                "cannot resolve path".to_string(),
            )),
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let resolved_missing = resolve_path_via_nearest_ancestor(&joined, 0)?;
            if !is_path_within_root(&root.root_dir, &resolved_missing) {
                return Err(SessionFileError::Forbidden(
                    "path escapes allowed root".to_string(),
                ));
            }
            let Ok(rel) = resolved_missing.strip_prefix(&root.root_dir) else {
                return Err(SessionFileError::Forbidden(
                    "path escapes allowed root".to_string(),
                ));
            };
            let rel_slash = path_to_slash(rel);
            if rel_slash.is_empty() {
                return Err(SessionFileError::Forbidden(
                    "invalid path".to_string(),
                ));
            }
            if root.scope == SessionFileScope::Artifact && is_system_generated_rel_path(&rel_slash)
            {
                return Err(SessionFileError::Forbidden(
                    "system-generated artifact files are forbidden".to_string(),
                ));
            }
            if is_sensitive_home_path(&resolved_missing, home_dir) {
                return Err(SessionFileError::Forbidden(
                    "sensitive home directory path is forbidden".to_string(),
                ));
            }
            validate_session_target_path(root.scope, &cleaned_rel, &rel_slash, markdown_only)?;
            if !allow_missing {
                return Err(SessionFileError::NotFound("file not found".to_string()));
            }
            Ok(build_resolved_target(
                root,
                resolved_missing,
                &rel_slash,
                false,
            ))
        }
        Err(_) => Err(SessionFileError::Forbidden(
            "cannot inspect target path".to_string(),
        )),
    }
}

fn resolve_target_with_roots(
    ws_roots: &[AllowedRoot],
    artifact_roots: &[AllowedRoot],
    raw_path: &str,
    allow_missing: bool,
    markdown_only: bool,
    home_dir: Option<&Path>,
) -> Result<ResolvedTarget, SessionFileError> {
    let cleaned_input = normalize_incoming_path(raw_path)?;

    // 1. Canonical @artifact/... path
    if cleaned_input == "@artifact"
        || cleaned_input.starts_with("@artifact/")
        || cleaned_input.starts_with("@artifact\\")
    {
        if cleaned_input == "@artifact" {
            return Err(SessionFileError::InvalidPath(
                "invalid artifact path".to_string(),
            ));
        }
        let raw_rel = cleaned_input["@artifact/".len()..].replace('\\', "/");
        if raw_rel.is_empty() || raw_rel.starts_with('/') {
            return Err(SessionFileError::InvalidPath(
                "invalid artifact path".to_string(),
            ));
        }
        let cleaned_rel = clean_posix_slashes(&raw_rel);
        if cleaned_rel == "." {
            return Err(SessionFileError::InvalidPath(
                "invalid artifact path".to_string(),
            ));
        }
        if cleaned_rel == ".." || cleaned_rel.starts_with("../") {
            return Err(SessionFileError::Forbidden(
                "artifact path escapes root".to_string(),
            ));
        }

        if let Some(rest) = cleaned_rel.strip_prefix("subagents/") {
            let Some((sub_id, sub_rel)) = rest.split_once('/') else {
                return Err(SessionFileError::InvalidPath(
                    "invalid subagent artifact path".to_string(),
                ));
            };
            if !is_safe_session_segment(sub_id) || sub_rel.is_empty() || sub_rel == "." {
                return Err(SessionFileError::InvalidPath(
                    "invalid subagent artifact path".to_string(),
                ));
            }
            for root in artifact_roots {
                if root.subagent_id.as_deref() == Some(sub_id) {
                    return resolve_candidate_in_root(
                        root,
                        sub_rel,
                        allow_missing,
                        markdown_only,
                        home_dir,
                    );
                }
            }
            return Err(SessionFileError::Forbidden(
                "subagent artifact root is not accessible".to_string(),
            ));
        }

        for root in artifact_roots {
            if root.subagent_id.is_none() {
                return resolve_candidate_in_root(
                    root,
                    &cleaned_rel,
                    allow_missing,
                    markdown_only,
                    home_dir,
                );
            }
        }
        return Err(SessionFileError::Forbidden(
            "artifact root is not accessible".to_string(),
        ));
    }

    // 2. Absolute filesystem path (or normalized file:// URL)
    let input_path = Path::new(&cleaned_input);
    if input_path.is_absolute() {
        let clean_abs = clean_lexical_path(input_path);
        let (resolved_abs, exists) = match fs::symlink_metadata(&clean_abs) {
            Ok(_) => match fs::canonicalize(&clean_abs) {
                Ok(eval) => (clean_lexical_path(&eval), true),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (
                    resolve_path_via_nearest_ancestor(&clean_abs, 0)?,
                    false,
                ),
                Err(_) => {
                    return Err(SessionFileError::Forbidden(
                        "cannot resolve absolute path".to_string(),
                    ));
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (
                resolve_path_via_nearest_ancestor(&clean_abs, 0)?,
                false,
            ),
            Err(_) => {
                return Err(SessionFileError::Forbidden(
                    "cannot inspect absolute path".to_string(),
                ));
            }
        };

        for root in ws_roots.iter().chain(artifact_roots.iter()) {
            if !is_path_within_root(&root.root_dir, &resolved_abs) {
                continue;
            }
            let Ok(rel) = resolved_abs.strip_prefix(&root.root_dir) else {
                continue;
            };
            let rel_slash = path_to_slash(rel);
            if rel_slash.is_empty() {
                continue;
            }
            if root.scope == SessionFileScope::Artifact && is_system_generated_rel_path(&rel_slash)
            {
                return Err(SessionFileError::Forbidden(
                    "system-generated artifact files are forbidden".to_string(),
                ));
            }
            if is_sensitive_home_path(&resolved_abs, home_dir) {
                return Err(SessionFileError::Forbidden(
                    "sensitive home directory path is forbidden".to_string(),
                ));
            }
            let req_path_for_check = clean_abs
                .strip_prefix(&root.root_dir)
                .ok()
                .map(path_to_slash)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| clean_abs.to_string_lossy().into_owned());
            validate_session_target_path(
                root.scope,
                &req_path_for_check,
                &rel_slash,
                markdown_only,
            )?;
            if !exists {
                if !allow_missing {
                    return Err(SessionFileError::NotFound("file not found".to_string()));
                }
                return Ok(build_resolved_target(root, resolved_abs, &rel_slash, false));
            }
            let meta = fs::metadata(&resolved_abs).map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    SessionFileError::NotFound("file not found".to_string())
                } else {
                    SessionFileError::Forbidden("cannot stat file".to_string())
                }
            })?;
            if !meta.is_file() {
                return Err(SessionFileError::InvalidPath(
                    "target is not a regular file".to_string(),
                ));
            }
            return Ok(build_resolved_target(root, resolved_abs, &rel_slash, true));
        }

        return Err(SessionFileError::Forbidden(
            "path is outside allowed workspace and artifact roots".to_string(),
        ));
    }

    // 3. Workspace-relative path
    let cleaned_rel = clean_posix_slashes(&cleaned_input);
    if cleaned_rel.is_empty() || cleaned_rel == "." {
        return Err(SessionFileError::InvalidPath(
            "invalid relative path".to_string(),
        ));
    }
    if cleaned_rel == ".." || cleaned_rel.starts_with("../") {
        return Err(SessionFileError::Forbidden(
            "path escapes workspace root".to_string(),
        ));
    }
    validate_session_target_path(
        SessionFileScope::Workspace,
        &cleaned_rel,
        "",
        markdown_only,
    )?;
    if ws_roots.is_empty() {
        return Err(SessionFileError::Forbidden(
            "session has no accessible workspace root".to_string(),
        ));
    }

    for (idx, root) in ws_roots.iter().enumerate() {
        match resolve_candidate_in_root(root, &cleaned_rel, false, markdown_only, home_dir) {
            Ok(target) => {
                if idx > 0
                    && ws_roots[0].is_primary_ws
                    && is_path_within_root(&ws_roots[0].root_dir, &target.abs_path)
                    && let Ok(rel) = target.abs_path.strip_prefix(&ws_roots[0].root_dir)
                {
                    let rel_slash = path_to_slash(rel);
                    if !rel_slash.is_empty() {
                        return Ok(build_resolved_target(
                            &ws_roots[0],
                            target.abs_path,
                            &rel_slash,
                            target.exists,
                        ));
                    }
                }
                return Ok(target);
            }
            Err(SessionFileError::NotFound(_)) => continue,
            Err(other) => return Err(other),
        }
    }

    if !allow_missing {
        return Err(SessionFileError::NotFound("file not found".to_string()));
    }
    resolve_candidate_in_root(&ws_roots[0], &cleaned_rel, true, markdown_only, home_dir)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn system_time_to_rfc3339_and_ms(st: SystemTime) -> (Option<String>, i64) {
    let Ok(dur) = st.duration_since(UNIX_EPOCH) else {
        return (None, 0);
    };
    let secs = dur.as_secs() as i64;
    let ms = secs.saturating_mul(1000).saturating_add(i64::from(dur.subsec_millis()));
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    let second = sod % 60;

    // Howard Hinnant's civil-from-days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    (
        Some(format!(
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
        )),
        ms,
    )
}

fn read_resolved_file(
    session_id: &str,
    target: &ResolvedTarget,
) -> Result<SessionFileContentResponse, SessionFileError> {
    let mut file = File::open(&target.abs_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            SessionFileError::NotFound("file not found".to_string())
        } else {
            SessionFileError::Io(e.to_string())
        }
    })?;
    let meta = file.metadata().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            SessionFileError::NotFound("file not found".to_string())
        } else {
            SessionFileError::Io(e.to_string())
        }
    })?;
    if !meta.is_file() {
        return Err(SessionFileError::InvalidPath(
            "target is not a regular file".to_string(),
        ));
    }
    if meta.len() > MAX_SESSION_FILE_BYTES {
        return Err(SessionFileError::TooLarge(
            "file exceeds 2 MiB size limit".to_string(),
        ));
    }

    let mut data = Vec::with_capacity(meta.len().min(MAX_SESSION_FILE_BYTES) as usize);
    Read::by_ref(&mut file)
        .take(MAX_SESSION_FILE_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|e| SessionFileError::Io(e.to_string()))?;
    if data.len() as u64 > MAX_SESSION_FILE_BYTES {
        return Err(SessionFileError::TooLarge(
            "file exceeds 2 MiB size limit".to_string(),
        ));
    }
    if data.contains(&0) {
        return Err(SessionFileError::Binary(
            "file contains binary content".to_string(),
        ));
    }
    let content = String::from_utf8(data).map_err(|_| {
        SessionFileError::Binary("file contains non-UTF-8 binary content".to_string())
    })?;
    let hash = sha256_hex(content.as_bytes());
    let updated_at = meta
        .modified()
        .ok()
        .and_then(|t| system_time_to_rfc3339_and_ms(t).0);

    Ok(SessionFileContentResponse {
        session_id: session_id.to_string(),
        path: target.canonical_path.clone(),
        display_path: target.display_path.clone(),
        agent_path: target.agent_path.clone(),
        name: target.name.clone(),
        scope: target.scope,
        kind: target.kind,
        language: target.language.clone(),
        read_only: target.read_only,
        size_bytes: content.len() as i64,
        content,
        hash,
        updated_at,
        exists: true,
    })
}

/// Reads a session-scoped Markdown or workspace code file, returning `Ok(None)` when
/// `if_none_match` matches the current SHA-256 hash (`304 Not Modified`).
pub fn read_session_file(
    ctx: &SessionFileContext<'_>,
    raw_path: &str,
    if_none_match: Option<&str>,
) -> Result<Option<SessionFileContentResponse>, SessionFileError> {
    let (ws_roots, artifact_roots) = allowed_roots(ctx);
    let target = resolve_target_with_roots(
        &ws_roots,
        &artifact_roots,
        raw_path,
        false,
        false,
        ctx.home_dir,
    )?;
    let resp = read_resolved_file(&ctx.session.id, &target)?;
    if let Some(etag) = if_none_match.map(str::trim).filter(|s| !s.is_empty())
        && etag.eq_ignore_ascii_case(&resp.hash)
    {
        return Ok(None);
    }
    Ok(Some(resp))
}

/// Validates optimistic concurrency via `expected_hash` (unless `force` is true)
/// and atomically overwrites an existing session-scoped Markdown file.
pub fn save_session_file(
    ctx: &SessionFileContext<'_>,
    req: &SaveSessionFileRequest,
) -> Result<SaveSessionFileResponse, SessionFileError> {
    let new_bytes = req.content.as_bytes();
    if new_bytes.len() as u64 > MAX_SESSION_FILE_BYTES {
        return Err(SessionFileError::TooLarge(
            "markdown file exceeds 2 MiB size limit".to_string(),
        ));
    }
    if new_bytes.contains(&0) {
        return Err(SessionFileError::Binary(
            "markdown file contains binary content".to_string(),
        ));
    }

    let (ws_roots, artifact_roots) = allowed_roots(ctx);
    let target = resolve_target_with_roots(
        &ws_roots,
        &artifact_roots,
        &req.path,
        false,
        true,
        ctx.home_dir,
    )?;

    let _guard = SAVE_MUTEX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let orig_meta = fs::metadata(&target.abs_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            SessionFileError::NotFound("markdown file not found".to_string())
        } else {
            SessionFileError::Io(e.to_string())
        }
    })?;
    if !orig_meta.is_file() {
        return Err(SessionFileError::InvalidPath(
            "target is not a regular file".to_string(),
        ));
    }

    if !req.force {
        let cur = read_resolved_file(&ctx.session.id, &target)?;
        if !req.expected_hash.trim().eq_ignore_ascii_case(&cur.hash) {
            return Err(SessionFileError::Conflict {
                current: Box::new(cur),
            });
        }
    }

    let parent = target.abs_path.parent().ok_or_else(|| {
        SessionFileError::InvalidPath("target has no parent directory".to_string())
    })?;
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".md-save-{}-{seq}", std::process::id()));

    let write_res = (|| -> Result<(), SessionFileError> {
        let mut tmp = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| SessionFileError::Io(format!("create temp markdown file: {e}")))?;

        #[cfg(unix)]
        {
            let mode = orig_meta.permissions().mode() & 0o777;
            let effective_mode = if mode == 0 { 0o644 } else { mode };
            let _ = tmp.set_permissions(fs::Permissions::from_mode(effective_mode));
        }

        tmp.write_all(new_bytes)
            .map_err(|e| SessionFileError::Io(format!("write temp markdown file: {e}")))?;
        tmp.sync_all()
            .map_err(|e| SessionFileError::Io(format!("sync temp markdown file: {e}")))?;
        drop(tmp);

        fs::rename(&tmp_path, &target.abs_path)
            .map_err(|e| SessionFileError::Io(format!("rename temp markdown file: {e}")))?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    let new_hash = sha256_hex(new_bytes);
    let updated_at = fs::metadata(&target.abs_path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| system_time_to_rfc3339_and_ms(t).0);

    Ok(SaveSessionFileResponse {
        ok: true,
        path: target.canonical_path,
        hash: new_hash,
        size_bytes: new_bytes.len() as i64,
        updated_at,
    })
}

fn extract_markdown_links_from_text(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = content.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b']' && bytes[i + 1] == b'(' {
            let start = i + 2;
            let mut end = start;
            while end < bytes.len()
                && bytes[end] != b')'
                && !bytes[end].is_ascii_whitespace()
            {
                end += 1;
            }
            if end < bytes.len() && bytes[end] == b')' && end > start {
                let raw = content[start..end].trim();
                let unwrapped = raw
                    .strip_prefix('<')
                    .and_then(|s| s.strip_suffix('>'))
                    .map(str::trim)
                    .unwrap_or(raw);
                if !unwrapped.is_empty() {
                    out.push(unwrapped.to_string());
                }
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn walk_brain_markdown_files(
    root: &AllowedRoot,
    dir: &Path,
    depth: usize,
    home_dir: Option<&Path>,
    collected: &mut usize,
    out: &mut Vec<(ResolvedTarget, i64, Option<String>, i64)>,
) {
    if depth > MAX_BRAIN_MARKDOWN_DEPTH || *collected >= MAX_DISCOVERED_SESSION_FILES {
        return;
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        if *collected >= MAX_DISCOVERED_SESSION_FILES {
            return;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if ft.is_dir() {
            if name_str.eq_ignore_ascii_case(".system_generated") || name_str.starts_with('.') {
                continue;
            }
            if depth < MAX_BRAIN_MARKDOWN_DEPTH {
                walk_brain_markdown_files(root, &path, depth + 1, home_dir, collected, out);
            }
            continue;
        }
        if !ft.is_file() || !is_markdown_path(&name_str) {
            continue;
        }
        if is_sensitive_home_path(&path, home_dir) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Ok(rel) = path.strip_prefix(&root.root_dir) else {
            continue;
        };
        let rel_slash = path_to_slash(rel);
        if rel_slash.is_empty() {
            continue;
        }
        let (updated_at, updated_at_ms) = meta
            .modified()
            .ok()
            .map(system_time_to_rfc3339_and_ms)
            .unwrap_or((None, 0));
        let target = build_resolved_target(root, path, &rel_slash, true);
        out.push((target, meta.len() as i64, updated_at, updated_at_ms));
        *collected += 1;
    }
}

/// Discovers Markdown and workspace code files associated with a session across:
/// 1. File-mutating tool steps (Antigravity transcript + persisted messages) and workspace attachments
/// 2. Brain artifact `.md` files in `<brain_dir>/<session_id>` and direct subagents (depth <= 4)
/// 3. Local file links referenced in non-tool chat messages
pub fn list_session_files(
    ctx: &SessionFileContext<'_>,
    kind_filter: Option<SessionFileKind>,
) -> Result<SessionFileListResponse, SessionFileError> {
    let (ws_roots, artifact_roots) = allowed_roots(ctx);
    let mut entries: HashMap<String, SessionFileEntry> = HashMap::new();

    let mut upsert = |target: ResolvedTarget,
                      size_bytes: i64,
                      updated_at: Option<String>,
                      updated_at_ms: i64,
                      touched_by_tool: bool,
                      mentioned_in_chat: bool| {
        if let Some(existing) = entries.get_mut(&target.canonical_path) {
            existing.touched_by_tool = existing.touched_by_tool || touched_by_tool;
            existing.mentioned_in_chat = existing.mentioned_in_chat || mentioned_in_chat;
            if !existing.exists && target.exists {
                existing.exists = true;
                existing.size_bytes = size_bytes;
                existing.updated_at = updated_at;
                existing.updated_at_ms = updated_at_ms;
            }
            return;
        }
        entries.insert(
            target.canonical_path.clone(),
            SessionFileEntry {
                path: target.canonical_path,
                display_path: target.display_path,
                agent_path: target.agent_path,
                name: target.name,
                scope: target.scope,
                kind: target.kind,
                language: target.language,
                read_only: target.read_only,
                exists: target.exists,
                size_bytes,
                updated_at,
                updated_at_ms,
                touched_by_tool,
                mentioned_in_chat,
            },
        );
    };

    // Source 1: File-mutating tool steps (transcript + messages)
    let mut seen_raw_paths: HashSet<String> = HashSet::new();
    let mut add_tool_or_attachment_path = |raw: &str, touched: bool, mentioned: bool| {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !seen_raw_paths.insert(format!("{touched}:{mentioned}:{trimmed}")) {
            return;
        }
        let Ok(mut target) = resolve_target_with_roots(
            &ws_roots,
            &artifact_roots,
            trimmed,
            touched,
            false,
            ctx.home_dir,
        ) else {
            return;
        };
        let (mut size_bytes, mut updated_at, mut updated_at_ms) = (0i64, None, 0i64);
        if target.exists {
            match fs::metadata(&target.abs_path) {
                Ok(meta) if meta.is_file() => {
                    size_bytes = meta.len() as i64;
                    if let Ok(mtime) = meta.modified() {
                        let (iso, ms) = system_time_to_rfc3339_and_ms(mtime);
                        updated_at = iso;
                        updated_at_ms = ms;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    target.exists = false;
                }
                _ => return,
            }
        }
        upsert(
            target,
            size_bytes,
            updated_at,
            updated_at_ms,
            touched,
            mentioned,
        );
    };

    let diff_scope = collect_session_diff_scope(ctx.paths, ctx.session, Some(ctx.messages));
    for p in &diff_scope.paths {
        add_tool_or_attachment_path(p, true, false);
    }

    // Also include workspace attachments referenced in chat messages
    for msg in ctx.messages {
        for att in &msg.attachments {
            if att.kind == "workspace" && !att.rel_path.trim().is_empty() && !att.is_image {
                add_tool_or_attachment_path(&att.rel_path, false, true);
            }
        }
    }

    // Source 2: Brain artifact Markdown files (skip when filtering strictly for code)
    if kind_filter != Some(SessionFileKind::Code) {
        let mut collected = 0usize;
        for root in &artifact_roots {
            if !root.root_exists || collected >= MAX_DISCOVERED_SESSION_FILES {
                continue;
            }
            let mut found = Vec::new();
            walk_brain_markdown_files(
                root,
                &root.root_dir,
                1,
                ctx.home_dir,
                &mut collected,
                &mut found,
            );
            for (target, size_bytes, updated_at, updated_at_ms) in found {
                upsert(target, size_bytes, updated_at, updated_at_ms, false, false);
            }
        }
    }

    // Source 3: Local file links referenced in non-tool chat messages
    for msg in ctx.messages {
        if msg.role.eq_ignore_ascii_case("tool") || msg.content.trim().is_empty() {
            continue;
        }
        for raw_link in extract_markdown_links_from_text(&msg.content) {
            let lower = raw_link.to_ascii_lowercase();
            if raw_link.starts_with('#')
                || lower.starts_with("http://")
                || lower.starts_with("https://")
                || lower.starts_with("mailto:")
            {
                continue;
            }
            let Ok(target) = resolve_target_with_roots(
                &ws_roots,
                &artifact_roots,
                &raw_link,
                false,
                false,
                ctx.home_dir,
            ) else {
                continue;
            };
            if !target.exists {
                continue;
            }
            let Ok(meta) = fs::metadata(&target.abs_path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let (updated_at, updated_at_ms) = meta
                .modified()
                .ok()
                .map(system_time_to_rfc3339_and_ms)
                .unwrap_or((None, 0));
            upsert(
                target,
                meta.len() as i64,
                updated_at,
                updated_at_ms,
                false,
                true,
            );
        }
    }

    let mut files: Vec<SessionFileEntry> = entries
        .into_values()
        .filter(|entry| kind_filter.is_none_or(|k| entry.kind == k))
        .collect();

    files.sort_by(|a, b| {
        b.exists
            .cmp(&a.exists)
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
            .then_with(|| a.path.cmp(&b.path))
    });
    files.truncate(MAX_DISCOVERED_SESSION_FILES);

    Ok(SessionFileListResponse {
        session_id: ctx.session.id.clone(),
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AgentType, PromptAttachment};
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_test_env(prefix: &str) -> (PathBuf, PathBuf, WorkspacePaths, Session) {
        let root = unique_temp_dir(prefix);
        let ws = root.join("workspace");
        let brain = root.join("brain");
        let home = root.join("home");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&brain).unwrap();
        fs::create_dir_all(&home).unwrap();

        let mut paths = WorkspacePaths::from_home(&home);
        paths.antigravity_brain_dir = brain;

        let mut session = Session::default();
        session.id = "sess-1".to_string();
        session.agent_type = AgentType::Antigravity;
        session.workspace_path = ws.to_string_lossy().to_string();
        (root, ws, paths, session)
    }

    #[test]
    fn classification_and_secret_and_binary_guards_match_go() {
        assert!(is_markdown_path("README.md"));
        assert!(is_markdown_path("docs/PLAN.MARKDOWN"));
        assert!(!is_markdown_path("src/main.rs"));
        assert!(!is_markdown_path("docs/plan.md/"));

        assert!(is_secret_workspace_file(".env"));
        assert!(is_secret_workspace_file("config/.env.local"));
        assert!(!is_secret_workspace_file(".env.example"));
        assert!(!is_secret_workspace_file(".env.sample"));
        assert!(!is_secret_workspace_file(".env.template"));
        assert!(is_secret_workspace_file(".git/config"));
        assert!(is_secret_workspace_file("certs/server.pem"));
        assert!(is_secret_workspace_file("keys/id_ed25519"));
        assert!(is_secret_workspace_file(".npmrc"));

        assert!(is_known_binary_ext("img/logo.png"));
        assert!(is_known_binary_ext("bin/app.wasm"));
        assert!(!is_known_binary_ext("src/lib.rs"));

        assert!(is_supported_session_file_path("src/main.rs"));
        assert!(is_supported_session_file_path("Makefile"));
        assert!(is_supported_session_file_path("Dockerfile.dev"));
        assert!(is_supported_session_file_path(".env.example"));
        assert!(!is_supported_session_file_path(".env.production"));
        assert!(!is_supported_session_file_path("assets/photo.png"));

        assert_eq!(
            classify_session_file("src/main.rs"),
            (SessionFileKind::Code, "rust")
        );
        assert_eq!(
            classify_session_file("docs/spec.md"),
            (SessionFileKind::Markdown, "markdown")
        );
        assert_eq!(format_language_label(Some("rust"), None), "Rust");
        assert_eq!(format_language_label(None, Some("web/App.tsx")), "TSX");
    }

    #[test]
    fn parse_session_file_href_handles_lines_file_urls_and_rejects_unsafe_hrefs() {
        let p1 = parse_session_file_href("src/main.rs#L12-L24").unwrap();
        assert_eq!(p1.path, "src/main.rs");
        assert_eq!(p1.line, Some(12));
        assert_eq!(p1.end_line, Some(24));
        assert_eq!(p1.kind, SessionFileKind::Code);

        // Reversed range normalizes cleanly to 10..=20
        let p2 = parse_session_file_href("docs/plan.md#L20-L10").unwrap();
        assert_eq!(p2.line, Some(10));
        assert_eq!(p2.end_line, Some(20));
        assert_eq!(p2.kind, SessionFileKind::Markdown);

        let p3 = parse_session_file_href("file:///Users/dev/docs/a%20b.md#L5").unwrap();
        assert_eq!(p3.path, "/Users/dev/docs/a b.md");
        assert_eq!(p3.line, Some(5));
        assert_eq!(p3.end_line, None);

        let p4 = parse_session_file_href("@artifact/implementation_plan.md#L3").unwrap();
        assert_eq!(p4.path, "@artifact/implementation_plan.md");
        assert_eq!(p4.line, Some(3));

        assert!(parse_session_file_href("https://example.com/a.md").is_none());
        assert!(parse_session_file_href("javascript:alert(1)").is_none());
        assert!(parse_session_file_href("data:text/plain,hi").is_none());
        assert!(parse_session_file_href("file://evil.com/etc/passwd.rs").is_none());
        assert!(parse_session_file_href(".env").is_none());
        assert!(parse_session_file_href(".git/config").is_none());
        assert!(parse_session_file_href("src/main.rs?foo=1").is_none());
        assert!(parse_session_file_href("#heading-only").is_none());
    }

    #[test]
    fn read_and_save_enforce_containment_conflict_and_readonly_code() {
        let (root, ws, paths, session) = make_test_env("session-files-rw");
        fs::create_dir_all(ws.join("docs")).unwrap();
        fs::create_dir_all(ws.join("src")).unwrap();
        fs::write(ws.join("docs/spec.md"), "# Title\n\nBody\n").unwrap();
        fs::write(ws.join("src/lib.rs"), "pub fn hi() {}\n").unwrap();
        fs::write(ws.join(".env"), "SECRET=1\n").unwrap();
        fs::write(root.join("outside.md"), "secret outside").unwrap();

        #[cfg(unix)]
        {
            symlink(root.join("outside.md"), ws.join("docs/escape.md")).unwrap();
            symlink(root.join("missing-outside.md"), ws.join("docs/broken.md")).unwrap();
        }

        let ctx = SessionFileContext {
            paths: &paths,
            session: &session,
            messages: &[],
            allowed_workspace_roots: None,
            home_dir: Some(&root.join("home")),
        };

        // Read markdown file + ETag 304
        let doc = read_session_file(&ctx, "docs/spec.md", None)
            .unwrap()
            .expect("doc");
        assert_eq!(doc.kind, SessionFileKind::Markdown);
        assert!(!doc.read_only);
        assert_eq!(doc.language, "markdown");
        assert_eq!(doc.path, "docs/spec.md");
        assert!(
            read_session_file(&ctx, "docs/spec.md", Some(&doc.hash))
                .unwrap()
                .is_none()
        );

        // Read code file -> read_only = true
        let code = read_session_file(&ctx, "src/lib.rs", None)
            .unwrap()
            .expect("code");
        assert_eq!(code.kind, SessionFileKind::Code);
        assert!(code.read_only);
        assert_eq!(code.language, "rust");

        // Secret and symlink escapes blocked
        assert!(matches!(
            read_session_file(&ctx, ".env", None),
            Err(SessionFileError::Forbidden(_))
        ));
        #[cfg(unix)]
        {
            assert!(matches!(
                read_session_file(&ctx, "docs/escape.md", None),
                Err(SessionFileError::Forbidden(_))
            ));
            assert!(matches!(
                read_session_file(&ctx, "docs/broken.md", None),
                Err(SessionFileError::Forbidden(_))
            ));
        }

        // Save code file rejected as UnsupportedExt
        assert!(matches!(
            save_session_file(
                &ctx,
                &SaveSessionFileRequest {
                    path: "src/lib.rs".to_string(),
                    content: "changed".to_string(),
                    expected_hash: code.hash.clone(),
                    force: false,
                }
            ),
            Err(SessionFileError::UnsupportedExt(_))
        ));

        // Save markdown succeeds with matching hash
        let saved = save_session_file(
            &ctx,
            &SaveSessionFileRequest {
                path: "docs/spec.md".to_string(),
                content: "# Title\n\nUpdated\n".to_string(),
                expected_hash: doc.hash.clone(),
                force: false,
            },
        )
        .unwrap();
        assert!(saved.ok);
        assert_ne!(saved.hash, doc.hash);

        // Stale hash returns Conflict with current doc
        let conflict = save_session_file(
            &ctx,
            &SaveSessionFileRequest {
                path: "docs/spec.md".to_string(),
                content: "# Stale".to_string(),
                expected_hash: doc.hash.clone(),
                force: false,
            },
        );
        match conflict {
            Err(SessionFileError::Conflict { current }) => {
                assert_eq!(current.content, "# Title\n\nUpdated\n");
                assert_eq!(current.hash, saved.hash);
            }
            other => panic!("expected Conflict, got {other:?}"),
        }

        // Force overwrite succeeds
        let forced = save_session_file(
            &ctx,
            &SaveSessionFileRequest {
                path: "docs/spec.md".to_string(),
                content: "# Forced\n".to_string(),
                expected_hash: "bad-hash".to_string(),
                force: true,
            },
        )
        .unwrap();
        assert!(forced.ok);
        assert_eq!(
            fs::read_to_string(ws.join("docs/spec.md")).unwrap(),
            "# Forced\n"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn list_session_files_merges_tools_artifacts_links_and_filters_by_kind() {
        let (root, ws, paths, session) = make_test_env("session-files-list");
        fs::create_dir_all(ws.join("src")).unwrap();
        fs::create_dir_all(ws.join("docs")).unwrap();
        fs::write(ws.join("src/app.rs"), "fn main() {}\n").unwrap();
        fs::write(ws.join("docs/guide.md"), "# Guide\n").unwrap();

        let sess_brain = paths.antigravity_brain_dir.join(&session.id);
        fs::create_dir_all(sess_brain.join(".system_generated")).unwrap();
        fs::write(sess_brain.join("plan.md"), "# Plan\n").unwrap();
        fs::write(sess_brain.join(".system_generated/secret.md"), "hidden").unwrap();

        let mut tool_msg = ChatMessage::default();
        tool_msg.role = "tool".to_string();
        tool_msg.tool_name = "edit_file".to_string();
        tool_msg.tool_args = r#"{"Path":"src/app.rs"}"#.to_string();

        let mut chat_msg = ChatMessage::default();
        chat_msg.role = "assistant".to_string();
        chat_msg.content = "See [guide](docs/guide.md#L1) for details.".to_string();

        let mut user_msg = ChatMessage::default();
        user_msg.role = "user".to_string();
        user_msg.attachments = vec![PromptAttachment {
            kind: "workspace".to_string(),
            rel_path: "src/app.rs".to_string(),
            name: "app.rs".to_string(),
            ..Default::default()
        }];

        let messages = vec![tool_msg, chat_msg, user_msg];
        let ctx = SessionFileContext {
            paths: &paths,
            session: &session,
            messages: &messages,
            allowed_workspace_roots: None,
            home_dir: Some(&root.join("home")),
        };

        let all = list_session_files(&ctx, None).unwrap();
        let paths_all: Vec<&str> = all.files.iter().map(|f| f.path.as_str()).collect();
        assert!(paths_all.contains(&"src/app.rs"));
        assert!(paths_all.contains(&"docs/guide.md"));
        assert!(paths_all.contains(&"@artifact/plan.md"));
        assert!(!paths_all.iter().any(|p| p.contains(".system_generated")));

        let only_md = list_session_files(&ctx, Some(SessionFileKind::Markdown)).unwrap();
        assert!(
            only_md
                .files
                .iter()
                .all(|f| f.kind == SessionFileKind::Markdown)
        );
        assert!(only_md.files.iter().any(|f| f.path == "@artifact/plan.md"));

        let only_code = list_session_files(&ctx, Some(SessionFileKind::Code)).unwrap();
        assert_eq!(only_code.files.len(), 1);
        assert_eq!(only_code.files[0].path, "src/app.rs");
        assert!(only_code.files[0].read_only);

        // Read @artifact/plan.md works; .system_generated blocked
        let art = read_session_file(&ctx, "@artifact/plan.md", None)
            .unwrap()
            .unwrap();
        assert_eq!(art.scope, SessionFileScope::Artifact);
        assert_eq!(art.content, "# Plan\n");
        assert!(matches!(
            read_session_file(&ctx, "@artifact/.system_generated/secret.md", None),
            Err(SessionFileError::Forbidden(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn split_markdown_blocks_and_format_review_prompt_match_go() {
        let md = "# Intro\n\nFirst paragraph\nsecond line\n\n```rust\nfn main() {}\n```\n";
        let blocks = split_markdown_blocks_with_lines(md);
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].start_line, 1);
        assert_eq!(blocks[0].end_line, 1);
        assert_eq!(blocks[0].heading.as_deref(), Some("# Intro"));
        assert_eq!(blocks[1].start_line, 3);
        assert_eq!(blocks[1].end_line, 4);
        assert_eq!(blocks[1].heading.as_deref(), Some("# Intro"));
        assert_eq!(blocks[2].start_line, 6);
        assert_eq!(blocks[2].end_line, 8);

        let prompt = format_review_prompt(
            "docs/spec.md",
            &[ReviewComment {
                id: "c1".to_string(),
                file_path: "docs/spec.md".to_string(),
                start_line: 3,
                end_line: 4,
                heading: Some("# Intro".to_string()),
                quote: "First paragraph".to_string(),
                body: "Clarify scope here.".to_string(),
                created_at: 1,
            }],
            Some("Looks solid overall."),
        );
        assert!(prompt.contains("Please address the following review comments on `docs/spec.md`:"));
        assert!(prompt.contains("1. **Lines 3–4** (# Intro)"));
        assert!(prompt.contains("> First paragraph"));
        assert!(prompt.contains("Clarify scope here."));
        assert!(prompt.contains("Overall note: Looks solid overall."));
    }
}
