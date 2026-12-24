//! Pure state, tool-step chip extraction, and session-scoped file I/O for the
//! Desktop Session Files Split Panel (`MarkdownPanel` + `CodeReadView` +
//! Inline Review Comments & Review Tray).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use agent_desk_core::gitdiff::FileLineChanges;
use agent_desk_core::models::{ChatMessage, Session};
pub use agent_desk_core::session_files::{
    MarkdownReviewBlock, ReviewComment, SaveSessionFileRequest, SaveSessionFileResponse,
    SessionFileContentResponse, SessionFileContext, SessionFileEntry, SessionFileError,
    SessionFileKind, SessionFileListResponse, SessionFileScope, format_language_label,
    format_review_prompt, is_markdown_path, list_session_files, read_session_file,
    save_session_file, split_markdown_blocks_with_lines,
};
use agent_desk_core::workspace::WorkspacePaths;
use serde_json::Value;

const MAX_MARKDOWN_TOOL_CHIPS: usize = 8;
const MAX_RECENT_MARKDOWN_FILES: usize = 12;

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
        let path = raw_path.trim().trim_matches('"').trim();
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
        let tool_lower = msg.tool_name.trim().to_ascii_lowercase();
        let is_create_tool = matches!(
            tool_lower.as_str(),
            "write_file" | "write_to_file" | "create_file" | "write"
        );
        let is_edit_tool = matches!(
            tool_lower.as_str(),
            "edit_file"
                | "edit"
                | "replace_file_content"
                | "multi_replace_file_content"
                | "file_change"
                | "patch"
                | "apply_patch"
        );
        if !is_create_tool && !is_edit_tool {
            continue;
        }
        let Ok(parsed) = serde_json::from_str::<Value>(&msg.tool_args) else {
            continue;
        };
        let Some(obj) = parsed.as_object() else {
            continue;
        };

        if let Some(changes) = obj.get("changes").and_then(Value::as_array) {
            for change in changes {
                if let Some(c_obj) = change.as_object()
                    && let Some(p) = c_obj
                        .get("path")
                        .or_else(|| c_obj.get("filePath"))
                        .or_else(|| c_obj.get("targetFile"))
                        .and_then(Value::as_str)
                {
                    let kind = c_obj
                        .get("kind")
                        .or_else(|| c_obj.get("type"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let action = if kind.contains("add") || kind.contains("create") {
                        MarkdownToolFileAction::Created
                    } else {
                        MarkdownToolFileAction::Updated
                    };
                    push_chip(p, action);
                }
            }
        }

        let overwrite = obj
            .get("Overwrite")
            .or_else(|| obj.get("overwrite"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let single_action = if is_create_tool && !overwrite {
            MarkdownToolFileAction::Created
        } else {
            MarkdownToolFileAction::Updated
        };
        for key in [
            "TargetFile",
            "targetFile",
            "target_file",
            "Path",
            "path",
            "filePath",
            "file_path",
            "AbsolutePath",
            "absolutePath",
            "file",
            "filename",
        ] {
            if let Some(p) = obj.get(key).and_then(Value::as_str) {
                push_chip(p, single_action);
                break;
            }
        }

        if let Some(patch_text) = obj
            .get("patchText")
            .or_else(|| obj.get("patch"))
            .and_then(Value::as_str)
        {
            for line in patch_text.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix("*** Add File:") {
                    push_chip(rest, MarkdownToolFileAction::Created);
                } else if let Some(rest) = trimmed.strip_prefix("*** Update File:") {
                    push_chip(rest, MarkdownToolFileAction::Updated);
                }
            }
        }
    }

    chips
}

/// Filter applied to the session file browser inside the right-split panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionFileFilter {
    #[default]
    All,
    Markdown,
    Code,
}

impl SessionFileFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Markdown => "Markdown",
            Self::Code => "Code",
        }
    }
}

/// Display mode for Markdown files inside the right-split panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MarkdownPanelMode {
    #[default]
    Read,
    Edit,
}

/// Active inline comment composer anchor inside either a Markdown block or `CodeReadView`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineCommentDraft {
    pub start_line: usize,
    pub end_line: usize,
    pub heading: Option<String>,
    pub quote: String,
}

/// Lightweight cache key identifying which document content and language the
/// cached syntax highlights were produced for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxCacheKey {
    pub doc_hash: String,
    pub language: String,
}

/// Pure UI state backing the Desktop Session Files Split Panel (`MarkdownPanel`
/// + `CodeReadView` + Inline Review Comments & Review Tray).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MarkdownPanelState {
    pub open: bool,
    pub session_id: Option<String>,
    pub workspace_path: Option<String>,
    pub rel_path: Option<String>,
    pub doc: Option<SessionFileContentResponse>,
    pub files: Vec<SessionFileEntry>,
    pub file_filter: SessionFileFilter,
    pub file_list_open: bool,
    pub mode: MarkdownPanelMode,
    pub dirty: bool,
    pub conflict: Option<SessionFileContentResponse>,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub last_saved_agent_path: Option<String>,
    pub active_line: Option<usize>,
    pub active_end_line: Option<usize>,
    pub recent_files: Vec<String>,
    /// Pending review comments keyed by `session_id -> canonical_path -> Vec<ReviewComment>`.
    pub comments_by_session: HashMap<String, HashMap<String, Vec<ReviewComment>>>,
    pub comment_draft: Option<InlineCommentDraft>,
    pub editing_comment_id: Option<String>,
    pub code_anchor_line: Option<usize>,
    pub tray_expanded: bool,
    pub next_comment_seq: u64,
    /// Git working-tree line changes mapped for the currently open file.
    pub git_line_changes: Option<FileLineChanges>,
    /// Cache key (`doc hash` + `language`) for the currently open file's syntax
    /// highlights so the render layer can reuse or invalidate them.
    pub syntax_cache_key: Option<SyntaxCacheKey>,
}

impl MarkdownPanelState {
    pub fn is_open(&self) -> bool {
        self.open && self.session_id.is_some()
    }

    pub fn is_open_for_session(&self, session_id: &str) -> bool {
        self.is_open() && self.session_id.as_deref() == Some(session_id)
    }

    pub fn is_code_doc(&self) -> bool {
        self.doc
            .as_ref()
            .is_some_and(|d| d.read_only || d.kind == SessionFileKind::Code)
    }

    fn record_recent(&mut self, canonical_path: &str) {
        self.recent_files.retain(|p| p != canonical_path);
        self.recent_files.insert(0, canonical_path.to_string());
        self.recent_files.truncate(MAX_RECENT_MARKDOWN_FILES);
    }

    fn switch_session_if_needed(&mut self, session_id: &str) {
        if self.session_id.as_deref() != Some(session_id) {
            self.recent_files.clear();
            self.files.clear();
            self.file_filter = SessionFileFilter::All;
            self.rel_path = None;
            self.doc = None;
            self.dirty = false;
            self.conflict = None;
            self.error = None;
            self.notice = None;
            self.last_saved_agent_path = None;
            self.active_line = None;
            self.active_end_line = None;
            self.comment_draft = None;
            self.editing_comment_id = None;
            self.code_anchor_line = None;
            self.tray_expanded = false;
            self.git_line_changes = None;
            self.syntax_cache_key = None;
        }
    }

    pub fn set_files(&mut self, session_id: &str, files: Vec<SessionFileEntry>) {
        if self.session_id.as_deref() == Some(session_id) || !self.open {
            self.files = files;
        }
    }

    pub fn filtered_files(&self) -> Vec<&SessionFileEntry> {
        self.files
            .iter()
            .filter(|f| match self.file_filter {
                SessionFileFilter::All => true,
                SessionFileFilter::Markdown => f.kind == SessionFileKind::Markdown,
                SessionFileFilter::Code => f.kind == SessionFileKind::Code,
            })
            .collect()
    }

    pub fn open_files_browser(
        &mut self,
        session_id: String,
        workspace_path: String,
        files: Vec<SessionFileEntry>,
    ) {
        self.switch_session_if_needed(&session_id);
        self.open = true;
        self.session_id = Some(session_id);
        self.workspace_path = Some(workspace_path);
        self.files = files;
        self.file_list_open = self.doc.is_none();
        self.error = None;
    }

    pub fn open_doc(
        &mut self,
        session_id: String,
        workspace_path: String,
        doc: SessionFileContentResponse,
        line: Option<usize>,
        end_line: Option<usize>,
    ) {
        self.switch_session_if_needed(&session_id);
        let canonical = doc.path.clone();
        let next_kind = doc.kind;
        self.syntax_cache_key = Some(SyntaxCacheKey {
            doc_hash: doc.hash.clone(),
            language: doc.language.clone(),
        });
        self.git_line_changes = None;
        self.open = true;
        self.session_id = Some(session_id);
        self.workspace_path = Some(workspace_path);
        self.rel_path = Some(canonical.clone());
        self.doc = Some(doc);
        self.mode = MarkdownPanelMode::Read;
        self.dirty = false;
        self.conflict = None;
        self.error = None;
        self.notice = None;
        self.file_list_open = false;
        self.comment_draft = None;
        self.editing_comment_id = None;
        self.code_anchor_line = line;
        self.active_line = line;
        self.active_end_line = end_line.filter(|&e| line.is_some_and(|s| e > s));
        if (self.file_filter == SessionFileFilter::Markdown && next_kind == SessionFileKind::Code)
            || (self.file_filter == SessionFileFilter::Code
                && next_kind == SessionFileKind::Markdown)
        {
            self.file_filter = SessionFileFilter::All;
        }
        self.record_recent(&canonical);
    }

    pub fn open_error(
        &mut self,
        session_id: String,
        workspace_path: String,
        rel_path: String,
        err: String,
    ) {
        self.switch_session_if_needed(&session_id);
        self.open = true;
        self.session_id = Some(session_id);
        self.workspace_path = Some(workspace_path);
        self.rel_path = Some(rel_path);
        self.doc = None;
        self.mode = MarkdownPanelMode::Read;
        self.dirty = false;
        self.conflict = None;
        self.error = Some(err);
        self.notice = None;
        self.file_list_open = false;
        self.active_line = None;
        self.active_end_line = None;
        self.comment_draft = None;
        self.editing_comment_id = None;
        self.git_line_changes = None;
        self.syntax_cache_key = None;
    }

    /// Caches [`FileLineChanges`] for the currently open file. `path` must match
    /// the open document's canonical path so stale async results cannot clobber
    /// a newer file.
    // Consumed by the file-viewer Git gutter integration task.
    #[allow(dead_code)]
    pub fn set_git_line_changes(&mut self, path: &str, changes: FileLineChanges) {
        if self.rel_path.as_deref() == Some(path) {
            self.git_line_changes = Some(changes);
        }
    }

    pub fn set_mode(&mut self, mode: MarkdownPanelMode) {
        if mode == MarkdownPanelMode::Edit && self.is_code_doc() {
            return;
        }
        self.mode = mode;
        self.notice = None;
        if mode == MarkdownPanelMode::Edit {
            self.comment_draft = None;
            self.editing_comment_id = None;
        }
    }

    pub fn mark_dirty(&mut self, editor_content: &str) {
        if self.is_code_doc() {
            self.dirty = false;
            return;
        }
        self.dirty = self
            .doc
            .as_ref()
            .is_some_and(|d| d.content != editor_content);
        if self.dirty {
            self.notice = None;
        }
    }

    pub fn mark_saved(&mut self, saved: SaveSessionFileResponse, new_content: String) {
        if let Some(doc) = self.doc.as_mut() {
            doc.path = saved.path.clone();
            doc.content = new_content;
            doc.hash = saved.hash;
            doc.size_bytes = saved.size_bytes;
            doc.updated_at = saved.updated_at;
            self.last_saved_agent_path = Some(doc.agent_path.clone());
        }
        self.rel_path = Some(saved.path);
        self.syntax_cache_key = self.doc.as_ref().map(|d| SyntaxCacheKey {
            doc_hash: d.hash.clone(),
            language: d.language.clone(),
        });
        // Saved content shifts working-tree lines, so cached Git line changes
        // and the syntax highlight cache no longer apply.
        self.git_line_changes = None;
        self.dirty = false;
        self.conflict = None;
        self.error = None;
        self.notice = Some("Saved".to_string());
    }

    pub fn set_conflict(&mut self, current: SessionFileContentResponse) {
        self.conflict = Some(current);
        self.notice = None;
        self.error = None;
    }

    pub fn resolve_conflict_reload(&mut self) -> Option<String> {
        let current = self.conflict.take()?;
        let text = current.content.clone();
        self.rel_path = Some(current.path.clone());
        self.syntax_cache_key = Some(SyntaxCacheKey {
            doc_hash: current.hash.clone(),
            language: current.language.clone(),
        });
        self.doc = Some(current);
        self.git_line_changes = None;
        self.dirty = false;
        self.error = None;
        self.notice = Some("Reloaded latest version from disk".to_string());
        Some(text)
    }

    pub fn comments_for_active(&self) -> &[ReviewComment] {
        let (Some(sid), Some(path)) = (self.session_id.as_deref(), self.rel_path.as_deref()) else {
            return &[];
        };
        self.comments_by_session
            .get(sid)
            .and_then(|by_path| by_path.get(path))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn total_comments_for_session(&self, session_id: &str) -> usize {
        self.comments_by_session
            .get(session_id)
            .map(|by_path| by_path.values().map(Vec::len).sum())
            .unwrap_or(0)
    }

    pub fn has_dirty_or_comments_for_session(&self, session_id: &str) -> bool {
        let dirty_here = self.dirty && self.session_id.as_deref() == Some(session_id);
        dirty_here || self.total_comments_for_session(session_id) > 0
    }

    pub fn select_code_line(&mut self, line: usize, extend_shift: bool) -> (usize, usize) {
        let clamped = line.max(1);
        let (start, end) = if extend_shift && let Some(anchor) = self.code_anchor_line {
            if clamped < anchor {
                (clamped, anchor)
            } else {
                (anchor, clamped)
            }
        } else {
            self.code_anchor_line = Some(clamped);
            (clamped, clamped)
        };
        self.active_line = Some(start);
        self.active_end_line = (end > start).then_some(end);
        (start, end)
    }

    pub fn begin_comment(&mut self, draft: InlineCommentDraft) {
        self.editing_comment_id = None;
        self.active_line = Some(draft.start_line);
        self.active_end_line = (draft.end_line > draft.start_line).then_some(draft.end_line);
        self.comment_draft = Some(draft);
    }

    pub fn add_comment(&mut self, body: String, now_ms: i64) -> Option<ReviewComment> {
        let clean_body = body.trim().to_string();
        if clean_body.is_empty() {
            return None;
        }
        let sid = self.session_id.clone()?;
        let path = self.rel_path.clone()?;
        let draft = self.comment_draft.take()?;
        self.next_comment_seq = self.next_comment_seq.saturating_add(1);
        let comment = ReviewComment {
            id: format!("rc-{}-{now_ms}", self.next_comment_seq),
            file_path: path.clone(),
            start_line: draft.start_line,
            end_line: draft.end_line.max(draft.start_line),
            heading: draft.heading,
            quote: draft.quote,
            body: clean_body,
            created_at: now_ms,
        };
        self.comments_by_session
            .entry(sid)
            .or_default()
            .entry(path)
            .or_default()
            .push(comment.clone());
        Some(comment)
    }

    pub fn update_comment(&mut self, comment_id: &str, body: String) -> bool {
        let clean = body.trim();
        if clean.is_empty() {
            return false;
        }
        let (Some(sid), Some(path)) = (self.session_id.clone(), self.rel_path.clone()) else {
            return false;
        };
        let Some(list) = self
            .comments_by_session
            .get_mut(&sid)
            .and_then(|m| m.get_mut(&path))
        else {
            return false;
        };
        if let Some(item) = list.iter_mut().find(|c| c.id == comment_id) {
            item.body = clean.to_string();
            self.editing_comment_id = None;
            return true;
        }
        false
    }

    pub fn delete_comment(&mut self, comment_id: &str) -> bool {
        let (Some(sid), Some(path)) = (self.session_id.clone(), self.rel_path.clone()) else {
            return false;
        };
        let Some(by_path) = self.comments_by_session.get_mut(&sid) else {
            return false;
        };
        let Some(list) = by_path.get_mut(&path) else {
            return false;
        };
        let before = list.len();
        list.retain(|c| c.id != comment_id);
        let removed = list.len() != before;
        if list.is_empty() {
            by_path.remove(&path);
        }
        if self.editing_comment_id.as_deref() == Some(comment_id) {
            self.editing_comment_id = None;
        }
        removed
    }

    pub fn clear_active_comments(&mut self) {
        if let (Some(sid), Some(path)) = (self.session_id.clone(), self.rel_path.clone())
            && let Some(by_path) = self.comments_by_session.get_mut(&sid)
        {
            by_path.remove(&path);
        }
        self.comment_draft = None;
        self.editing_comment_id = None;
        self.tray_expanded = false;
    }

    pub fn build_review_prompt(&self, overall_note: Option<&str>) -> String {
        let agent_path = self
            .doc
            .as_ref()
            .map(|d| d.agent_path.as_str())
            .or(self.rel_path.as_deref())
            .unwrap_or("document.md");
        format_review_prompt(agent_path, self.comments_for_active(), overall_note)
    }

    pub fn jump_to_line(&mut self, start_line: usize, end_line: Option<usize>) {
        self.mode = MarkdownPanelMode::Read;
        self.active_line = Some(start_line.max(1));
        self.active_end_line = end_line.filter(|&e| e > start_line.max(1));
    }

    /// Closes the right-split panel while keeping pending review comments per session.
    pub fn close(&mut self) {
        self.open = false;
        self.file_list_open = false;
        self.comment_draft = None;
        self.editing_comment_id = None;
        self.conflict = None;
        self.error = None;
        self.notice = None;
    }
}

/// Lists discovered session files via `agent_desk_core::session_files`.
pub fn load_session_files_for_panel(
    paths: &WorkspacePaths,
    session: &Session,
    messages: &[ChatMessage],
    allowed_roots: Option<&[PathBuf]>,
) -> Result<SessionFileListResponse, SessionFileError> {
    let ctx = SessionFileContext {
        paths,
        session,
        messages,
        allowed_workspace_roots: allowed_roots,
        home_dir: None,
    };
    list_session_files(&ctx, None)
}

/// Reads a session file (Markdown or read-only Code) via `agent_desk_core::session_files`.
pub fn load_session_file_for_panel(
    paths: &WorkspacePaths,
    session: &Session,
    raw_path: &str,
    allowed_roots: Option<&[PathBuf]>,
) -> Result<SessionFileContentResponse, SessionFileError> {
    let ctx = SessionFileContext {
        paths,
        session,
        messages: &[],
        allowed_workspace_roots: allowed_roots,
        home_dir: None,
    };
    read_session_file(&ctx, raw_path, None)?
        .ok_or_else(|| SessionFileError::NotFound("file not found".to_string()))
}

/// Saves a Markdown file with SHA-256 optimistic concurrency check (`force` to overwrite conflict).
pub fn save_session_file_for_panel(
    paths: &WorkspacePaths,
    session: &Session,
    req: &SaveSessionFileRequest,
    allowed_roots: Option<&[PathBuf]>,
) -> Result<SaveSessionFileResponse, SessionFileError> {
    let ctx = SessionFileContext {
        paths,
        session,
        messages: &[],
        allowed_workspace_roots: allowed_roots,
        home_dir: None,
    };
    save_session_file(&ctx, req)
}

/// Builds a concise prompt notifying the agent about edits saved to a Markdown file.
pub fn format_notify_edits_prompt(agent_path: &str) -> String {
    let target = agent_path.trim();
    format!(
        "I've updated `{target}` on disk. Please review the latest file contents before continuing."
    )
}

/// Helper for code line slicing used by `CodeReadView` quote extraction.
pub fn extract_code_lines_quote(content: &str, start_line: usize, end_line: usize) -> String {
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    if lines.is_empty() {
        return String::new();
    }
    let s = start_line.max(1).min(lines.len());
    let e = end_line.max(s).min(lines.len());
    lines[(s - 1)..=(e - 1)].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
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

    fn make_doc(path: &str, kind: SessionFileKind, content: &str) -> SessionFileContentResponse {
        SessionFileContentResponse {
            session_id: "s1".to_string(),
            path: path.to_string(),
            display_path: path.to_string(),
            agent_path: path.to_string(),
            name: file_basename(path),
            scope: SessionFileScope::Workspace,
            kind,
            language: if kind == SessionFileKind::Markdown {
                "markdown".to_string()
            } else {
                "rust".to_string()
            },
            read_only: kind == SessionFileKind::Code,
            content: content.to_string(),
            hash: "hash-1".to_string(),
            size_bytes: content.len() as i64,
            updated_at: None,
            exists: true,
        }
    }

    #[test]
    fn extract_markdown_tool_files_dedupes_and_classifies() {
        assert!(is_markdown_path("README.md"));
        assert!(is_markdown_path("docs/DESIGN.MARKDOWN"));
        assert!(!is_markdown_path("src/main.rs"));

        let msgs = vec![
            ChatMessage {
                tool_name: "write_file".to_string(),
                tool_args: r#"{"Path":"docs/spec.md","Overwrite":false}"#.to_string(),
                ..Default::default()
            },
            ChatMessage {
                tool_name: "edit_file".to_string(),
                tool_args: r#"{"Path":"docs/spec.md"}"#.to_string(),
                ..Default::default()
            },
            ChatMessage {
                tool_name: "file_change".to_string(),
                tool_args:
                    r#"{"changes":[{"path":"README.md","kind":"modify"},{"path":"src/lib.rs","kind":"modify"}]}"#
                        .to_string(),
                ..Default::default()
            },
        ];
        let chips = extract_markdown_tool_files(&msgs, &[0, 1, 2]);
        assert_eq!(chips.len(), 2);
        assert_eq!(chips[0].path, "docs/spec.md");
        assert_eq!(chips[0].action, MarkdownToolFileAction::Created);
        assert_eq!(chips[1].path, "README.md");
        assert_eq!(chips[1].action, MarkdownToolFileAction::Updated);
    }

    #[test]
    fn code_doc_is_readonly_and_supports_shift_line_range_and_review_comments() {
        let mut st = MarkdownPanelState::default();
        let code_doc = make_doc(
            "src/main.rs",
            SessionFileKind::Code,
            "fn a() {}\nfn b() {}\nfn c() {}\n",
        );
        st.open_doc("s1".into(), "/ws".into(), code_doc, Some(2), Some(3));
        assert!(st.is_open_for_session("s1"));
        assert!(st.is_code_doc());
        assert_eq!(st.active_line, Some(2));
        assert_eq!(st.active_end_line, Some(3));

        // Code docs cannot enter Edit mode.
        st.set_mode(MarkdownPanelMode::Edit);
        assert_eq!(st.mode, MarkdownPanelMode::Read);

        // Click line 1 then Shift+click line 3 selects 1..=3.
        assert_eq!(st.select_code_line(1, false), (1, 1));
        assert_eq!(st.select_code_line(3, true), (1, 3));
        assert_eq!(st.active_line, Some(1));
        assert_eq!(st.active_end_line, Some(3));

        // Add, edit, format, and delete review comments isolated by session.
        st.begin_comment(InlineCommentDraft {
            start_line: 1,
            end_line: 3,
            heading: None,
            quote: extract_code_lines_quote("fn a() {}\nfn b() {}\nfn c() {}\n", 1, 3),
        });
        let added = st.add_comment("Split into helper".into(), 1000).unwrap();
        assert_eq!(st.comments_for_active().len(), 1);
        assert_eq!(st.total_comments_for_session("s1"), 1);
        assert_eq!(st.total_comments_for_session("s2"), 0);

        assert!(st.update_comment(&added.id, "Extract module".into()));
        let prompt = st.build_review_prompt(Some("Keep public API"));
        assert!(prompt.contains("src/main.rs"));
        assert!(prompt.contains("**Lines 1–3**"));
        assert!(prompt.contains("Extract module"));
        assert!(prompt.contains("Overall note: Keep public API"));

        // Closing preserves comments; switching to another session isolates them.
        st.close();
        assert!(!st.is_open());
        assert_eq!(st.total_comments_for_session("s1"), 1);

        let md_s2 = make_doc("README.md", SessionFileKind::Markdown, "# Hi\n");
        st.open_doc("s2".into(), "/ws".into(), md_s2, None, None);
        assert_eq!(st.comments_for_active().len(), 0);
        assert_eq!(st.total_comments_for_session("s1"), 1);

        // Reopen s1 and delete comment cleanly.
        let code_doc2 = make_doc("src/main.rs", SessionFileKind::Code, "fn a() {}\n");
        st.open_doc("s1".into(), "/ws".into(), code_doc2, None, None);
        assert_eq!(st.comments_for_active().len(), 1);
        assert!(st.delete_comment(&added.id));
        assert_eq!(st.comments_for_active().len(), 0);
    }

    fn sample_line_changes(additions: usize) -> FileLineChanges {
        FileLineChanges {
            status: Some(agent_desk_core::gitdiff::DiffFileStatus::Modified),
            additions,
            deletions: 0,
            lines: std::collections::BTreeMap::from([(
                2usize,
                agent_desk_core::gitdiff::LineChangeKind::Added,
            )]),
            deleted_markers: Vec::new(),
            truncated: false,
        }
    }

    #[test]
    fn git_line_changes_and_syntax_key_reset_across_open_reload_error_and_session_switch() {
        let mut st = MarkdownPanelState::default();
        let doc_a = make_doc("src/a.rs", SessionFileKind::Code, "fn a() {}\n");
        st.open_doc("s1".into(), "/ws".into(), doc_a, None, None);

        // open_doc seeds the syntax cache key and clears git line changes.
        assert_eq!(
            st.syntax_cache_key,
            Some(SyntaxCacheKey {
                doc_hash: "hash-1".to_string(),
                language: "rust".to_string(),
            })
        );
        assert!(st.git_line_changes.is_none());

        // Caching is keyed to the open document path.
        st.set_git_line_changes("src/a.rs", sample_line_changes(3));
        assert_eq!(st.git_line_changes.as_ref().map(|c| c.additions), Some(3));
        st.set_git_line_changes("src/other.rs", sample_line_changes(9));
        assert_eq!(st.git_line_changes.as_ref().map(|c| c.additions), Some(3));

        // Reloading the same file clears the stale cache so fresh data can be set.
        let mut doc_a2 = make_doc("src/a.rs", SessionFileKind::Code, "fn a() {}\nfn b() {}\n");
        doc_a2.hash = "hash-2".to_string();
        st.open_doc("s1".into(), "/ws".into(), doc_a2, None, None);
        assert!(st.git_line_changes.is_none());
        assert_eq!(
            st.syntax_cache_key.as_ref().map(|k| k.doc_hash.as_str()),
            Some("hash-2")
        );
        st.set_git_line_changes("src/a.rs", sample_line_changes(5));
        assert_eq!(st.git_line_changes.as_ref().map(|c| c.additions), Some(5));

        // Opening a different file in the same session clears stale data.
        let doc_b = make_doc("src/b.rs", SessionFileKind::Code, "fn b() {}\n");
        st.open_doc("s1".into(), "/ws".into(), doc_b, None, None);
        assert!(st.git_line_changes.is_none());
        st.set_git_line_changes("src/b.rs", sample_line_changes(1));
        assert!(st.git_line_changes.is_some());

        // open_error clears both caches.
        st.open_error(
            "s1".into(),
            "/ws".into(),
            "src/b.rs".into(),
            "boom".to_string(),
        );
        assert!(st.git_line_changes.is_none());
        assert!(st.syntax_cache_key.is_none());

        // Switching sessions clears caches via switch_session_if_needed.
        let doc_c = make_doc("src/c.rs", SessionFileKind::Code, "fn c() {}\n");
        st.open_doc("s1".into(), "/ws".into(), doc_c, None, None);
        st.set_git_line_changes("src/c.rs", sample_line_changes(2));
        let doc_d = make_doc("src/d.rs", SessionFileKind::Code, "fn d() {}\n");
        st.open_doc("s2".into(), "/ws".into(), doc_d, None, None);
        assert!(st.git_line_changes.is_none());
        assert!(st.is_open_for_session("s2"));
    }

    #[test]
    fn markdown_save_conflict_and_reload_roundtrip() {
        let dir = TempDir::new("conflict");
        let ws = dir.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("plan.md"), "# V1\n").unwrap();

        let paths = WorkspacePaths::from_home(dir.path());
        let session = Session {
            id: "s1".to_string(),
            workspace_path: ws.to_string_lossy().to_string(),
            ..Default::default()
        };

        let doc1 = load_session_file_for_panel(&paths, &session, "plan.md", None).unwrap();
        let mut st = MarkdownPanelState::default();
        st.open_doc(
            "s1".into(),
            session.workspace_path.clone(),
            doc1.clone(),
            None,
            None,
        );
        st.set_mode(MarkdownPanelMode::Edit);
        st.mark_dirty("# Local Edit\n");
        assert!(st.dirty);

        // External disk modification causes Conflict.
        fs::write(ws.join("plan.md"), "# Disk V2\n").unwrap();
        let err = save_session_file_for_panel(
            &paths,
            &session,
            &SaveSessionFileRequest {
                path: "plan.md".into(),
                content: "# Local Edit\n".into(),
                expected_hash: doc1.hash.clone(),
                force: false,
            },
            None,
        )
        .unwrap_err();
        let SessionFileError::Conflict { current } = err else {
            panic!("expected conflict");
        };
        st.set_conflict(*current);
        assert!(st.conflict.is_some());

        let reloaded = st.resolve_conflict_reload().unwrap();
        assert_eq!(reloaded, "# Disk V2\n");
        assert!(!st.dirty);
        assert!(st.conflict.is_none());
    }
}
