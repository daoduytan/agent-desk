//! Pure, GPU-free state for composer prompt attachments and `@` workspace-file mentions.
//!
//! Everything in this module is plain Rust data + helpers so it can be unit tested
//! without a GPUI `Window`/`App`. `WorkspaceState` owns an [`AttachmentUiState`];
//! `view.rs` wires it to GPUI events (Task 6).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;

use agent_desk_core::attachments::{
    ATTACHMENT_KIND_UPLOAD, ATTACHMENT_KIND_WORKSPACE, MAX_PROMPT_ATTACHMENTS,
};
use agent_desk_core::models::PromptAttachment;
use agent_desk_core::workspace_files::WorkspaceFileEntry;

/// Lifecycle of a single composer attachment chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ComposerAttachmentStatus {
    /// Attachment metadata resolved and ready to submit.
    #[default]
    Ready,
    /// Upload/resolve failed; item blocks submission until removed.
    Error,
}

/// One attachment chip in a composer draft or queue edit buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerAttachmentItem {
    pub client_id: u64,
    pub status: ComposerAttachmentStatus,
    pub attachment: Option<PromptAttachment>,
    pub local_path: Option<PathBuf>,
    pub error_message: Option<String>,
    pub name: String,
    pub is_image: bool,
    pub size_bytes: i64,
}

impl ComposerAttachmentItem {
    /// Builds a `Ready` item wrapping an already-uploaded attachment record.
    pub fn ready_upload(
        client_id: u64,
        attachment: PromptAttachment,
        local_path: Option<PathBuf>,
    ) -> Self {
        let name = attachment.name.clone();
        let is_image = attachment.is_image;
        let size_bytes = attachment.size_bytes;
        Self {
            client_id,
            status: ComposerAttachmentStatus::Ready,
            attachment: Some(attachment),
            local_path,
            error_message: None,
            name,
            is_image,
            size_bytes,
        }
    }

    /// Builds a `Ready` item for a `@`-mentioned workspace file.
    pub fn ready_workspace(client_id: u64, entry: &WorkspaceFileEntry) -> Self {
        let attachment = workspace_attachment_for_entry(entry);
        Self {
            client_id,
            status: ComposerAttachmentStatus::Ready,
            attachment: Some(attachment),
            local_path: None,
            error_message: None,
            name: entry.name.clone(),
            is_image: entry.is_image,
            size_bytes: entry.size_bytes,
        }
    }

    /// Builds an `Error` placeholder chip (failed upload/pick).
    pub fn error(
        client_id: u64,
        name: impl Into<String>,
        error_message: impl Into<String>,
        is_image: bool,
        size_bytes: i64,
    ) -> Self {
        Self {
            client_id,
            status: ComposerAttachmentStatus::Error,
            attachment: None,
            local_path: None,
            error_message: Some(error_message.into()),
            name: name.into(),
            is_image,
            size_bytes,
        }
    }

    /// `true` when this item references a workspace (`@`) attachment.
    pub fn is_workspace_attachment(&self) -> bool {
        self.attachment
            .as_ref()
            .map(|att| att.kind == ATTACHMENT_KIND_WORKSPACE)
            .unwrap_or(false)
    }

    /// `true` when this item references an uploaded (`upload`) attachment.
    pub fn is_upload_attachment(&self) -> bool {
        self.attachment
            .as_ref()
            .map(|att| att.kind == ATTACHMENT_KIND_UPLOAD)
            .unwrap_or(false)
    }
}

/// Errors produced by pure attachment-state helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentStateError {
    /// Adding/merging would exceed [`MAX_PROMPT_ATTACHMENTS`].
    TooManyAttachments,
}

impl fmt::Display for AttachmentStateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyAttachments => {
                write!(
                    f,
                    "Tối đa {MAX_PROMPT_ATTACHMENTS} tệp đính kèm mỗi tin nhắn"
                )
            }
        }
    }
}

impl std::error::Error for AttachmentStateError {}

/// Which composer surface a draft attachment list belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerDraftContext<'a> {
    /// Brand-new session draft (no parent, no branch).
    New,
    /// Sub-session draft spawned under `parent_session_id`.
    SubSession { parent_session_id: &'a str },
    /// Branch draft snapshotting `session_id` at `step_index`.
    Branch {
        session_id: &'a str,
        step_index: i64,
    },
    /// Regular chat composer bound to an existing `session_id`.
    Session { session_id: &'a str },
}

/// An active `@` mention query detected just before the composer cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveAtMentionQuery {
    /// Byte offset of the `@` trigger character.
    pub start_byte: usize,
    /// Byte offset of the cursor (end of the query text).
    pub end_byte: usize,
    /// Query text between `@` and the cursor.
    pub query: String,
}

/// Popup state for the `@` workspace-file mention picker.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AtMentionPopupState {
    pub query: Option<ActiveAtMentionQuery>,
    pub items: Vec<WorkspaceFileEntry>,
    pub truncated: bool,
    pub loading: bool,
    pub selected_index: usize,
    pub error: Option<String>,
    pub request_seq: u64,
}

impl AtMentionPopupState {
    /// Moves the highlighted row by `delta`, wrapping around the item list.
    pub fn move_selection(&mut self, delta: i32) {
        if self.items.is_empty() {
            self.selected_index = 0;
            return;
        }
        let len = self.items.len() as i64;
        let next = (self.selected_index as i64 + i64::from(delta)).rem_euclid(len);
        self.selected_index = next as usize;
    }

    /// Currently highlighted workspace file entry, if any.
    pub fn selected_entry(&self) -> Option<&WorkspaceFileEntry> {
        self.items.get(self.selected_index)
    }

    /// Closes the popup and clears transient results.
    pub fn dismiss(&mut self) {
        self.query = None;
        self.items.clear();
        self.truncated = false;
        self.loading = false;
        self.selected_index = 0;
        self.error = None;
    }

    /// `true` while the composer should route Up/Down/Enter/Tab/Escape to the popup.
    pub fn should_capture_keys(&self) -> bool {
        self.query.is_some()
    }
}

/// Attachment UI state owned by [`crate::state::WorkspaceState`].
#[derive(Debug, Clone, Default)]
pub struct AttachmentUiState {
    /// Draft chips keyed by [`draft_key_for_context`] (`"new"`, `"sub:.."`, ...).
    pub draft_attachments_by_key: HashMap<String, Vec<ComposerAttachmentItem>>,
    /// Live `@` mention popup state.
    pub at_mention: AtMentionPopupState,
    /// Monotonic client id source for chips.
    pub next_client_id: u64,
    /// Last workspace path seen for the `"new"` draft (workspace-chip pruning).
    last_new_draft_workspace_path: Option<String>,
}

impl AttachmentUiState {
    /// Maps a composer context to its stable draft-attachment key.
    pub fn draft_key_for_context(ctx: &ComposerDraftContext<'_>) -> String {
        match ctx {
            ComposerDraftContext::New => "new".to_string(),
            ComposerDraftContext::SubSession { parent_session_id } => {
                format!("sub:{parent_session_id}")
            }
            ComposerDraftContext::Branch {
                session_id,
                step_index,
            } => format!("branch:{session_id}:{step_index}"),
            ComposerDraftContext::Session { session_id } => format!("session:{session_id}"),
        }
    }

    /// Returns the chip list for `key` (empty slice when absent).
    pub fn items_for_key(&self, key: &str) -> &[ComposerAttachmentItem] {
        self.draft_attachments_by_key
            .get(key)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Synchronizes the `"new"` draft's workspace path; on change, drops stale
    /// `workspace` chips (keeps `upload` chips) to mirror `NewSessionSheet`.
    pub fn sync_new_draft_workspace(&mut self, workspace_path: &str) {
        let normalized = workspace_path.trim().to_string();
        if self.last_new_draft_workspace_path.as_deref() == Some(normalized.as_str()) {
            return;
        }
        if let Some(items) = self.draft_attachments_by_key.get_mut("new") {
            items.retain(|item| !item.is_workspace_attachment());
        }
        self.last_new_draft_workspace_path = Some(normalized);
    }

    /// Appends a `Ready` item under `key`, assigning the next client id.
    /// Fails with [`AttachmentStateError::TooManyAttachments`] at the cap.
    pub fn add_ready_item(
        &mut self,
        key: &str,
        mut item: ComposerAttachmentItem,
    ) -> Result<u64, AttachmentStateError> {
        if self.items_for_key(key).len() >= MAX_PROMPT_ATTACHMENTS {
            return Err(AttachmentStateError::TooManyAttachments);
        }
        let client_id = self.alloc_client_id();
        item.client_id = client_id;
        self.draft_attachments_by_key
            .entry(key.to_string())
            .or_default()
            .push(item);
        Ok(client_id)
    }

    /// Appends an `Error` chip under `key`.
    pub fn add_error_item(
        &mut self,
        key: &str,
        name: impl Into<String>,
        error_message: impl Into<String>,
        is_image: bool,
        size_bytes: i64,
    ) -> Result<u64, AttachmentStateError> {
        self.add_ready_item(
            key,
            ComposerAttachmentItem::error(0, name, error_message, is_image, size_bytes),
        )
    }

    /// Removes the chip with `client_id` under `key`.
    pub fn remove_item(&mut self, key: &str, client_id: u64) -> Option<ComposerAttachmentItem> {
        let items = self.draft_attachments_by_key.get_mut(key)?;
        let idx = items.iter().position(|item| item.client_id == client_id)?;
        let removed = items.remove(idx);
        if items.is_empty() {
            self.draft_attachments_by_key.remove(key);
        }
        Some(removed)
    }

    /// Drops every chip stored under `key`.
    pub fn clear_key(&mut self, key: &str) {
        self.draft_attachments_by_key.remove(key);
    }

    /// Removes and returns every chip stored under `key`.
    pub fn take_key(&mut self, key: &str) -> Vec<ComposerAttachmentItem> {
        self.draft_attachments_by_key
            .remove(key)
            .unwrap_or_default()
    }

    /// Restores previously taken chips under `key` (used on dispatch rollback),
    /// skipping any chip whose attachment is already present under `key` and
    /// respecting [`MAX_PROMPT_ATTACHMENTS`].
    pub fn restore_items_preserving_existing(
        &mut self,
        key: &str,
        items: Vec<ComposerAttachmentItem>,
    ) {
        if items.is_empty() {
            return;
        }
        let mut seen: HashSet<String> = self
            .items_for_key(key)
            .iter()
            .filter_map(|item| item.attachment.as_ref().map(attachment_dedupe_key))
            .collect();
        for item in items {
            if let Some(att) = item.attachment.as_ref()
                && !seen.insert(attachment_dedupe_key(att))
            {
                continue;
            }
            if self.add_ready_item(key, item).is_err() {
                break;
            }
        }
    }

    /// Collects every `upload` attachment id that must stay protected from the
    /// orphan-draft sweeper: all draft chips plus `queued_attachments` (the
    /// attachments carried by in-memory [`crate::state::QueuedPrompt`]s).
    pub fn collect_protected_upload_ids<'a, I>(&self, queued_attachments: I) -> HashSet<String>
    where
        I: IntoIterator<Item = &'a PromptAttachment>,
    {
        let mut ids = HashSet::new();
        for items in self.draft_attachments_by_key.values() {
            for item in items {
                if let Some(att) = item.attachment.as_ref()
                    && att.kind == ATTACHMENT_KIND_UPLOAD
                    && !att.id.is_empty()
                {
                    ids.insert(att.id.clone());
                }
            }
        }
        for att in queued_attachments {
            if att.kind == ATTACHMENT_KIND_UPLOAD && !att.id.is_empty() {
                ids.insert(att.id.clone());
            }
        }
        ids
    }

    fn alloc_client_id(&mut self) -> u64 {
        let id = self.next_client_id.max(1);
        self.next_client_id = self.next_client_id.saturating_add(1).max(1);
        id
    }
}

/// Returns `true` when `items` already contains a workspace chip for
/// `entry.rel_path` (dedupe key for `@` mentions).
pub fn has_workspace_attachment_for(items: &[ComposerAttachmentItem], rel_path: &str) -> bool {
    items.iter().any(|item| {
        item.attachment
            .as_ref()
            .map(|att| att.kind == ATTACHMENT_KIND_WORKSPACE && att.rel_path == rel_path)
            .unwrap_or(false)
    })
}

/// Pushes a `Ready` workspace chip built from `entry` unless `items` already
/// references the same `rel_path` or is at [`MAX_PROMPT_ATTACHMENTS`].
/// Returns `true` when the item was added.
#[cfg(test)]
pub fn dedupe_workspace_attachment(
    items: &mut Vec<ComposerAttachmentItem>,
    entry: &WorkspaceFileEntry,
    client_id: u64,
) -> bool {
    if items.len() >= MAX_PROMPT_ATTACHMENTS || has_workspace_attachment_for(items, &entry.rel_path)
    {
        return false;
    }
    items.push(ComposerAttachmentItem::ready_workspace(client_id, entry));
    true
}

/// Builds the `workspace`-kind [`PromptAttachment`] for a picked `@` file.
pub fn workspace_attachment_for_entry(entry: &WorkspaceFileEntry) -> PromptAttachment {
    PromptAttachment {
        id: String::new(),
        kind: ATTACHMENT_KIND_WORKSPACE.to_string(),
        name: entry.name.clone(),
        rel_path: entry.rel_path.clone(),
        mime_type: entry.mime_type.clone(),
        size_bytes: entry.size_bytes,
        is_image: entry.is_image,
    }
}

/// `true` when `items` already contains an attachment sharing `att`'s dedupe
/// key (upload id / workspace rel_path / fallback kind+id+rel_path).
pub fn has_prompt_attachment(items: &[PromptAttachment], att: &PromptAttachment) -> bool {
    let key = attachment_dedupe_key(att);
    items
        .iter()
        .any(|existing| attachment_dedupe_key(existing) == key)
}

/// Stable dedupe key for a [`PromptAttachment`]: uploads dedupe by `id`,
/// workspace files by `rel_path`, anything else by kind+id+rel_path.
fn attachment_dedupe_key(att: &PromptAttachment) -> String {
    if att.kind == ATTACHMENT_KIND_UPLOAD && !att.id.is_empty() {
        format!("upload:{}", att.id)
    } else if att.kind == ATTACHMENT_KIND_WORKSPACE && !att.rel_path.is_empty() {
        format!("workspace:{}", att.rel_path)
    } else {
        format!("other:{}:{}:{}", att.kind, att.id, att.rel_path)
    }
}

/// Merges `queued` attachments into `existing` deduplicated by upload id /
/// workspace rel_path, preserving order (existing first). Returns
/// [`AttachmentStateError::TooManyAttachments`] without modifying either slice
/// when the unique count would exceed [`MAX_PROMPT_ATTACHMENTS`].
pub fn merge_queued_attachments(
    existing: &[PromptAttachment],
    queued: &[PromptAttachment],
) -> Result<Vec<PromptAttachment>, AttachmentStateError> {
    let mut merged: Vec<PromptAttachment> = Vec::with_capacity(existing.len() + queued.len());
    let mut seen: HashSet<String> = HashSet::new();
    for att in existing.iter().chain(queued.iter()) {
        if seen.insert(attachment_dedupe_key(att)) {
            merged.push(att.clone());
        }
    }
    if merged.len() > MAX_PROMPT_ATTACHMENTS {
        return Err(AttachmentStateError::TooManyAttachments);
    }
    Ok(merged)
}

/// Pure submit-eligibility check shared by Chat / New / Sub / Branch composers.
///
/// * `false` while any chip is in [`ComposerAttachmentStatus::Error`].
/// * Otherwise `true` when prompt text, chips, or a workflow attach exist.
///   Stage 2E-2 lifts the earlier mutual exclusion: composer attachments may be
///   combined with an attached workflow (merged into the run payload).
pub fn can_submit_composer(
    prompt: &str,
    items: &[ComposerAttachmentItem],
    has_workflow_attach: bool,
) -> bool {
    if items
        .iter()
        .any(|item| item.status == ComposerAttachmentStatus::Error)
    {
        return false;
    }
    !prompt.trim().is_empty() || !items.is_empty() || has_workflow_attach
}

/// Human-readable attachment size (`"512 B"`, `"1.5 KB"`, `"12 MB"`); `""` for
/// negative/invalid sizes. Mirrors `formatAttachmentSize` in `web/`.
pub fn format_attachment_size(size_bytes: i64) -> String {
    if size_bytes < 0 {
        return String::new();
    }
    let bytes = size_bytes as u64;
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    if bytes < 1024 * 1024 {
        let kb = bytes as f64 / 1024.0;
        if kb >= 10.0 {
            format!("{} KB", kb.round() as u64)
        } else {
            format!("{kb:.1} KB")
        }
    } else {
        let mb = bytes as f64 / (1024.0 * 1024.0);
        if mb >= 10.0 {
            format!("{} MB", mb.round() as u64)
        } else {
            format!("{mb:.1} MB")
        }
    }
}

// ---------------------------------------------------------------------------
// `@` mention query extraction (port of `promptMentions.ts` file-only rules)
// ---------------------------------------------------------------------------

fn clamp_char_boundary(text: &str, offset: usize) -> usize {
    let mut idx = offset.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx = idx.saturating_sub(1);
    }
    idx
}

fn char_at_byte(text: &str, byte: usize) -> Option<char> {
    text.get(byte..)?.chars().next()
}

fn prev_char_before(text: &str, byte: usize) -> Option<char> {
    if byte == 0 || byte > text.len() || !text.is_char_boundary(byte) {
        return None;
    }
    text[..byte].chars().next_back()
}

/// `BASE_QUERY_CHAR_RE`: letters, numbers, `_`, `:`, `-`.
pub fn is_base_query_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | ':' | '-')
}

/// `AT_QUERY_CHAR_RE`: base chars plus `.` and `/` for path-like queries.
fn is_at_query_char(c: char) -> bool {
    is_base_query_char(c) || matches!(c, '.' | '/')
}

fn is_whitespace_char(c: char) -> bool {
    c.is_whitespace()
}

fn is_preceding_punct(c: char) -> bool {
    matches!(
        c,
        '(' | '[' | '{' | '"' | '\'' | '“' | '‘' | '—' | '–' | '-' | ',' | ';' | ':'
    )
}

/// `isValidPrecedingBoundary`: start of text, whitespace, or opening punctuation.
pub fn is_valid_preceding_boundary(text: &str, byte_idx: usize) -> bool {
    if byte_idx == 0 {
        return true;
    }
    match prev_char_before(text, byte_idx) {
        Some(c) => is_whitespace_char(c) || is_preceding_punct(c),
        None => false,
    }
}

// -- Excluded code ranges (inline `...` and fenced ``` / ~~~ blocks) ----------

struct FenceOpening {
    ch: u8,
    fence_len: usize,
    open_nl: Option<usize>,
    info: String,
}

fn text_byte(text: &str, idx: usize) -> u8 {
    text.as_bytes().get(idx).copied().unwrap_or(0)
}

fn is_at_line_start(text: &str, idx: usize) -> bool {
    idx == 0 || text_byte(text, idx.wrapping_sub(1)) == b'\n'
}

fn match_fence_opening_at(text: &str, line_start: usize) -> Option<FenceOpening> {
    let n = text.len();
    let mut prefix = line_start;
    while prefix < n && matches!(text_byte(text, prefix), b' ' | b'\t') {
        prefix += 1;
    }
    if prefix >= n {
        return None;
    }
    let ch = text_byte(text, prefix);
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let mut fence_end = prefix;
    while fence_end < n && text_byte(text, fence_end) == ch {
        fence_end += 1;
    }
    let fence_len = fence_end - prefix;
    if fence_len < 3 {
        return None;
    }
    let open_nl = text[fence_end..].find('\n').map(|off| fence_end + off);
    let open_line_end = open_nl.unwrap_or(n);
    let info_raw = &text[fence_end..open_line_end];
    if ch == b'`' && info_raw.contains('`') {
        return None;
    }
    Some(FenceOpening {
        ch,
        fence_len,
        open_nl,
        info: info_raw.trim().to_string(),
    })
}

fn is_blank_line_at(text: &str, line_start: usize) -> bool {
    let n = text.len();
    let mut idx = line_start;
    while idx < n && matches!(text_byte(text, idx), b' ' | b'\t' | b'\r') {
        idx += 1;
    }
    idx >= n || text_byte(text, idx) == b'\n'
}

fn find_closing_fence_line_end(text: &str, fence: &FenceOpening) -> Option<usize> {
    let n = text.len();
    let mut pos = fence.open_nl.map(|idx| idx.saturating_add(1)).unwrap_or(n);
    while pos < n {
        let next_nl = text[pos..].find('\n').map(|off| pos + off);
        let line_end = next_nl.unwrap_or(n);
        let mut cursor = pos;
        while cursor < line_end && matches!(text_byte(text, cursor), b' ' | b'\t') {
            cursor += 1;
        }
        let mut close_count = 0usize;
        while cursor < line_end && text_byte(text, cursor) == fence.ch {
            close_count += 1;
            cursor += 1;
        }
        if close_count >= fence.fence_len {
            while cursor < line_end && matches!(text_byte(text, cursor), b' ' | b'\t' | b'\r') {
                cursor += 1;
            }
            if cursor == line_end {
                return Some(line_end);
            }
        }
        pos = next_nl.map(|idx| idx.saturating_add(1)).unwrap_or(n);
    }
    None
}

fn is_fence_opening_interrupting_inline_code(
    text: &str,
    line_start: usize,
    tick_len: usize,
) -> bool {
    let Some(fence) = match_fence_opening_at(text, line_start) else {
        return false;
    };
    if tick_len < 3 || fence.ch != b'`' || fence.fence_len != tick_len {
        return true;
    }
    if !fence.info.is_empty() {
        return true;
    }
    fence.open_nl.is_some() && find_closing_fence_line_end(text, &fence).is_some()
}

/// Returns `(closed_end, open_end)` for the backtick span opened at `open_index`.
fn find_inline_code_span_end(text: &str, open_index: usize) -> (Option<usize>, usize) {
    let n = text.len();
    let mut open_end = open_index;
    while open_end < n && text_byte(text, open_end) == b'`' {
        open_end += 1;
    }
    let tick_len = open_end - open_index;
    let mut search = open_end;
    while search < n {
        if text_byte(text, search) == b'\n' {
            let next_line_start = search.saturating_add(1);
            if is_blank_line_at(text, next_line_start)
                || is_fence_opening_interrupting_inline_code(text, next_line_start, tick_len)
            {
                break;
            }
            search += 1;
            continue;
        }
        if text_byte(text, search) != b'`' {
            search += 1;
            continue;
        }
        let mut run_end = search;
        while run_end < n && text_byte(text, run_end) == b'`' {
            run_end += 1;
        }
        if run_end - search == tick_len {
            return (Some(run_end), open_end);
        }
        search = run_end;
    }
    (None, open_end)
}

/// Byte ranges covered by fenced code blocks and inline backtick spans.
/// Unclosed fences extend to end of text (mirrors `findExcludedCodeRanges`).
pub(crate) fn find_excluded_code_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let n = text.len();
    let mut i = 0usize;
    while i < n {
        if is_at_line_start(text, i)
            && let Some(fence) = match_fence_opening_at(text, i)
        {
            let range_end = find_closing_fence_line_end(text, &fence).unwrap_or(n);
            ranges.push(i..range_end);
            i = range_end;
            continue;
        }
        if text_byte(text, i) == b'`' {
            let (closed_end, open_end) = find_inline_code_span_end(text, i);
            if let Some(end) = closed_end {
                ranges.push(i..end);
                i = end;
            } else {
                i = open_end;
            }
            continue;
        }
        i += 1;
    }
    ranges
}

fn is_index_in_ranges(index: usize, ranges: &[std::ops::Range<usize>]) -> bool {
    ranges
        .iter()
        .any(|range| index >= range.start && index < range.end)
}

/// Extracts the active `@` workspace-file mention query ending at `cursor_byte`.
///
/// Returns `None` when the cursor is mid-token, inside an email address, right
/// after a trailing sentence `.`, or inside inline/fenced code. All offsets are
/// UTF-8 byte indices safe for Vietnamese text.
pub fn extract_active_at_mention_query(
    text: &str,
    cursor_byte: usize,
) -> Option<ActiveAtMentionQuery> {
    if text.is_empty() {
        return None;
    }
    let pos = clamp_char_boundary(text, cursor_byte.min(text.len()));
    if pos == 0 {
        return None;
    }

    // Editing in the middle of an existing token must not reopen the popup.
    if let Some(next) = char_at_byte(text, pos) {
        if is_base_query_char(next) {
            return None;
        }
        let after_next = char_at_byte(text, pos.saturating_add(next.len_utf8()));
        // `@path.` / `@path/` continuations: a `.` or `/` right after the cursor
        // followed by query characters means the user is editing mid-path.
        if next == '.' && after_next.is_some_and(is_base_query_char) {
            return None;
        }
        if next == '/' && after_next.is_some_and(|c| is_base_query_char(c) || c == '.') {
            return None;
        }
    }

    // Trailing sentence dot guard: "@file." must not keep the popup open.
    if prev_char_before(text, pos) == Some('.') {
        return None;
    }

    // Scan backwards over `@`-query characters (letters/numbers/`_`/`:`/`.`/`/`/`-`).
    let mut run_start = pos;
    while run_start > 0 {
        let Some(prev) = prev_char_before(text, run_start) else {
            break;
        };
        if !is_at_query_char(prev) {
            break;
        }
        run_start = run_start.saturating_sub(prev.len_utf8());
    }

    // The trigger `@` sits immediately before the scanned run.
    if run_start == 0 {
        return None;
    }
    let at_idx = run_start.saturating_sub(1);
    if text_byte(text, at_idx) != b'@' {
        return None;
    }

    // Boundary before `@`: start, whitespace, or opening punctuation (blocks emails).
    if !is_valid_preceding_boundary(text, at_idx) {
        return None;
    }

    // Ignore mentions inside inline code or fenced code blocks.
    let excluded = find_excluded_code_ranges(text);
    if is_index_in_ranges(at_idx, &excluded) || is_index_in_ranges(pos.saturating_sub(1), &excluded)
    {
        return None;
    }

    Some(ActiveAtMentionQuery {
        start_byte: at_idx,
        end_byte: pos,
        query: text[at_idx.saturating_add(1)..pos].to_string(),
    })
}

/// Applies a selected `@` mention: replaces `query.start_byte..query.end_byte`
/// with `@<rel_path>` plus a trailing space when needed, returning the new text
/// and the UTF-8 byte cursor position right after the inserted token.
pub fn apply_at_mention_selection(
    text: &str,
    query: &ActiveAtMentionQuery,
    rel_path: &str,
) -> (String, usize) {
    let start = clamp_char_boundary(text, query.start_byte.min(text.len()));
    let end = clamp_char_boundary(text, query.end_byte.min(text.len()).max(start));
    let token = format!("@{rel_path}");
    let after = &text[end..];
    let has_hspace = after.starts_with(' ') || after.starts_with('\t');
    let (insertion, cursor) = if has_hspace {
        // Keep the existing single space; cursor lands just past it.
        (
            token.clone(),
            start.saturating_add(token.len()).saturating_add(1),
        )
    } else {
        let ins = format!("{token} ");
        let cursor = start.saturating_add(ins.len());
        (ins, cursor)
    };
    let mut out = String::with_capacity(text.len() + insertion.len());
    out.push_str(&text[..start]);
    out.push_str(&insertion);
    out.push_str(after);
    (out, cursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upload_att(id: &str) -> PromptAttachment {
        PromptAttachment {
            id: id.to_string(),
            kind: ATTACHMENT_KIND_UPLOAD.to_string(),
            name: format!("{id}.png"),
            rel_path: String::new(),
            mime_type: "image/png".to_string(),
            size_bytes: 100,
            is_image: true,
        }
    }

    fn workspace_att(rel: &str) -> PromptAttachment {
        PromptAttachment {
            id: String::new(),
            kind: ATTACHMENT_KIND_WORKSPACE.to_string(),
            name: rel.rsplit('/').next().unwrap_or(rel).to_string(),
            rel_path: rel.to_string(),
            mime_type: "text/plain".to_string(),
            size_bytes: 10,
            is_image: false,
        }
    }

    fn ws_entry(rel: &str) -> WorkspaceFileEntry {
        WorkspaceFileEntry {
            rel_path: rel.to_string(),
            name: rel.rsplit('/').next().unwrap_or(rel).to_string(),
            mime_type: "text/plain".to_string(),
            size_bytes: 10,
            is_image: false,
        }
    }

    #[test]
    fn separates_four_draft_keys_and_prunes_workspace_chips_on_new_draft_ws_change() {
        let ui = AttachmentUiState::default();
        let new_key = AttachmentUiState::draft_key_for_context(&ComposerDraftContext::New);
        let sub_key = AttachmentUiState::draft_key_for_context(&ComposerDraftContext::SubSession {
            parent_session_id: "p1",
        });
        let branch_key = AttachmentUiState::draft_key_for_context(&ComposerDraftContext::Branch {
            session_id: "s1",
            step_index: 3,
        });
        let session_key =
            AttachmentUiState::draft_key_for_context(&ComposerDraftContext::Session {
                session_id: "s1",
            });
        assert_eq!(new_key, "new");
        assert_eq!(sub_key, "sub:p1");
        assert_eq!(branch_key, "branch:s1:3");
        assert_eq!(session_key, "session:s1");
        let keys = [new_key, sub_key, branch_key, session_key];
        let unique: HashSet<&String> = keys.iter().collect();
        assert_eq!(unique.len(), 4, "draft keys must be isolated");
        drop(ui);

        let mut ui = AttachmentUiState::default();
        // Upload chip under "new" survives workspace switches; workspace chip does not.
        ui.sync_new_draft_workspace("/ws/a");
        ui.add_ready_item(
            "new",
            ComposerAttachmentItem::ready_upload(
                0,
                upload_att("att-up"),
                Some(PathBuf::from("/tmp/att-up.png")),
            ),
        )
        .expect("add upload");
        let ws_items = {
            let mut v = Vec::new();
            dedupe_workspace_attachment(&mut v, &ws_entry("src/lib.rs"), 99);
            v
        };
        for item in ws_items {
            ui.add_ready_item("new", item).expect("add ws");
        }
        assert_eq!(ui.items_for_key("new").len(), 2);

        // Same workspace -> nothing pruned.
        ui.sync_new_draft_workspace("/ws/a");
        assert_eq!(ui.items_for_key("new").len(), 2);

        // Different workspace -> workspace chip pruned, upload chip kept.
        ui.sync_new_draft_workspace("/ws/b");
        let items = ui.items_for_key("new");
        assert_eq!(items.len(), 1);
        assert!(items[0].is_upload_attachment());

        // Other keys are untouched by "new" sync.
        ui.add_ready_item(
            "session:s1",
            ComposerAttachmentItem::ready_workspace(0, &ws_entry("README.md")),
        )
        .expect("add session ws");
        ui.sync_new_draft_workspace("/ws/c");
        assert_eq!(ui.items_for_key("session:s1").len(), 1);
    }

    #[test]
    fn merge_queued_attachments_dedupes_and_refuses_over_max_ten() {
        let existing = vec![upload_att("u1"), workspace_att("src/a.rs")];
        let queued = vec![
            upload_att("u1"), // duplicate id -> collapsed
            upload_att("u2"),
            workspace_att("src/a.rs"), // duplicate rel_path -> collapsed
            workspace_att("src/b.rs"),
        ];
        let merged = merge_queued_attachments(&existing, &queued).expect("merge ok");
        assert_eq!(merged.len(), 4);
        assert_eq!(merged[0].id, "u1");
        assert_eq!(merged[1].rel_path, "src/a.rs");
        assert_eq!(merged[2].id, "u2");
        assert_eq!(merged[3].rel_path, "src/b.rs");

        // Over the cap: error and both inputs stay intact.
        let existing: Vec<PromptAttachment> =
            (0..6).map(|i| upload_att(&format!("e{i}"))).collect();
        let queued: Vec<PromptAttachment> = (0..6).map(|i| upload_att(&format!("q{i}"))).collect();
        assert_eq!(
            merge_queued_attachments(&existing, &queued),
            Err(AttachmentStateError::TooManyAttachments)
        );
        assert_eq!(existing.len(), 6);
        assert_eq!(queued.len(), 6);

        // Exactly 10 unique is allowed.
        let existing: Vec<PromptAttachment> =
            (0..5).map(|i| upload_att(&format!("e{i}"))).collect();
        let queued: Vec<PromptAttachment> = (0..5).map(|i| upload_att(&format!("q{i}"))).collect();
        assert_eq!(
            merge_queued_attachments(&existing, &queued)
                .expect("10 ok")
                .len(),
            10
        );
    }

    #[test]
    fn can_submit_composer_allows_workflow_attach_with_attachments() {
        let ready = ComposerAttachmentItem::ready_workspace(1, &ws_entry("a.rs"));
        let err = ComposerAttachmentItem::error(2, "bad.png", "too large", true, 0);

        // Nothing to send.
        assert!(!can_submit_composer("   ", &[], false));
        // Plain prompt works.
        assert!(can_submit_composer("hello", &[], false));
        // Attachments alone (empty prompt) work.
        assert!(can_submit_composer("", std::slice::from_ref(&ready), false));
        // Error chip blocks everything.
        assert!(!can_submit_composer(
            "hello",
            std::slice::from_ref(&err),
            false
        ));
        // Workflow attach alone allows submit.
        assert!(can_submit_composer("", &[], true));
        assert!(can_submit_composer("run it", &[], true));
        // Stage 2E-2: composer attachments may combine with a workflow attach.
        assert!(can_submit_composer(
            "run it",
            std::slice::from_ref(&ready),
            true
        ));
        assert!(can_submit_composer("", std::slice::from_ref(&ready), true));
        // ...but an error chip still blocks the combination.
        assert!(!can_submit_composer(
            "run it",
            std::slice::from_ref(&err),
            true
        ));
        assert!(!can_submit_composer("", std::slice::from_ref(&err), true));
    }

    #[test]
    fn extract_and_apply_at_mention_handles_vietnamese_utf8_code_blocks_and_trailing_dots() {
        // Basic query at end of text.
        let q = extract_active_at_mention_query("xem @src/mai", "xem @src/mai".len())
            .expect("basic query");
        assert_eq!(q.query, "src/mai");
        assert_eq!(q.start_byte, "xem ".len());
        assert_eq!(q.end_byte, "xem @src/mai".len());

        // Vietnamese diacritics inside the query.
        let text = "Hãy đọc @tài_liệu";
        let q = extract_active_at_mention_query(text, text.len()).expect("vietnamese query");
        assert_eq!(q.query, "tài_liệu");
        // Vietnamese text after the cursor keeps byte offsets accurate.
        let text_mid = "Đọc @src/x.rs rồi xem";
        let cursor = "Đọc @src/x.rs".len();
        let q = extract_active_at_mention_query(text_mid, cursor).expect("mid cursor");
        assert_eq!(q.query, "src/x.rs");
        assert_eq!(q.end_byte, cursor);

        // Email exclusion.
        assert!(
            extract_active_at_mention_query(
                "Liên hệ dev@company.com",
                "Liên hệ dev@company.com".len()
            )
            .is_none()
        );

        // Inline code exclusion: cursor inside `` `@foo` ``.
        let code = "dùng `@foo` ở đây";
        let inner = code.find("@foo").unwrap() + "@foo".len();
        assert!(extract_active_at_mention_query(code, inner).is_none());
        // Cursor after the closing backtick span content is outside -> still none
        // because the '@' itself is inside the excluded range.
        assert!(extract_active_at_mention_query(code, code.len()).is_none());

        // Fenced code block exclusion.
        let fenced = "trước\n```rust\n@foo\n```\nsau";
        let inner = fenced.find("@foo").unwrap() + "@foo".len();
        assert!(extract_active_at_mention_query(fenced, inner).is_none());

        // Trailing dot guard.
        assert!(extract_active_at_mention_query("xem @file.", "xem @file.".len()).is_none());
        // But "@file.rs" keeps dots inside the query.
        let dotq = extract_active_at_mention_query("xem @file.rs", "xem @file.rs".len())
            .expect("dotted query");
        assert_eq!(dotq.query, "file.rs");

        // Mid-token edit: cursor between 'i' and 'l' of "@file".
        let mid = "abc @file xyz";
        let pos = mid.find("@file").unwrap() + 1 + "fi".len();
        assert!(extract_active_at_mention_query(mid, pos).is_none());
    }

    #[test]
    fn apply_at_mention_selection_replaces_query_with_rel_path_and_cursor() {
        let text = "Xin chào @ma";
        let q = extract_active_at_mention_query(text, text.len()).expect("query");
        let (new_text, cursor) = apply_at_mention_selection(text, &q, "src/main.rs");
        assert_eq!(new_text, "Xin chào @src/main.rs ");
        assert_eq!(cursor, new_text.len());
        assert!(new_text.is_char_boundary(cursor));

        // Existing trailing space is preserved (no double space).
        let text2 = "xem @fo bar";
        let q2 = extract_active_at_mention_query(text2, "xem @fo".len()).expect("q2");
        let (new2, cur2) = apply_at_mention_selection(text2, &q2, "a/b.rs");
        assert_eq!(new2, "xem @a/b.rs bar");
        assert_eq!(cur2, "xem @a/b.rs ".len());

        // Vietnamese prefix keeps byte cursor accurate.
        let text3 = "Đọc @tài";
        let q3 = extract_active_at_mention_query(text3, text3.len()).expect("q3");
        let (new3, cur3) = apply_at_mention_selection(text3, &q3, "docs/cấu-hình.md");
        assert_eq!(new3, "Đọc @docs/cấu-hình.md ");
        assert_eq!(cur3, new3.len());
        assert!(new3.is_char_boundary(cur3));
    }

    #[test]
    fn at_mention_popup_state_navigation_dismiss_and_capture() {
        let mut popup = AtMentionPopupState::default();
        assert!(!popup.should_capture_keys());
        popup.query = Some(ActiveAtMentionQuery {
            start_byte: 0,
            end_byte: 1,
            query: String::new(),
        });
        popup.items = vec![ws_entry("a.rs"), ws_entry("b.rs"), ws_entry("c.rs")];
        assert!(popup.should_capture_keys());
        assert_eq!(
            popup.selected_entry().map(|e| e.rel_path.as_str()),
            Some("a.rs")
        );

        popup.move_selection(1);
        assert_eq!(popup.selected_index, 1);
        popup.move_selection(-1);
        assert_eq!(popup.selected_index, 0);
        popup.move_selection(-1); // wraps to last
        assert_eq!(popup.selected_index, 2);
        popup.move_selection(1); // wraps to first
        assert_eq!(popup.selected_index, 0);

        popup.dismiss();
        assert!(!popup.should_capture_keys());
        assert!(popup.items.is_empty());
        assert_eq!(popup.selected_entry(), None);
    }

    #[test]
    fn protected_upload_ids_cover_drafts_and_queued() {
        let mut ui = AttachmentUiState::default();
        ui.add_ready_item(
            "new",
            ComposerAttachmentItem::ready_upload(0, upload_att("draft-1"), None),
        )
        .expect("add");
        ui.add_ready_item(
            "session:s1",
            ComposerAttachmentItem::ready_workspace(0, &ws_entry("x.rs")),
        )
        .expect("add ws");
        ui.add_error_item("new", "bad.png", "err", true, 0)
            .expect("add err");

        let queued = [upload_att("queued-1"), workspace_att("w.rs")];
        let ids = ui.collect_protected_upload_ids(queued.iter());
        assert!(ids.contains("draft-1"));
        assert!(ids.contains("queued-1"));
        assert!(!ids.contains("w.rs")); // workspace kind never protected as upload
        assert_eq!(ids.len(), 2);
    }

    #[test]
    fn take_key_and_restore_items_clears_immediately_and_dedupes_on_rollback() {
        let mut ui = AttachmentUiState::default();
        ui.add_ready_item(
            "session:s1",
            ComposerAttachmentItem::ready_upload(0, upload_att("img-1"), None),
        )
        .expect("add img-1");
        ui.add_ready_item(
            "session:s1",
            ComposerAttachmentItem::ready_workspace(0, &ws_entry("src/app.rs")),
        )
        .expect("add ws");

        let taken = ui.take_key("session:s1");
        assert_eq!(taken.len(), 2);
        assert!(ui.items_for_key("session:s1").is_empty());

        // User adds a new image while dispatch is in flight, then dispatch fails and rolls back.
        ui.add_ready_item(
            "session:s1",
            ComposerAttachmentItem::ready_upload(0, upload_att("img-2"), None),
        )
        .expect("add img-2");
        ui.restore_items_preserving_existing("session:s1", taken.clone());

        let restored = ui.items_for_key("session:s1");
        assert_eq!(restored.len(), 3);
        let ids: Vec<String> = restored
            .iter()
            .filter_map(|item| item.attachment.as_ref().map(|a| a.id.clone()))
            .collect();
        assert!(ids.contains(&"img-1".to_string()));
        assert!(ids.contains(&"img-2".to_string()));

        // Restoring the same taken items again must not duplicate existing chips.
        ui.restore_items_preserving_existing("session:s1", taken);
        assert_eq!(ui.items_for_key("session:s1").len(), 3);
    }
}
