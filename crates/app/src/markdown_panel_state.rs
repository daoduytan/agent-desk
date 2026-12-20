//! Pure state, tool-step chip extraction, and workspace-contained I/O for
//! the Desktop `MarkdownPanel` (Wave 4).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use agent_desk_core::models::ChatMessage;
use agent_desk_core::workspace_files::{
    resolve_workspace_regular_file, validate_attachment_workspace_root,
};
use serde_json::Value;

/// Maximum Markdown file size loaded or saved through the panel (2 MiB).
pub const MAX_MARKDOWN_PANEL_BYTES: u64 = 2 * 1024 * 1024;
const MAX_MARKDOWN_TOOL_CHIPS: usize = 8;
const MAX_RECENT_MARKDOWN_FILES: usize = 12;

/// Returns `true` when `path` ends with `.md` or `.markdown` (case-insensitive).
pub fn is_markdown_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

/// Action badge displayed on a `MarkdownFileChip` below a `ToolGroup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkdownToolFileAction {
    Created,
    Updated,
}

impl MarkdownToolFileAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Created => "Created",
            Self::Updated => "Updated",
        }
    }
}

/// One clickable Markdown file chip extracted from a `ToolGroup`'s tool steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownToolFileChip {
    pub path: String,
    pub name: String,
    pub action: MarkdownToolFileAction,
}

fn file_basename(path: &str) -> String {
    let clean = path.replace('\\', "/");
    clean
        .rsplit('/')
        .find(|seg| !seg.is_empty())
        .unwrap_or(clean.as_str())
        .to_string()
}

fn normalize_chip_key(path: &str) -> String {
    path.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_ascii_lowercase()
}

/// Extracts up to 8 deduplicated Markdown file chips from the given tool-step indices.
pub fn extract_markdown_tool_files(
    messages: &[ChatMessage],
    indices: &[usize],
) -> Vec<MarkdownToolFileChip> {
    let mut chips: Vec<MarkdownToolFileChip> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut push_chip = |raw_path: &str, action: MarkdownToolFileAction| {
        if chips.len() >= MAX_MARKDOWN_TOOL_CHIPS {
            return;
        }
        let path = raw_path.trim();
        if !is_markdown_path(path) {
            return;
        }
        let key = normalize_chip_key(path);
        if key.is_empty() || !seen.insert(key) {
            return;
        }
        chips.push(MarkdownToolFileChip {
            path: path.to_string(),
            name: file_basename(path),
            action,
        });
    };

    for &idx in indices {
        let Some(msg) = messages.get(idx) else {
            continue;
        };
        let args_raw = msg.tool_args.trim();
        if args_raw.is_empty() {
            continue;
        }
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(args_raw) else {
            continue;
        };
        let tool = msg.tool_name.trim().to_ascii_lowercase();
        match tool.as_str() {
            "file_change" => {
                if let Some(arr) = map.get("paths").and_then(Value::as_array) {
                    for item in arr {
                        if let Some(p) = item.as_str() {
                            push_chip(p, MarkdownToolFileAction::Updated);
                        }
                    }
                } else if let Some(arr) = map.get("changes").and_then(Value::as_array) {
                    for item in arr {
                        if let Some(p) = item.get("path").and_then(Value::as_str) {
                            let is_add = item
                                .get("kind")
                                .or_else(|| item.get("status"))
                                .and_then(Value::as_str)
                                .is_some_and(|s| {
                                    let l = s.to_ascii_lowercase();
                                    l == "add" || l == "added" || l == "create" || l == "created"
                                });
                            push_chip(
                                p,
                                if is_add {
                                    MarkdownToolFileAction::Created
                                } else {
                                    MarkdownToolFileAction::Updated
                                },
                            );
                        }
                    }
                }
            }
            "write_file" | "write_to_file" | "create_file" => {
                let overwrite = map
                    .get("Overwrite")
                    .or_else(|| map.get("overwrite"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if let Some(p) = map
                    .get("Path")
                    .or_else(|| map.get("TargetFile"))
                    .or_else(|| map.get("path"))
                    .and_then(Value::as_str)
                {
                    push_chip(
                        p,
                        if overwrite {
                            MarkdownToolFileAction::Updated
                        } else {
                            MarkdownToolFileAction::Created
                        },
                    );
                }
            }
            "edit_file" | "replace_file_content" | "multi_replace_file_content" => {
                if let Some(p) = map
                    .get("Path")
                    .or_else(|| map.get("TargetFile"))
                    .or_else(|| map.get("path"))
                    .and_then(Value::as_str)
                {
                    push_chip(p, MarkdownToolFileAction::Updated);
                }
            }
            _ => {}
        }
    }

    chips
}

/// Loaded Markdown document metadata and UTF-8 body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedMarkdownDoc {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub content: String,
    pub size_bytes: u64,
}

/// Display mode for the Desktop `MarkdownPanel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MarkdownPanelMode {
    #[default]
    Read,
    Edit,
}

/// Pure UI state backing the Desktop `MarkdownPanel`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MarkdownPanelState {
    pub session_id: Option<String>,
    pub workspace_path: Option<String>,
    pub rel_path: Option<String>,
    pub doc: Option<LoadedMarkdownDoc>,
    pub mode: MarkdownPanelMode,
    pub dirty: bool,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub recent_files: Vec<String>,
}

impl MarkdownPanelState {
    pub fn is_open(&self) -> bool {
        self.session_id.is_some() && self.rel_path.is_some()
    }

    pub fn is_open_for_session(&self, session_id: &str) -> bool {
        self.is_open() && self.session_id.as_deref() == Some(session_id)
    }

    fn record_recent(&mut self, rel_path: &str) {
        self.recent_files.retain(|p| p != rel_path);
        self.recent_files.insert(0, rel_path.to_string());
        self.recent_files.truncate(MAX_RECENT_MARKDOWN_FILES);
    }

    pub fn open_doc(&mut self, session_id: String, workspace_path: String, doc: LoadedMarkdownDoc) {
        let same_session = self.session_id.as_deref() == Some(session_id.as_str());
        if !same_session {
            self.recent_files.clear();
        }
        let rel = doc.rel_path.clone();
        self.session_id = Some(session_id);
        self.workspace_path = Some(workspace_path);
        self.rel_path = Some(rel.clone());
        self.doc = Some(doc);
        self.mode = MarkdownPanelMode::Read;
        self.dirty = false;
        self.error = None;
        self.notice = None;
        self.record_recent(&rel);
    }

    pub fn open_error(
        &mut self,
        session_id: String,
        workspace_path: String,
        rel_path: String,
        err: String,
    ) {
        let same_session = self.session_id.as_deref() == Some(session_id.as_str());
        if !same_session {
            self.recent_files.clear();
        }
        self.session_id = Some(session_id);
        self.workspace_path = Some(workspace_path);
        self.rel_path = Some(rel_path);
        self.doc = None;
        self.mode = MarkdownPanelMode::Read;
        self.dirty = false;
        self.error = Some(err);
        self.notice = None;
    }

    pub fn set_mode(&mut self, mode: MarkdownPanelMode) {
        self.mode = mode;
        self.notice = None;
    }

    pub fn mark_dirty(&mut self, editor_content: &str) {
        self.dirty = self
            .doc
            .as_ref()
            .is_some_and(|d| d.content != editor_content);
        if self.dirty {
            self.notice = None;
        }
    }

    pub fn mark_saved(&mut self, doc: LoadedMarkdownDoc) {
        self.rel_path = Some(doc.rel_path.clone());
        self.doc = Some(doc);
        self.dirty = false;
        self.error = None;
        self.notice = Some("Saved".to_string());
    }

    pub fn close(&mut self) {
        *self = Self::default();
    }
}

fn validate_and_resolve_markdown(
    workspace_path: &str,
    raw_rel: &str,
) -> Result<(String, PathBuf, fs::Metadata), String> {
    let ws = workspace_path.trim();
    if ws.is_empty() {
        return Err("Session has no workspace path.".to_string());
    }
    let root = validate_attachment_workspace_root(ws, None, None)
        .map_err(|err| format!("Invalid workspace root: {err}"))?;
    let trimmed = raw_rel.trim();
    if trimmed.is_empty() {
        return Err("File path is empty.".to_string());
    }
    let rel_input = Path::new(trimmed)
        .strip_prefix(&root)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| trimmed.to_string());

    let (_cleaned, resolved_rel, abs_path, meta) =
        resolve_workspace_regular_file(&root, &rel_input, None)
            .map_err(|err| format!("Cannot access file: {err}"))?;
    if !is_markdown_path(&resolved_rel) {
        return Err("Only .md and .markdown files can be opened in MarkdownPanel.".to_string());
    }
    Ok((resolved_rel, abs_path, meta))
}

/// Loads a workspace-contained Markdown file, rejecting traversal, symlinks outside
/// the root, secret files, non-Markdown extensions, and files exceeding 2 MiB.
pub fn load_workspace_markdown_file(
    workspace_path: &str,
    raw_rel: &str,
) -> Result<LoadedMarkdownDoc, String> {
    let (rel_path, abs_path, meta) = validate_and_resolve_markdown(workspace_path, raw_rel)?;
    if meta.len() > MAX_MARKDOWN_PANEL_BYTES {
        return Err("Markdown file exceeds the 2 MiB display limit.".to_string());
    }
    let content = fs::read_to_string(&abs_path)
        .map_err(|err| format!("Failed to read Markdown file: {err}"))?;
    Ok(LoadedMarkdownDoc {
        rel_path,
        abs_path,
        size_bytes: meta.len(),
        content,
    })
}

/// Writes edited Markdown content back to a re-validated workspace-contained `.md` file.
pub fn save_workspace_markdown_file(
    workspace_path: &str,
    raw_rel: &str,
    content: &str,
) -> Result<LoadedMarkdownDoc, String> {
    let (rel_path, abs_path, _meta) = validate_and_resolve_markdown(workspace_path, raw_rel)?;
    let byte_len = content.len() as u64;
    if byte_len > MAX_MARKDOWN_PANEL_BYTES {
        return Err("Markdown content exceeds the 2 MiB save limit.".to_string());
    }
    fs::write(&abs_path, content).map_err(|err| format!("Failed to save Markdown file: {err}"))?;
    Ok(LoadedMarkdownDoc {
        rel_path,
        abs_path,
        content: content.to_string(),
        size_bytes: byte_len,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-mdpanel-{tag}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn is_markdown_path_and_extract_markdown_tool_files_dedupes_and_classifies() {
        assert!(is_markdown_path("README.md"));
        assert!(is_markdown_path("docs/DESIGN.MARKDOWN"));
        assert!(!is_markdown_path("src/main.rs"));
        assert!(!is_markdown_path(""));

        let msgs = vec![
            ChatMessage {
                tool_name: "write_file".into(),
                tool_args: r#"{"Path":"docs/spec.md"}"#.into(),
                ..Default::default()
            },
            ChatMessage {
                tool_name: "edit_file".into(),
                tool_args: r#"{"Path":"docs/spec.md"}"#.into(),
                ..Default::default()
            },
            ChatMessage {
                tool_name: "write_file".into(),
                tool_args: r#"{"Path":"docs/notes.markdown","Overwrite":true}"#.into(),
                ..Default::default()
            },
            ChatMessage {
                tool_name: "file_change".into(),
                tool_args: r#"{"paths":["src/lib.rs","README.md"]}"#.into(),
                ..Default::default()
            },
        ];

        let chips = extract_markdown_tool_files(&msgs, &[0, 1, 2, 3]);
        assert_eq!(chips.len(), 3);
        assert_eq!(chips[0].name, "spec.md");
        assert_eq!(chips[0].action, MarkdownToolFileAction::Created);
        assert_eq!(chips[1].name, "notes.markdown");
        assert_eq!(chips[1].action, MarkdownToolFileAction::Updated);
        assert_eq!(chips[2].name, "README.md");
        assert_eq!(chips[2].action, MarkdownToolFileAction::Updated);
    }

    #[test]
    fn load_and_save_workspace_markdown_file_enforces_containment_and_markdown_ext() {
        let dir = TempDir::new("io");
        let root = dir.path();
        fs::create_dir_all(root.join("docs")).expect("docs");
        fs::write(root.join("docs/guide.md"), "# Hello").expect("write md");
        fs::write(root.join("main.rs"), "fn main() {}").expect("write rs");
        fs::write(root.join(".env"), "SECRET=1").expect("write env");
        let ws = root.to_string_lossy().to_string();

        let loaded = load_workspace_markdown_file(&ws, "docs/guide.md").expect("load md");
        assert_eq!(loaded.rel_path, "docs/guide.md");
        assert_eq!(loaded.content, "# Hello");

        let saved = save_workspace_markdown_file(&ws, "docs/guide.md", "# Updated").expect("save");
        assert_eq!(saved.content, "# Updated");
        assert_eq!(
            fs::read_to_string(root.join("docs/guide.md")).expect("read back"),
            "# Updated"
        );

        assert!(load_workspace_markdown_file(&ws, "../escape.md").is_err());
        assert!(load_workspace_markdown_file(&ws, "main.rs").is_err());
        assert!(load_workspace_markdown_file(&ws, ".env").is_err());
        assert!(save_workspace_markdown_file(&ws, "main.rs", "bad").is_err());
    }

    #[test]
    fn markdown_panel_state_lifecycle_and_recent_tabs() {
        let mut st = MarkdownPanelState::default();
        assert!(!st.is_open());

        let doc1 = LoadedMarkdownDoc {
            rel_path: "a.md".into(),
            abs_path: PathBuf::from("/tmp/a.md"),
            content: "alpha".into(),
            size_bytes: 5,
        };
        st.open_doc("s1".into(), "/tmp".into(), doc1.clone());
        assert!(st.is_open_for_session("s1"));
        assert!(!st.is_open_for_session("s2"));
        assert_eq!(st.recent_files, vec!["a.md".to_string()]);

        st.set_mode(MarkdownPanelMode::Edit);
        st.mark_dirty("alpha edited");
        assert!(st.dirty);
        st.mark_dirty("alpha");
        assert!(!st.dirty);

        st.mark_dirty("alpha saved");
        st.mark_saved(LoadedMarkdownDoc {
            content: "alpha saved".into(),
            ..doc1
        });
        assert!(!st.dirty);
        assert_eq!(st.notice.as_deref(), Some("Saved"));

        let doc2 = LoadedMarkdownDoc {
            rel_path: "b.md".into(),
            abs_path: PathBuf::from("/tmp/b.md"),
            content: "beta".into(),
            size_bytes: 4,
        };
        st.open_doc("s1".into(), "/tmp".into(), doc2);
        assert_eq!(
            st.recent_files,
            vec!["b.md".to_string(), "a.md".to_string()]
        );

        st.close();
        assert!(!st.is_open());
        assert!(st.recent_files.is_empty());
    }
}
