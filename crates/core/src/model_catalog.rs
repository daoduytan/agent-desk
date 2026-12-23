//! Multi-agent model catalog, pure CLI/RPC parsers, bounded-timeout discovery,
//! and `state.db` caching.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::acp::wire::AgentModelInfo;
use crate::models::{AgentType, CoreError};
use crate::settings_store::SettingsStore;

/// SQLite `kv_records` bucket holding the cached [`AgentModelCatalog`].
pub const MODEL_CATALOG_BUCKET: &str = "model_catalog";

/// SQLite `kv_records` id holding the cached [`AgentModelCatalog`].
pub const MODEL_CATALOG_KEY: &str = "default";

/// Default timeout for one-shot CLI model discovery subprocesses.
pub const DEFAULT_MODEL_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(15);

const COMMAND_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Formats a compact model label (display name from `models` when available,
/// stripping a redundant `provider/` prefix, or stripping the leading `provider/`
/// segment from an unknown OpenCode-style model id), matching Go's `formatModelShortLabel`.
pub fn format_model_short_label(model_id: &str, models: &[AgentModelInfo]) -> String {
    let clean_id = model_id.trim();
    if clean_id.is_empty() {
        return String::new();
    }
    if let Some(found) = models.iter().find(|m| m.id == clean_id) {
        let name = found.name.trim();
        if !name.is_empty() {
            let provider = found.provider.trim();
            if !provider.is_empty() {
                let prefix = format!("{provider}/");
                if let Some(rest) = name.strip_prefix(&prefix)
                    && !rest.trim().is_empty()
                {
                    return rest.to_string();
                }
            }
            return name.to_string();
        }
    }
    if let Some(slash_idx) = clean_id.find('/')
        && slash_idx > 0
        && slash_idx.saturating_add(1) < clean_id.len()
    {
        return clean_id[slash_idx.saturating_add(1)..].to_string();
    }
    clean_id.to_string()
}

/// Per-agent model catalogs discovered from live ACP/CLI backends or loaded from cache.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentModelCatalog {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub antigravity: Vec<AgentModelInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opencode: Vec<AgentModelInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub codex: Vec<AgentModelInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cline: Vec<AgentModelInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cursor: Vec<AgentModelInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devin: Vec<AgentModelInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
}

impl AgentModelCatalog {
    /// Returns the discovered model slice for `agent` (empty for unknown agents).
    pub fn models_for(&self, agent: &AgentType) -> &[AgentModelInfo] {
        match agent {
            AgentType::Antigravity => &self.antigravity,
            AgentType::OpenCode => &self.opencode,
            AgentType::Codex => &self.codex,
            AgentType::Cline => &self.cline,
            AgentType::Cursor => &self.cursor,
            AgentType::Devin => &self.devin,
            AgentType::Other(_) => &[],
        }
    }

    fn models_for_mut(&mut self, agent: &AgentType) -> Option<&mut Vec<AgentModelInfo>> {
        match agent {
            AgentType::Antigravity => Some(&mut self.antigravity),
            AgentType::OpenCode => Some(&mut self.opencode),
            AgentType::Codex => Some(&mut self.codex),
            AgentType::Cline => Some(&mut self.cline),
            AgentType::Cursor => Some(&mut self.cursor),
            AgentType::Devin => Some(&mut self.devin),
            AgentType::Other(_) => None,
        }
    }

    /// Returns the default model id for `agent`, preferring entries marked `is_default`.
    pub fn default_model_id_for(&self, agent: &AgentType) -> Option<String> {
        self.models_for(agent)
            .iter()
            .find(|model| model.is_default)
            .map(|model| model.id.clone())
    }

    /// Looks up a model entry by trimmed id for `agent`.
    pub fn find_model(&self, agent: &AgentType, model_id: &str) -> Option<&AgentModelInfo> {
        let target = model_id.trim();
        if target.is_empty() {
            return None;
        }
        self.models_for(agent)
            .iter()
            .find(|model| model.id == target)
    }

    /// Formats a compact model label for `agent` using the catalog when available.
    pub fn format_short_label(&self, agent: &AgentType, model_id: &str) -> String {
        format_model_short_label(model_id, self.models_for(agent))
    }

    /// Replaces `agent`'s model slice when `models` is non-empty.
    ///
    /// Returns `false` without mutating the catalog when `models` is empty so
    /// session-only updates never wipe a cached catalog or global default.
    pub fn set_models_for(
        &mut self,
        agent: &AgentType,
        models: Vec<AgentModelInfo>,
        current_model_id: Option<&str>,
        now_ms: Option<i64>,
    ) -> bool {
        if models.is_empty() {
            return false;
        }
        let mut next = merge_model_lists(&models, &[]);
        if next.is_empty() {
            return false;
        }
        if let Some(current) = current_model_id.map(str::trim).filter(|s| !s.is_empty())
            && next.iter().any(|model| model.id == current)
        {
            for model in &mut next {
                model.is_default = model.id == current;
            }
        }
        let Some(slot) = self.models_for_mut(agent) else {
            return false;
        };
        if *slot == next {
            return false;
        }
        *slot = next;
        if let Some(ts) = now_ms {
            self.updated_at_ms = Some(ts);
        }
        true
    }

    /// Merges `primary` ahead of `agent`'s existing entries (preserving live entries
    /// absent from `primary` while letting `primary` dictate ordering and names).
    pub fn merge_models_for(
        &mut self,
        agent: &AgentType,
        primary: Vec<AgentModelInfo>,
        now_ms: Option<i64>,
    ) -> bool {
        if primary.is_empty() {
            return false;
        }
        let Some(slot) = self.models_for_mut(agent) else {
            return false;
        };
        let next = merge_model_lists(&primary, slot);
        if next.is_empty() || *slot == next {
            return false;
        }
        *slot = next;
        if let Some(ts) = now_ms {
            self.updated_at_ms = Some(ts);
        }
        true
    }

    /// Populates only empty per-agent slices from `cached` so live discoveries are preserved.
    pub fn seed_missing_from(&mut self, cached: AgentModelCatalog) {
        if self.antigravity.is_empty() && !cached.antigravity.is_empty() {
            self.antigravity = cached.antigravity;
        }
        if self.opencode.is_empty() && !cached.opencode.is_empty() {
            self.opencode = cached.opencode;
        }
        if self.codex.is_empty() && !cached.codex.is_empty() {
            self.codex = cached.codex;
        }
        if self.cline.is_empty() && !cached.cline.is_empty() {
            self.cline = cached.cline;
        }
        if self.cursor.is_empty() && !cached.cursor.is_empty() {
            self.cursor = cached.cursor;
        }
        if self.devin.is_empty() && !cached.devin.is_empty() {
            self.devin = cached.devin;
        }
        if self.updated_at_ms.is_none() {
            self.updated_at_ms = cached.updated_at_ms;
        }
    }
}

/// Merges `primary` and `secondary` model slices while preserving primary order,
/// deduplicating by trimmed `id`, filling missing names/providers from `secondary`,
/// and guaranteeing at most one `is_default = true` entry.
pub fn merge_model_lists(
    primary: &[AgentModelInfo],
    secondary: &[AgentModelInfo],
) -> Vec<AgentModelInfo> {
    if primary.is_empty() && secondary.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<AgentModelInfo> =
        Vec::with_capacity(primary.len().saturating_add(secondary.len()));
    let mut index_by_id: HashMap<String, usize> = HashMap::new();
    let mut has_default = false;

    let mut push_entry = |entry: &AgentModelInfo| {
        let id = entry.id.trim();
        if id.is_empty() {
            return;
        }
        let name = {
            let trimmed = entry.name.trim();
            if trimmed.is_empty() { id } else { trimmed }
        };
        let provider = entry.provider.trim();
        if let Some(&idx) = index_by_id.get(id) {
            if (out[idx].name.is_empty() || out[idx].name == out[idx].id) && name != id {
                out[idx].name = name.to_string();
            }
            if out[idx].provider.is_empty() && !provider.is_empty() {
                out[idx].provider = provider.to_string();
            }
            if !has_default && entry.is_default {
                out[idx].is_default = true;
                has_default = true;
            }
            return;
        }
        let is_default = entry.is_default && !has_default;
        if is_default {
            has_default = true;
        }
        index_by_id.insert(id.to_string(), out.len());
        out.push(AgentModelInfo {
            id: id.to_string(),
            name: name.to_string(),
            provider: provider.to_string(),
            is_default,
        });
    };

    for entry in primary {
        push_entry(entry);
    }
    for entry in secondary {
        push_entry(entry);
    }
    out
}

/// Loads the cached [`AgentModelCatalog`] from `state.db`, returning empty default on missing/corrupt data.
pub fn load_cached_model_catalog(store: &SettingsStore) -> AgentModelCatalog {
    let raw = match store.get_kv(MODEL_CATALOG_BUCKET, MODEL_CATALOG_KEY) {
        Ok(Some(raw)) => raw,
        Ok(None) => return AgentModelCatalog::default(),
        Err(err) => {
            eprintln!("[agent-desk] warning: failed to load cached model catalog: {err}");
            return AgentModelCatalog::default();
        }
    };
    match serde_json::from_str::<AgentModelCatalog>(&raw) {
        Ok(catalog) => catalog,
        Err(err) => {
            eprintln!("[agent-desk] warning: ignoring corrupt cached model catalog: {err}");
            AgentModelCatalog::default()
        }
    }
}

/// Persists `catalog` to `state.db` under `model_catalog` / `default`.
pub fn save_cached_model_catalog(
    store: &SettingsStore,
    catalog: &AgentModelCatalog,
) -> Result<(), CoreError> {
    let payload = serde_json::to_string(catalog)
        .map_err(|err| CoreError::Parse(format!("failed to serialize model catalog: {err}")))?;
    store.set_kv(MODEL_CATALOG_BUCKET, MODEL_CATALOG_KEY, &payload)
}

/// Strips ANSI CSI, OSC, charset, and simple mode escape sequences while keeping UTF-8 intact.
pub fn strip_ansi_escapes(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'[' => {
                    i += 2;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                    continue;
                }
                b']' => {
                    i += 2;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                    continue;
                }
                b'(' | b')' => {
                    i = (i + 3).min(bytes.len());
                    continue;
                }
                b'=' | b'>' => {
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses `agy models` CLI output into deduplicated [`AgentModelInfo`] entries.
pub fn parse_agy_models_output(raw: &str) -> Vec<AgentModelInfo> {
    let cleaned = strip_ansi_escapes(raw).replace("\r\n", "\n");
    let mut seen = HashSet::new();
    let mut models = Vec::new();

    for raw_line in cleaned.split('\n') {
        let line = raw_line.rsplit('\r').next().unwrap_or(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let Some((id, name)) = split_agy_model_line(line) else {
            continue;
        };
        if is_agy_models_header(id, name) || !seen.insert(id.to_string()) {
            continue;
        }
        models.push(AgentModelInfo {
            id: id.to_string(),
            name: name.to_string(),
            provider: String::new(),
            is_default: false,
        });
    }
    models
}

fn split_agy_model_line(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let first = *bytes.first()?;
    if !first.is_ascii_alphanumeric() {
        return None;
    }
    let mut id_end = 1usize;
    while id_end < bytes.len() {
        let b = bytes[id_end];
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'-') {
            id_end += 1;
        } else {
            break;
        }
    }
    let rest = &line[id_end..];
    let mut ws_count = 0usize;
    let mut has_tab = false;
    let mut name_start = id_end;
    for (rel_idx, ch) in rest.char_indices() {
        if ch.is_whitespace() {
            ws_count += 1;
            if ch == '\t' {
                has_tab = true;
            }
            name_start = id_end + rel_idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if !has_tab && ws_count < 2 {
        return None;
    }
    let name = line[name_start..].trim();
    if name.is_empty() {
        return None;
    }
    Some((&line[..id_end], name))
}

fn is_agy_models_header(id: &str, name: &str) -> bool {
    if id.eq_ignore_ascii_case("id")
        && (name.eq_ignore_ascii_case("name") || name.eq_ignore_ascii_case("display name"))
    {
        return true;
    }
    if id.eq_ignore_ascii_case("model")
        && (name.eq_ignore_ascii_case("name")
            || name.eq_ignore_ascii_case("display name")
            || name.eq_ignore_ascii_case("description"))
    {
        return true;
    }
    false
}

/// Strips UTF-8 BOM, `//` and `/* ... */` comments, and trailing commas from JSONC text.
pub fn strip_jsonc(raw: &str) -> String {
    let src = raw.strip_prefix('\u{feff}').unwrap_or(raw).as_bytes();
    let no_comments = strip_jsonc_comments(src);
    let no_trailing = strip_trailing_commas(&no_comments);
    String::from_utf8_lossy(&no_trailing).into_owned()
}

fn copy_json_string(src: &[u8], mut i: usize, out: &mut Vec<u8>) -> usize {
    out.push(src[i]);
    i += 1;
    while i < src.len() {
        let c = src[i];
        out.push(c);
        i += 1;
        if c == b'\\' && i < src.len() {
            out.push(src[i]);
            i += 1;
            continue;
        }
        if c == b'"' {
            break;
        }
    }
    i
}

fn strip_jsonc_comments(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    let mut i = 0usize;
    while i < src.len() {
        if src[i] == b'"' {
            i = copy_json_string(src, i, &mut out);
            continue;
        }
        if src[i] == b'/' && i + 1 < src.len() {
            if src[i + 1] == b'/' {
                i += 2;
                while i < src.len() && src[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if src[i + 1] == b'*' {
                i += 2;
                while i + 1 < src.len() && !(src[i] == b'*' && src[i + 1] == b'/') {
                    i += 1;
                }
                if i + 1 < src.len() {
                    i += 2;
                } else {
                    i = src.len();
                }
                out.push(b' ');
                continue;
            }
        }
        out.push(src[i]);
        i += 1;
    }
    out
}

fn strip_trailing_commas(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    let mut i = 0usize;
    while i < src.len() {
        if src[i] == b'"' {
            i = copy_json_string(src, i, &mut out);
            continue;
        }
        if src[i] == b',' {
            let mut j = i + 1;
            while j < src.len() && matches!(src[j], b' ' | b'\t' | b'\n' | b'\r') {
                j += 1;
            }
            if j < src.len() && matches!(src[j], b'}' | b']') {
                i += 1;
                continue;
            }
        }
        out.push(src[i]);
        i += 1;
    }
    out
}

/// Reads the default `"model"` field from `~/.config/opencode/opencode.jsonc` (or an explicit path).
pub fn read_default_opencode_model(config_path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(config_path).ok()?;
    let cleaned = strip_jsonc(&raw);
    let value: Value = serde_json::from_str(&cleaned).ok()?;
    value
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Parses `<provider>/<model>` lines from `opencode models`, marking `default_model` if matched.
pub fn parse_opencode_models_output(raw: &str, default_model: Option<&str>) -> Vec<AgentModelInfo> {
    let cleaned = strip_ansi_escapes(raw).replace("\r\n", "\n");
    let target_default = default_model.map(str::trim).filter(|s| !s.is_empty());
    let mut seen = HashSet::new();
    let mut models = Vec::new();

    for raw_line in cleaned.split('\n') {
        let line = raw_line.trim();
        if line.is_empty() || line.chars().any(char::is_whitespace) {
            continue;
        }
        let Some(slash_idx) = line.find('/') else {
            continue;
        };
        if slash_idx == 0 || slash_idx + 1 >= line.len() {
            continue;
        }
        if !seen.insert(line.to_string()) {
            continue;
        }
        models.push(AgentModelInfo {
            id: line.to_string(),
            name: line[slash_idx + 1..].to_string(),
            provider: line[..slash_idx].to_string(),
            is_default: target_default == Some(line),
        });
    }
    models
}

/// Parses a Cursor ACP `cursor/list_available_models` response payload.
pub fn parse_cursor_available_models(result: &Value) -> Vec<AgentModelInfo> {
    let Some(entries) = result.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let Some(id) = obj
            .get("value")
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if !seen.insert(id.to_string()) {
            continue;
        }
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_string();
        out.push(AgentModelInfo {
            id: id.to_string(),
            name,
            provider: String::new(),
            is_default: id == "default",
        });
    }
    out
}

/// Parses a Codex `model/list` RPC response, skipping hidden models.
pub fn parse_codex_models_list_response(result: &Value) -> Vec<AgentModelInfo> {
    let Some(entries) = result.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        if obj.get("hidden").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        let Some(id) = obj
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                obj.get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
        else {
            continue;
        };
        if !seen.insert(id.to_string()) {
            continue;
        }
        let name = obj
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_string();
        let is_default = obj
            .get("isDefault")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        out.push(AgentModelInfo {
            id: id.to_string(),
            name,
            provider: "openai".to_string(),
            is_default,
        });
    }
    out
}

/// Returns the default Codex CLI local models cache path (`~/.codex/models_cache.json`).
pub fn default_codex_models_cache_path(home_dir: Option<&Path>) -> Option<PathBuf> {
    let home = home_dir?;
    if home.as_os_str().is_empty() {
        return None;
    }
    Some(home.join(".codex").join("models_cache.json"))
}

#[derive(Debug, Deserialize)]
struct CachedCodexModelsFile {
    #[serde(default)]
    models: Vec<CachedCodexModelEntry>,
}

#[derive(Debug, Deserialize)]
struct CachedCodexModelEntry {
    #[serde(default)]
    slug: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    visibility: String,
    #[serde(default)]
    priority: i64,
    #[serde(default)]
    is_default: bool,
}

/// Reads visible Codex models (`visibility == "list"`) sorted stably by `priority` ascending.
pub fn read_cached_codex_models(cache_path: &Path) -> Vec<AgentModelInfo> {
    let Ok(data) = std::fs::read_to_string(cache_path) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<CachedCodexModelsFile>(&data) else {
        return Vec::new();
    };
    let mut visible: Vec<CachedCodexModelEntry> = parsed
        .models
        .into_iter()
        .filter(|entry| {
            entry.visibility.trim().eq_ignore_ascii_case("list") && !entry.slug.trim().is_empty()
        })
        .collect();
    if visible.is_empty() {
        return Vec::new();
    }
    visible.sort_by_key(|entry| entry.priority);

    let mut seen = HashSet::new();
    let mut models = Vec::with_capacity(visible.len());
    let mut has_default = false;
    for entry in visible {
        let id = entry.slug.trim();
        if !seen.insert(id.to_string()) {
            continue;
        }
        let name = {
            let trimmed = entry.display_name.trim();
            if trimmed.is_empty() { id } else { trimmed }
        };
        if entry.is_default {
            has_default = true;
        }
        models.push(AgentModelInfo {
            id: id.to_string(),
            name: name.to_string(),
            provider: "openai".to_string(),
            is_default: entry.is_default,
        });
    }
    if !has_default && let Some(first) = models.first_mut() {
        first.is_default = true;
    }
    models
}

/// Runs `binary` with `args`, draining stdout/stderr on helper threads to prevent pipe deadlocks,
/// and kills the child if it does not finish within `timeout`.
pub fn run_command_with_timeout(
    binary: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<(String, String), CoreError> {
    let mut child = Command::new(binary)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| CoreError::Acp(format!("failed to run `{}`: {err}", binary.display())))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut reader) = stdout_pipe {
            let _ = reader.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut reader) = stderr_pipe {
            let _ = reader.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_handle.join();
                    let _ = stderr_handle.join();
                    return Err(CoreError::Acp(format!(
                        "`{}` timed out after {}s",
                        binary.display(),
                        timeout.as_secs()
                    )));
                }
                thread::sleep(COMMAND_POLL_INTERVAL);
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(CoreError::Acp(format!(
                    "failed waiting on `{}`: {err}",
                    binary.display()
                )));
            }
        }
    };

    let stdout_bytes = stdout_handle.join().unwrap_or_default();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();
    let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();

    if !status.success() {
        let detail = if !stderr.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        if detail.is_empty() {
            return Err(CoreError::Acp(format!(
                "`{}` exited with {status}",
                binary.display()
            )));
        }
        return Err(CoreError::Acp(format!(
            "`{}` exited with {status} ({detail})",
            binary.display()
        )));
    }
    Ok((stdout, stderr))
}

/// Discovers Antigravity models via `<binary> models`.
pub fn discover_antigravity_models(
    binary_path: Option<&Path>,
    timeout: Duration,
) -> Result<Vec<AgentModelInfo>, CoreError> {
    let Some(binary) = binary_path else {
        return Err(CoreError::Acp("agy binary not configured".to_string()));
    };
    let (stdout, stderr) = run_command_with_timeout(binary, &["models"], timeout)?;
    let mut models = parse_agy_models_output(&stdout);
    if models.is_empty() && !stderr.trim().is_empty() {
        models = parse_agy_models_output(&stderr);
    }
    Ok(models)
}

/// Discovers OpenCode models via `<binary> models` and marks the default from `opencode.jsonc`.
pub fn discover_opencode_models(
    binary_path: Option<&Path>,
    home_dir: Option<&Path>,
    timeout: Duration,
) -> Result<Vec<AgentModelInfo>, CoreError> {
    let Some(binary) = binary_path else {
        return Err(CoreError::Acp("opencode binary not configured".to_string()));
    };
    let (stdout, _stderr) = run_command_with_timeout(binary, &["models"], timeout)?;
    let default_model = home_dir
        .filter(|h| !h.as_os_str().is_empty())
        .and_then(|home| {
            read_default_opencode_model(
                &home.join(".config").join("opencode").join("opencode.jsonc"),
            )
        });
    Ok(parse_opencode_models_output(
        &stdout,
        default_model.as_deref(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("agent-desk-model-catalog-{label}-{nanos}-{seq}"));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write script");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&path).expect("meta").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&path, perms).expect("chmod");
        }
        path
    }

    fn model(id: &str, name: &str, provider: &str, is_default: bool) -> AgentModelInfo {
        AgentModelInfo {
            id: id.to_string(),
            name: name.to_string(),
            provider: provider.to_string(),
            is_default,
        }
    }

    #[test]
    fn strip_ansi_escapes_removes_csi_osc_charset_and_preserves_utf8() {
        let input =
            "\x1b[32mXin chào\x1b[0m \x1b]0;title\x07\x1b(B\x1b=\x1b]8;;https://ex\x1b\\OK\x1b>";
        assert_eq!(strip_ansi_escapes(input), "Xin chào OK");
    }

    #[test]
    fn parse_agy_models_output_handles_ansi_spinner_headers_and_dupes() {
        let raw = "\
\x1b[2KLoading...\r\x1b[36mID              Display Name\x1b[0m\r\n\
model           Description\n\
gemini-2.5-pro    Gemini 2.5 Pro\n\
gemini-2.5-pro    Duplicate Ignored\n\
claude-sonnet-4  Claude Sonnet 4\n\
malformed single space\n\
";
        assert_eq!(
            parse_agy_models_output(raw),
            vec![
                model("gemini-2.5-pro", "Gemini 2.5 Pro", "", false),
                model("claude-sonnet-4", "Claude Sonnet 4", "", false),
            ]
        );
    }

    #[test]
    fn parse_agy_models_output_parses_piped_tsv_and_ignores_single_space_prose() {
        let raw = "\
\r\x1b[2KFetching available models...\r\
ID\tNAME\n\
Fetching available models...\n\
gemini-4-neon-high\tGemini Neon (High)\n\
gemini-4-carbon-medium\tGemini Carbon (Medium)\n\
gemini-4-neon-high\tDuplicate\n\
";
        assert_eq!(
            parse_agy_models_output(raw),
            vec![
                model("gemini-4-neon-high", "Gemini Neon (High)", "", false),
                model(
                    "gemini-4-carbon-medium",
                    "Gemini Carbon (Medium)",
                    "",
                    false
                ),
            ]
        );
    }

    #[test]
    fn strip_jsonc_and_read_default_opencode_model() {
        let dir = TempDir::new("opencode-cfg");
        let cfg = dir.path().join("opencode.jsonc");
        std::fs::write(
            &cfg,
            "\u{feff}{\n  // line comment with https://example.com\n  \"note\": \"keep // and /* not */\",\n  /* block */\n  \"model\": \"anthropic/claude-sonnet-4\",\n}",
        )
        .expect("write config");
        assert_eq!(
            read_default_opencode_model(&cfg).as_deref(),
            Some("anthropic/claude-sonnet-4")
        );
        assert_eq!(
            read_default_opencode_model(&dir.path().join("missing.jsonc")),
            None
        );
    }

    #[test]
    fn parse_opencode_models_output_extracts_provider_and_marks_default() {
        let raw = "\x1b[32mFetching models...\x1b[0m\n\
anthropic/claude-sonnet-4\n\
anthropic/claude-sonnet-4\n\
openai/gpt-5\n\
invalid-no-slash\n\
/leading-slash\n\
trailing-slash/\n";
        assert_eq!(
            parse_opencode_models_output(raw, Some("openai/gpt-5")),
            vec![
                model(
                    "anthropic/claude-sonnet-4",
                    "claude-sonnet-4",
                    "anthropic",
                    false
                ),
                model("openai/gpt-5", "gpt-5", "openai", true),
            ]
        );
    }

    #[test]
    fn parse_cursor_available_models_dedupes_and_marks_default() {
        let payload = json!({
            "models": [
                { "value": "default", "name": "Auto" },
                { "value": "grok-4", "name": "Grok 4" },
                { "value": "grok-4", "name": "Dup" },
                { "id": "grok-mini" }
            ]
        });
        assert_eq!(
            parse_cursor_available_models(&payload),
            vec![
                model("default", "Auto", "", true),
                model("grok-4", "Grok 4", "", false),
                model("grok-mini", "grok-mini", "", false),
            ]
        );
    }

    #[test]
    fn parse_codex_models_list_response_skips_hidden_and_sets_provider() {
        let payload = json!({
            "data": [
                { "model": "hidden-m", "displayName": "Hidden", "hidden": true },
                { "model": "gpt-5-codex", "displayName": "GPT-5 Codex", "isDefault": true },
                { "id": "gpt-5-mini", "displayName": "" },
                { "model": "gpt-5-codex", "displayName": "Dup" }
            ]
        });
        assert_eq!(
            parse_codex_models_list_response(&payload),
            vec![
                model("gpt-5-codex", "GPT-5 Codex", "openai", true),
                model("gpt-5-mini", "gpt-5-mini", "openai", false),
            ]
        );
    }

    #[test]
    fn read_cached_codex_models_filters_sorts_and_defaults_first_when_absent() {
        let dir = TempDir::new("codex-cache");
        let path = dir.path().join("models_cache.json");
        std::fs::write(
            &path,
            json!({
                "models": [
                    { "slug": "hidden", "display_name": "Hidden", "visibility": "hide", "priority": 1 },
                    { "slug": "b-model", "display_name": "Model B", "visibility": "list", "priority": 20 },
                    { "slug": "a-model", "display_name": "Model A", "visibility": "LIST", "priority": 10 }
                ]
            })
            .to_string(),
        )
        .expect("write cache");
        assert_eq!(
            read_cached_codex_models(&path),
            vec![
                model("a-model", "Model A", "openai", true),
                model("b-model", "Model B", "openai", false),
            ]
        );
    }

    #[test]
    fn merge_model_lists_and_catalog_operations_preserve_primary_and_ignore_empty() {
        let merged = merge_model_lists(
            &[
                model("m1", "m1", "", false),
                model("m2", "Model 2", "p2", true),
            ],
            &[
                model("m1", "Model 1", "p1", true),
                model("m3", "Model 3", "p3", true),
            ],
        );
        assert_eq!(
            merged,
            vec![
                model("m1", "Model 1", "p1", false),
                model("m2", "Model 2", "p2", true),
                model("m3", "Model 3", "p3", false),
            ]
        );

        let mut catalog = AgentModelCatalog::default();
        assert!(catalog.set_models_for(
            &AgentType::Antigravity,
            vec![model("a1", "A1", "", true), model("a2", "A2", "", false)],
            None,
            Some(100)
        ));
        assert!(!catalog.set_models_for(
            &AgentType::Antigravity,
            Vec::new(),
            Some("a2"),
            Some(200)
        ));
        assert_eq!(
            catalog
                .default_model_id_for(&AgentType::Antigravity)
                .as_deref(),
            Some("a1")
        );
        assert!(catalog.merge_models_for(
            &AgentType::Antigravity,
            vec![model("a2", "A2 New", "", false)],
            Some(300)
        ));
        assert_eq!(
            catalog.models_for(&AgentType::Antigravity),
            &[
                model("a2", "A2 New", "", false),
                model("a1", "A1", "", true)
            ]
        );

        let mut seeded = AgentModelCatalog::default();
        seeded.set_models_for(
            &AgentType::Codex,
            vec![model("c1", "C1", "openai", true)],
            None,
            Some(400),
        );
        let mut target = catalog.clone();
        target.seed_missing_from(seeded);
        assert_eq!(target.models_for(&AgentType::Antigravity).len(), 2);
        assert_eq!(target.models_for(&AgentType::Codex).len(), 1);
    }

    #[test]
    fn state_db_cache_round_trips_and_tolerates_corrupt_payload() {
        let dir = TempDir::new("db");
        let store = SettingsStore::open(dir.path().join("state.db")).expect("open db");
        assert_eq!(
            load_cached_model_catalog(&store),
            AgentModelCatalog::default()
        );

        let mut catalog = AgentModelCatalog::default();
        catalog.set_models_for(
            &AgentType::OpenCode,
            vec![model("openai/gpt-5", "gpt-5", "openai", true)],
            None,
            Some(1234),
        );
        save_cached_model_catalog(&store, &catalog).expect("save catalog");
        assert_eq!(load_cached_model_catalog(&store), catalog);

        store
            .set_kv(MODEL_CATALOG_BUCKET, MODEL_CATALOG_KEY, "{not valid json")
            .expect("corrupt payload");
        assert_eq!(
            load_cached_model_catalog(&store),
            AgentModelCatalog::default()
        );
    }

    #[cfg(unix)]
    #[test]
    fn discover_antigravity_and_opencode_and_timeout_work_with_fake_scripts() {
        let dir = TempDir::new("scripts");
        let agy = write_script(
            dir.path(),
            "agy",
            "#!/bin/sh\necho 'ID   Name'\necho 'gemini-2.5-pro   Gemini 2.5 Pro'\n",
        );
        let agy_models =
            discover_antigravity_models(Some(&agy), Duration::from_secs(5)).expect("agy discover");
        assert_eq!(
            agy_models,
            vec![model("gemini-2.5-pro", "Gemini 2.5 Pro", "", false)]
        );

        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".config/opencode")).expect("mk oc dir");
        std::fs::write(
            home.join(".config/opencode/opencode.jsonc"),
            "{ \"model\": \"anthropic/claude-opus-4\" }",
        )
        .expect("write oc cfg");
        let oc = write_script(
            dir.path(),
            "opencode",
            "#!/bin/sh\necho 'anthropic/claude-opus-4'\necho 'openai/gpt-5'\n",
        );
        let oc_models = discover_opencode_models(Some(&oc), Some(&home), Duration::from_secs(5))
            .expect("opencode discover");
        assert_eq!(
            oc_models,
            vec![
                model(
                    "anthropic/claude-opus-4",
                    "claude-opus-4",
                    "anthropic",
                    true
                ),
                model("openai/gpt-5", "gpt-5", "openai", false),
            ]
        );

        let sleeper = write_script(dir.path(), "slow", "#!/bin/sh\nsleep 5\n");
        let err = run_command_with_timeout(&sleeper, &[], Duration::from_millis(120))
            .expect_err("timeout expected");
        assert!(
            err.to_string().contains("timed out"),
            "unexpected err: {err}"
        );
    }

    #[test]
    fn format_model_short_label_uses_catalog_name_and_strips_provider_prefix() {
        let models = vec![
            model("openai/gpt-5.2", "openai/GPT 5.2", "openai", true),
            model(
                "anthropic/claude-opus-4",
                "Claude Opus 4",
                "anthropic",
                false,
            ),
            model("gemini-2.5-pro", "Gemini 2.5 Pro", "", false),
        ];

        assert_eq!(
            format_model_short_label("openai/gpt-5.2", &models),
            "GPT 5.2"
        );
        assert_eq!(
            format_model_short_label("anthropic/claude-opus-4", &models),
            "Claude Opus 4"
        );
        assert_eq!(
            format_model_short_label("gemini-2.5-pro", &models),
            "Gemini 2.5 Pro"
        );
        // Unknown catalog entry falls back to stripping provider prefix before `/`.
        assert_eq!(
            format_model_short_label("openrouter/deepseek-r1", &models),
            "deepseek-r1"
        );
        // Plain ID without slash is preserved.
        assert_eq!(
            format_model_short_label("codex-mini", &models),
            "codex-mini"
        );
        assert_eq!(format_model_short_label("   ", &models), "");
    }
}
