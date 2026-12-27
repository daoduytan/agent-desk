use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::models::{AgentType, ChatMessage, Session};
use crate::time_parse::parse_flexible_timestamp_ms;
use crate::workspace::{WorkspacePaths, load_session_messages};

/// Maximum number of changed files included in a single [`SessionDiffSummary`].
pub const MAX_DIFF_SUMMARY_FILES: usize = 500;
/// Maximum raw unified diff bytes parsed for a single file before truncating.
pub const MAX_DIFF_FILE_BYTES: usize = 200 * 1024;
/// Maximum hunk lines parsed for a single file before truncating.
pub const MAX_DIFF_FILE_LINES: usize = 1500;
/// Prefix byte count inspected for NUL bytes when sniffing binary untracked files.
pub const BINARY_SNIFF_BYTES: usize = 8192;
/// Git's well-known empty tree object hash, used as `base_ref` for root commits.
pub const GIT_EMPTY_TREE_HASH: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

const PATH_ARG_KEYS: &[&str] = &[
    "Path",
    "TargetFile",
    "path",
    "file_path",
    "filePath",
    "file",
    "target_file",
    "filename",
    "file_name",
    "old_path",
    "new_path",
    "oldPath",
    "newPath",
];

/// Git change status for a file in a diff summary or file diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffFileStatus {
    #[default]
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
}

/// Classification of a single unified diff line inside a hunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineType {
    #[default]
    Context,
    Add,
    Del,
}

/// Single line inside a [`DiffHunk`] with 1-based old/new line numbers (`0` when not applicable).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffLine {
    #[serde(rename = "type")]
    pub line_type: DiffLineType,
    pub old_line: u32,
    pub new_line: u32,
    pub content: String,
}

/// Unified diff hunk containing its `@@ ... @@` header and parsed lines.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffHunk {
    pub header: String,
    pub lines: Vec<DiffLine>,
}

/// Working-tree section group for a file in a diff summary or file diff request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffFileGroup {
    #[default]
    Unstaged,
    Staged,
    Untracked,
}

/// Per-file summary entry shown in the diff file list.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffFileSummary {
    pub path: String,
    pub old_path: String,
    pub status: DiffFileStatus,
    #[serde(default)]
    pub group: DiffFileGroup,
    pub additions: usize,
    pub deletions: usize,
    pub is_binary: bool,
    pub touched_by_task: bool,
}

/// Source of a [`SessionDiffSummary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffSource {
    #[default]
    None,
    WorkingTree,
    Committed,
}

/// Base and end Git refs defining a committed diff range.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffCommitRange {
    pub base_ref: String,
    pub end_ref: String,
}

/// Read-only diff summary for a session's workspace repository.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDiffSummary {
    pub session_id: String,
    pub workspace_path: String,
    pub repo_root: String,
    pub branch: String,
    #[serde(default)]
    pub ahead: u32,
    #[serde(default)]
    pub behind: u32,
    pub source: DiffSource,
    pub committed_range: Option<DiffCommitRange>,
    pub is_git_repo: bool,
    pub has_task_filter: bool,
    pub total_files: usize,
    pub truncated: bool,
    pub total_additions: usize,
    pub total_deletions: usize,
    pub files: Vec<DiffFileSummary>,
}

/// Parsed unified diff for a single file.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionFileDiff {
    pub path: String,
    pub old_path: String,
    pub status: DiffFileStatus,
    pub is_binary: bool,
    pub truncated: bool,
    pub additions: usize,
    pub deletions: usize,
    pub hunks: Vec<DiffHunk>,
}

/// Classification of a 1-based working-tree line affected by a Git diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LineChangeKind {
    Added,
    Modified,
    DeletedAbove,
    DeletedBelow,
}

/// Working-tree line-change summary mapped from a [`SessionFileDiff`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileLineChanges {
    pub status: Option<DiffFileStatus>,
    pub additions: usize,
    pub deletions: usize,
    pub lines: BTreeMap<usize, LineChangeKind>,
    pub deleted_markers: Vec<usize>,
    pub truncated: bool,
}

/// File paths mutated by a session together with optional edit/step timestamps in UTC epoch ms.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDiffScope {
    pub paths: Vec<String>,
    pub first_edit_ms: Option<i64>,
    pub last_step_ms: Option<i64>,
}

/// Parsed entry from `git status --porcelain=v1 -z` or `git diff --name-status -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStatusEntry {
    pub path: String,
    pub old_path: String,
    pub status: DiffFileStatus,
    pub staged: bool,
    pub unstaged: bool,
}

impl GitStatusEntry {
    /// Returns `true` when this entry represents an untracked working-tree file.
    pub fn is_untracked(&self) -> bool {
        self.status == DiffFileStatus::Untracked && !self.staged && !self.unstaged
    }
}

/// Parsed line counts and binary flag from `git diff --numstat -z`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GitNumstat {
    pub additions: usize,
    pub deletions: usize,
    pub is_binary: bool,
}

/// Maps a parsed [`SessionFileDiff`] from HEAD into 1-based working-tree line changes.
///
/// Contiguous delete+add runs are classified as [`LineChangeKind::Modified`], pure additions as
/// [`LineChangeKind::Added`], and pure deletions are anchored as
/// [`LineChangeKind::DeletedAbove`] on the following surviving line (or line `1` when deleted at
/// the top or across the entire file) or [`LineChangeKind::DeletedBelow`] on the preceding
/// surviving line when deleted at the end of a hunk/file.
pub fn map_diff_to_line_changes(diff: &SessionFileDiff) -> FileLineChanges {
    let mut lines: BTreeMap<usize, LineChangeKind> = BTreeMap::new();
    let mut deleted_marker_set: BTreeSet<usize> = BTreeSet::new();

    for hunk in &diff.hunks {
        let hunk_new_start = parse_hunk_header(&hunk.header)
            .map(|(_, new_start)| new_start as usize)
            .unwrap_or(0);
        let mut next_new_line = hunk_new_start;
        let mut last_surviving_line: Option<usize> = None;

        let mut i = 0;
        while i < hunk.lines.len() {
            let line = &hunk.lines[i];
            if line.line_type == DiffLineType::Context {
                let working_line = if line.new_line > 0 {
                    line.new_line as usize
                } else {
                    next_new_line
                };
                if working_line > 0 {
                    last_surviving_line = Some(working_line);
                    next_new_line = working_line.saturating_add(1);
                }
                i += 1;
                continue;
            }

            let mut had_del = false;
            while i < hunk.lines.len() && hunk.lines[i].line_type == DiffLineType::Del {
                had_del = true;
                i += 1;
            }

            let mut add_lines = Vec::new();
            while i < hunk.lines.len() && hunk.lines[i].line_type == DiffLineType::Add {
                let add_line = &hunk.lines[i];
                let working_line = if add_line.new_line > 0 {
                    add_line.new_line as usize
                } else {
                    next_new_line
                };
                if working_line > 0 {
                    add_lines.push(working_line);
                    next_new_line = working_line.saturating_add(1);
                }
                i += 1;
            }

            if !add_lines.is_empty() {
                let kind = if had_del {
                    LineChangeKind::Modified
                } else {
                    LineChangeKind::Added
                };
                for &ln in &add_lines {
                    lines.insert(ln, kind);
                }
                last_surviving_line = add_lines.last().copied();
            } else if had_del {
                let next_surviving = hunk.lines.get(i).and_then(|next_line| {
                    let ln = if next_line.new_line > 0 {
                        next_line.new_line as usize
                    } else {
                        next_new_line
                    };
                    (ln > 0).then_some(ln)
                });

                let (anchor, kind) = if let Some(next_ln) = next_surviving {
                    (next_ln, LineChangeKind::DeletedAbove)
                } else if let Some(prev_ln) = last_surviving_line {
                    (prev_ln, LineChangeKind::DeletedBelow)
                } else if hunk_new_start > 0 {
                    (hunk_new_start, LineChangeKind::DeletedBelow)
                } else {
                    (1, LineChangeKind::DeletedAbove)
                };

                deleted_marker_set.insert(anchor);
                lines.entry(anchor).or_insert(kind);
            }
        }
    }

    FileLineChanges {
        status: Some(diff.status),
        additions: diff.additions,
        deletions: diff.deletions,
        lines,
        deleted_markers: deleted_marker_set.into_iter().collect(),
        truncated: diff.truncated,
    }
}

/// Output of streaming unified diff parsing via [`parse_unified_diff_stream`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedUnifiedDiff {
    pub hunks: Vec<DiffHunk>,
    pub additions: usize,
    pub deletions: usize,
    pub is_binary: bool,
    pub truncated: bool,
}

/// Parses NUL-delimited output of `git status --porcelain=v1 -z -uall`.
pub fn parse_git_status_z(raw: &[u8]) -> Vec<GitStatusEntry> {
    if raw.is_empty() {
        return Vec::new();
    }

    let tokens: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
    let mut entries: Vec<GitStatusEntry> = Vec::with_capacity(tokens.len());
    let mut seen: HashMap<String, usize> = HashMap::new();

    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        i += 1;
        if tok.len() < 4 || tok[2] != b' ' {
            continue;
        }
        let x = tok[0];
        let y = tok[1];
        let path = String::from_utf8_lossy(&tok[3..]).into_owned();
        if path.is_empty() {
            continue;
        }

        let mut old_path = String::new();
        let (staged, unstaged) = if x == b'?' && y == b'?' {
            (false, false)
        } else {
            (x != b' ', y != b' ')
        };
        let status = if x == b'?' && y == b'?' {
            DiffFileStatus::Untracked
        } else if x == b'R' || y == b'R' {
            if i < tokens.len() && !tokens[i].is_empty() {
                old_path = String::from_utf8_lossy(tokens[i]).into_owned();
                i += 1;
            }
            DiffFileStatus::Renamed
        } else if x == b'C' || y == b'C' {
            if i < tokens.len() && !tokens[i].is_empty() {
                old_path = String::from_utf8_lossy(tokens[i]).into_owned();
                i += 1;
            }
            DiffFileStatus::Added
        } else if x == b'A' {
            DiffFileStatus::Added
        } else if x == b'D' || y == b'D' {
            DiffFileStatus::Deleted
        } else {
            DiffFileStatus::Modified
        };

        if let Some(&idx) = seen.get(&path) {
            // E.g. staged deletion followed by recreated untracked file with same path.
            entries[idx].status = DiffFileStatus::Modified;
            entries[idx].staged |= staged;
            entries[idx].unstaged = true;
            continue;
        }
        seen.insert(path.clone(), entries.len());
        entries.push(GitStatusEntry {
            path,
            old_path,
            status,
            staged,
            unstaged,
        });
    }

    entries
}

/// Parses NUL-delimited output of `git diff --numstat -z -M`.
pub fn parse_numstat_z(raw: &[u8]) -> HashMap<String, GitNumstat> {
    if raw.is_empty() {
        return HashMap::new();
    }

    let tokens: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
    let mut stats = HashMap::with_capacity(tokens.len());

    let mut i = 0;
    while i < tokens.len() {
        let tok = String::from_utf8_lossy(tokens[i]);
        i += 1;
        if tok.is_empty() {
            continue;
        }

        let mut parts = tok.splitn(3, '\t');
        let (Some(add_str), Some(del_str), Some(path_part)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };

        let file_path = if path_part.is_empty() {
            // 3-token rename form: "<add>\t<del>\t\0<old_path>\0<new_path>\0"
            if i + 1 >= tokens.len() {
                break;
            }
            let new_path = String::from_utf8_lossy(tokens[i + 1]).into_owned();
            i += 2;
            new_path
        } else {
            path_part.to_string()
        };

        if file_path.is_empty() {
            continue;
        }

        if add_str == "-" || del_str == "-" {
            stats.insert(
                file_path,
                GitNumstat {
                    additions: 0,
                    deletions: 0,
                    is_binary: true,
                },
            );
            continue;
        }

        let additions = add_str.parse::<usize>().unwrap_or(0);
        let deletions = del_str.parse::<usize>().unwrap_or(0);
        stats.insert(
            file_path,
            GitNumstat {
                additions,
                deletions,
                is_binary: false,
            },
        );
    }

    stats
}

/// Parses NUL-delimited output of `git diff --name-status -z -M`.
pub fn parse_name_status_z(raw: &[u8]) -> Vec<GitStatusEntry> {
    if raw.is_empty() {
        return Vec::new();
    }

    let tokens: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
    let mut entries = Vec::with_capacity(tokens.len() / 2);

    let mut i = 0;
    while i < tokens.len() {
        let st_cow = String::from_utf8_lossy(tokens[i]);
        let st = st_cow.trim();
        i += 1;
        if st.is_empty() {
            continue;
        }

        if st.starts_with('R') || st.starts_with('C') {
            if i + 1 >= tokens.len() {
                break;
            }
            let old_path = String::from_utf8_lossy(tokens[i]).into_owned();
            let new_path = String::from_utf8_lossy(tokens[i + 1]).into_owned();
            i += 2;
            if new_path.is_empty() {
                continue;
            }
            entries.push(GitStatusEntry {
                path: new_path,
                old_path,
                status: DiffFileStatus::Renamed,
                staged: false,
                unstaged: false,
            });
            continue;
        }

        if i >= tokens.len() {
            break;
        }
        let path = String::from_utf8_lossy(tokens[i]).into_owned();
        i += 1;
        if path.is_empty() {
            continue;
        }

        let status = match st.as_bytes().first() {
            Some(b'A') => DiffFileStatus::Added,
            Some(b'D') => DiffFileStatus::Deleted,
            _ => DiffFileStatus::Modified,
        };
        entries.push(GitStatusEntry {
            path,
            old_path: String::new(),
            status,
            staged: false,
            unstaged: false,
        });
    }

    entries
}

/// Parses a unified diff hunk header (`@@ -old[,count] +new[,count] @@`) into `(old_start, new_start)`.
pub fn parse_hunk_header(line: &str) -> Option<(u32, u32)> {
    let rest = line.strip_prefix("@@ ")?;
    let end = rest.find(" @@")?;
    let mut fields = rest[..end].split_whitespace();
    let old_field = fields.next()?;
    let new_field = fields.next()?;
    if fields.next().is_some() {
        return None;
    }
    let old_raw = old_field.strip_prefix('-')?;
    let new_raw = new_field.strip_prefix('+')?;
    let old_num = parse_hunk_start_number(old_raw)?;
    let new_num = parse_hunk_start_number(new_raw)?;
    Some((old_num, new_num))
}

fn parse_hunk_start_number(raw: &str) -> Option<u32> {
    let num_str = raw.split(',').next().unwrap_or(raw);
    num_str.parse::<u32>().ok()
}

/// Parses a unified diff byte stream with strict byte and line caps and binary detection.
pub fn parse_unified_diff_stream<R: Read>(reader: R) -> ParsedUnifiedDiff {
    let limited = reader.take(MAX_DIFF_FILE_BYTES.saturating_add(1) as u64);
    let mut buf_reader = BufReader::new(limited);
    let mut raw_line = Vec::new();

    let mut hunks: Vec<DiffHunk> = Vec::new();
    let mut cur_hunk_idx: Option<usize> = None;
    let mut old_line: u32 = 0;
    let mut new_line: u32 = 0;
    let mut additions: usize = 0;
    let mut deletions: usize = 0;
    let mut is_binary = false;
    let mut truncated = false;
    let mut bytes_read: usize = 0;
    let mut total_lines: usize = 0;

    loop {
        raw_line.clear();
        let n = match buf_reader.read_until(b'\n', &mut raw_line) {
            Ok(n) => n,
            Err(_) => break,
        };
        if n == 0 {
            break;
        }

        if bytes_read.saturating_add(raw_line.len()) > MAX_DIFF_FILE_BYTES {
            truncated = true;
            if let Some(idx) = cur_hunk_idx
                && total_lines == 0
            {
                let rem = MAX_DIFF_FILE_BYTES.saturating_sub(bytes_read);
                if rem > 1 {
                    let capped = &raw_line[..rem.min(raw_line.len())];
                    let safe_bytes = trim_incomplete_utf8_tail(capped);
                    let line_cow = String::from_utf8_lossy(safe_bytes);
                    let line = strip_line_ending(&line_cow);
                    let _ = append_hunk_line(
                        &mut hunks[idx],
                        line,
                        &mut old_line,
                        &mut new_line,
                        &mut additions,
                        &mut deletions,
                    );
                }
            }
            break;
        }

        bytes_read = bytes_read.saturating_add(raw_line.len());
        let line_cow = String::from_utf8_lossy(&raw_line);
        let line = strip_line_ending(&line_cow);

        if line.starts_with("diff --git ") {
            cur_hunk_idx = None;
        } else if cur_hunk_idx.is_none() {
            if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
                is_binary = true;
                hunks.clear();
                additions = 0;
                deletions = 0;
                break;
            }
            if let Some((o_start, n_start)) = parse_hunk_header(line) {
                if total_lines >= MAX_DIFF_FILE_LINES {
                    truncated = true;
                    break;
                }
                hunks.push(DiffHunk {
                    header: line.to_string(),
                    lines: Vec::new(),
                });
                cur_hunk_idx = Some(hunks.len() - 1);
                old_line = o_start;
                new_line = n_start;
            }
        } else if line.starts_with("@@ ") {
            if let Some((o_start, n_start)) = parse_hunk_header(line) {
                if total_lines >= MAX_DIFF_FILE_LINES {
                    truncated = true;
                    break;
                }
                hunks.push(DiffHunk {
                    header: line.to_string(),
                    lines: Vec::new(),
                });
                cur_hunk_idx = Some(hunks.len() - 1);
                old_line = o_start;
                new_line = n_start;
            }
        } else if line.starts_with('\\') {
            // "\ No newline at end of file" metadata marker; do not emit or count.
        } else if matches!(line.as_bytes().first(), Some(b' ' | b'+' | b'-')) {
            if total_lines >= MAX_DIFF_FILE_LINES {
                truncated = true;
                break;
            }
            if let Some(idx) = cur_hunk_idx
                && append_hunk_line(
                    &mut hunks[idx],
                    line,
                    &mut old_line,
                    &mut new_line,
                    &mut additions,
                    &mut deletions,
                )
            {
                total_lines = total_lines.saturating_add(1);
            }
        } else if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
            is_binary = true;
            hunks.clear();
            additions = 0;
            deletions = 0;
            break;
        }
    }

    // Never return a trailing empty hunk header if truncation stopped before its first line.
    while hunks.last().is_some_and(|h| h.lines.is_empty()) {
        hunks.pop();
    }

    ParsedUnifiedDiff {
        hunks,
        additions,
        deletions,
        is_binary,
        truncated,
    }
}

fn append_hunk_line(
    hunk: &mut DiffHunk,
    line: &str,
    old_line: &mut u32,
    new_line: &mut u32,
    additions: &mut usize,
    deletions: &mut usize,
) -> bool {
    match line.as_bytes().first() {
        Some(b' ') => {
            hunk.lines.push(DiffLine {
                line_type: DiffLineType::Context,
                old_line: *old_line,
                new_line: *new_line,
                content: line[1..].to_string(),
            });
            *old_line = old_line.saturating_add(1);
            *new_line = new_line.saturating_add(1);
            true
        }
        Some(b'+') => {
            hunk.lines.push(DiffLine {
                line_type: DiffLineType::Add,
                old_line: 0,
                new_line: *new_line,
                content: line[1..].to_string(),
            });
            *new_line = new_line.saturating_add(1);
            *additions = additions.saturating_add(1);
            true
        }
        Some(b'-') => {
            hunk.lines.push(DiffLine {
                line_type: DiffLineType::Del,
                old_line: *old_line,
                new_line: 0,
                content: line[1..].to_string(),
            });
            *old_line = old_line.saturating_add(1);
            *deletions = deletions.saturating_add(1);
            true
        }
        _ => false,
    }
}

fn strip_line_ending(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

fn trim_incomplete_utf8_tail(bytes: &[u8]) -> &[u8] {
    let len = bytes.len();
    let start = len.saturating_sub(4);
    let tail = &bytes[start..];
    for offset in (0..tail.len()).rev() {
        let b = tail[offset];
        if (b & 0b1100_0000) != 0b1000_0000 {
            let expected_len = if b < 0x80 {
                1
            } else if (b & 0b1110_0000) == 0b1100_0000 {
                2
            } else if (b & 0b1111_0000) == 0b1110_0000 {
                3
            } else if (b & 0b1111_1000) == 0b1111_0000 {
                4
            } else {
                return bytes;
            };
            let available = tail.len().saturating_sub(offset);
            if available < expected_len {
                return &bytes[..start.saturating_add(offset)];
            }
            return bytes;
        }
    }
    bytes
}

#[derive(Deserialize)]
struct ToolCallEntry {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    args: Option<Map<String, Value>>,
}

#[derive(Deserialize)]
struct RawTranscriptStep {
    #[serde(default)]
    step_index: Option<i64>,
    #[serde(default)]
    created_at: Option<Value>,
    #[serde(default)]
    tool_calls: Option<Value>,
    #[serde(default)]
    truncated_fields: Option<Vec<String>>,
}

/// Extracts sorted, deduplicated file paths and edit/step timestamps from an Antigravity
/// `transcript.jsonl`, recovering truncated `tool_calls` from sibling `transcript_full.jsonl`.
pub fn extract_touched_files_from_transcript(transcript_path: &Path) -> TaskDiffScope {
    if transcript_path.as_os_str().is_empty() || !transcript_path.exists() {
        return TaskDiffScope::default();
    }

    let mut step_paths: HashMap<i64, Vec<String>> = HashMap::new();
    let mut step_times: HashMap<i64, i64> = HashMap::new();
    let mut need_full: HashSet<i64> = HashSet::new();
    let mut last_step_ms: Option<i64> = None;

    stream_jsonl_steps(transcript_path, |step| {
        let step_index = step.step_index.unwrap_or(0);
        if let Some(ts) = parse_step_timestamp_ms(step.created_at.as_ref()) {
            step_times.insert(step_index, ts);
            update_max_opt(&mut last_step_ms, ts);
        }

        let has_truncated_tool_calls = step
            .truncated_fields
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .any(|field| field == "tool_calls");

        match step.tool_calls {
            None | Some(Value::Null) => {
                step_paths.insert(step_index, Vec::new());
            }
            Some(tc_val) => match serde_json::from_value::<Vec<ToolCallEntry>>(tc_val) {
                Ok(calls) => {
                    step_paths.insert(step_index, extract_paths_from_tool_calls(&calls));
                }
                Err(_) => {
                    need_full.insert(step_index);
                    step_paths.insert(step_index, Vec::new());
                    return;
                }
            },
        }

        if has_truncated_tool_calls {
            need_full.insert(step_index);
        } else {
            need_full.remove(&step_index);
        }
    });

    if !need_full.is_empty() {
        let full_path = transcript_path
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .join("transcript_full.jsonl");
        let is_same_file = transcript_path
            .file_name()
            .is_some_and(|name| name == "transcript_full.jsonl")
            || full_path == transcript_path;
        if !is_same_file && full_path.exists() {
            stream_jsonl_steps(&full_path, |step| {
                let step_index = step.step_index.unwrap_or(0);
                if !need_full.contains(&step_index) {
                    return;
                }
                if let Some(ts) = parse_step_timestamp_ms(step.created_at.as_ref()) {
                    step_times.entry(step_index).or_insert(ts);
                    update_max_opt(&mut last_step_ms, ts);
                }
                match step.tool_calls {
                    None | Some(Value::Null) => {
                        step_paths.insert(step_index, Vec::new());
                    }
                    Some(tc_val) => {
                        if let Ok(calls) = serde_json::from_value::<Vec<ToolCallEntry>>(tc_val) {
                            step_paths.insert(step_index, extract_paths_from_tool_calls(&calls));
                        }
                    }
                }
            });
        }
    }

    let mut unique = BTreeSet::new();
    let mut first_edit_ms: Option<i64> = None;
    for (step_idx, paths) in step_paths {
        let mut has_path = false;
        for path in paths {
            if !path.is_empty() {
                unique.insert(path);
                has_path = true;
            }
        }
        if has_path && let Some(&ts) = step_times.get(&step_idx) {
            update_min_opt(&mut first_edit_ms, ts);
        }
    }

    TaskDiffScope {
        paths: unique.into_iter().collect(),
        first_edit_ms,
        last_step_ms,
    }
}

/// Extracts sorted, deduplicated file paths and edit/step timestamps from [`ChatMessage`] items.
pub fn extract_touched_files_from_messages(msgs: &[ChatMessage]) -> TaskDiffScope {
    let mut unique = BTreeSet::new();
    let mut first_edit_ms: Option<i64> = None;
    let mut last_step_ms: Option<i64> = None;

    for msg in msgs {
        if msg.created_at_ms > 0 {
            update_max_opt(&mut last_step_ms, msg.created_at_ms);
        }
        if !is_file_mutating_tool(&msg.tool_name) {
            continue;
        }
        let raw_args = msg.tool_args.trim();
        if raw_args.is_empty() {
            continue;
        }
        let Ok(raw_val) = serde_json::from_str::<Value>(raw_args) else {
            continue;
        };
        let paths = extract_paths_from_raw_args(&raw_val);
        if !paths.is_empty() {
            for path in paths {
                unique.insert(path);
            }
            if msg.created_at_ms > 0 {
                update_min_opt(&mut first_edit_ms, msg.created_at_ms);
            }
        }
    }

    TaskDiffScope {
        paths: unique.into_iter().collect(),
        first_edit_ms,
        last_step_ms,
    }
}

/// Collects the [`TaskDiffScope`] for a session from Antigravity `transcript.jsonl` and/or
/// persisted/cached [`ChatMessage`] history.
pub fn collect_session_diff_scope(
    paths: &WorkspacePaths,
    session: &Session,
    cached_messages: Option<&[ChatMessage]>,
) -> TaskDiffScope {
    let sid = session.id.trim();
    if sid.is_empty() {
        return TaskDiffScope::default();
    }

    let mut scope = TaskDiffScope::default();
    if session.agent_type == AgentType::Antigravity && is_safe_session_id_component(sid) {
        let tx_path = paths
            .antigravity_brain_dir
            .join(sid)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        if tx_path.exists() {
            scope = extract_touched_files_from_transcript(&tx_path);
        }
    }

    let should_merge_messages = session.agent_type != AgentType::Antigravity
        || session.is_multi_agent
        || scope.paths.is_empty();

    if should_merge_messages {
        if let Some(msgs) = cached_messages {
            let msg_scope = extract_touched_files_from_messages(msgs);
            scope = merge_task_diff_scopes(scope, msg_scope);
        } else if let Ok(loaded) = load_session_messages(paths, session) {
            let msg_scope = extract_touched_files_from_messages(&loaded);
            scope = merge_task_diff_scopes(scope, msg_scope);
        }
    }

    scope
}

fn is_safe_session_id_component(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id != "."
        && !session_id.contains("..")
        && !session_id.contains('/')
        && !session_id.contains('\\')
        && !session_id.contains('\0')
}

fn merge_task_diff_scopes(a: TaskDiffScope, b: TaskDiffScope) -> TaskDiffScope {
    let mut unique = BTreeSet::new();
    for path in a.paths.into_iter().chain(b.paths) {
        if !path.is_empty() {
            unique.insert(path);
        }
    }

    let mut first_edit_ms = a.first_edit_ms;
    if let Some(ts) = b.first_edit_ms {
        update_min_opt(&mut first_edit_ms, ts);
    }

    let mut last_step_ms = a.last_step_ms;
    if let Some(ts) = b.last_step_ms {
        update_max_opt(&mut last_step_ms, ts);
    }

    TaskDiffScope {
        paths: unique.into_iter().collect(),
        first_edit_ms,
        last_step_ms,
    }
}

fn stream_jsonl_steps<F>(path: &Path, mut on_step: F)
where
    F: FnMut(RawTranscriptStep),
{
    let Ok(file) = File::open(path) else {
        return;
    };
    let mut reader = BufReader::new(file);
    let mut raw_line = Vec::new();
    loop {
        raw_line.clear();
        let n = match reader.read_until(b'\n', &mut raw_line) {
            Ok(n) => n,
            Err(_) => break,
        };
        if n == 0 {
            break;
        }
        let trimmed = trim_ascii_whitespace(&raw_line);
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(step) = serde_json::from_slice::<RawTranscriptStep>(trimmed) {
            on_step(step);
        }
    }
}

fn trim_ascii_whitespace(mut bytes: &[u8]) -> &[u8] {
    while let Some(&first) = bytes.first() {
        if first.is_ascii_whitespace() {
            bytes = &bytes[1..];
        } else {
            break;
        }
    }
    while let Some(&last) = bytes.last() {
        if last.is_ascii_whitespace() {
            bytes = &bytes[..bytes.len() - 1];
        } else {
            break;
        }
    }
    bytes
}

fn parse_step_timestamp_ms(raw: Option<&Value>) -> Option<i64> {
    match raw? {
        Value::String(s) => parse_flexible_timestamp_ms(s),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                parse_flexible_timestamp_ms(&i.to_string())
            } else if let Some(f) = n.as_f64() {
                parse_flexible_timestamp_ms(&f.to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

fn update_min_opt(slot: &mut Option<i64>, candidate: i64) {
    *slot = Some(match *slot {
        Some(prev) => prev.min(candidate),
        None => candidate,
    });
}

fn update_max_opt(slot: &mut Option<i64>, candidate: i64) {
    *slot = Some(match *slot {
        Some(prev) => prev.max(candidate),
        None => candidate,
    });
}

fn is_file_mutating_tool(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "edit_file"
            | "write_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "write_to_file"
            | "write"
            | "create"
            | "edit"
            | "patch"
            | "apply_patch"
            | "multiedit"
            | "file_change"
            | "editor"
    )
}

fn extract_paths_from_tool_calls(calls: &[ToolCallEntry]) -> Vec<String> {
    let mut paths = Vec::new();
    for tc in calls {
        let Some(name) = tc.name.as_deref() else {
            continue;
        };
        if !is_file_mutating_tool(name) {
            continue;
        }
        if let Some(args) = tc.args.as_ref() {
            paths.extend(extract_paths_from_tool_args(args));
        }
    }
    paths
}

fn clean_tool_arg_path(raw: &str) -> String {
    raw.trim().trim_matches('"').trim().to_string()
}

fn extract_paths_from_raw_args(raw: &Value) -> Vec<String> {
    match raw {
        Value::Object(map) => extract_paths_from_tool_args(map),
        Value::Array(items) => {
            let mut out = Vec::new();
            let mut seen = HashSet::new();
            for item in items {
                for path in extract_paths_from_raw_args(item) {
                    if !path.is_empty() && seen.insert(path.clone()) {
                        out.push(path);
                    }
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

fn extract_paths_from_tool_args(args: &Map<String, Value>) -> Vec<String> {
    if args.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut add_path = |raw: &str| {
        let cleaned = clean_tool_arg_path(raw);
        if !cleaned.is_empty() && seen.insert(cleaned.clone()) {
            out.push(cleaned);
        }
    };

    for &key in PATH_ARG_KEYS {
        if let Some(Value::String(s)) = args.get(key) {
            add_path(s);
        }
    }

    // Codex file_change args: changes: [{path, movePath}], paths: [...], grantRoot.
    if let Some(Value::Array(changes)) = args.get("changes") {
        for item in changes {
            let Some(entry) = item.as_object() else {
                continue;
            };
            if let Some(Value::String(path)) = entry.get("path") {
                add_path(path);
            }
            if let Some(Value::String(move_path)) = entry.get("movePath") {
                add_path(move_path);
            }
        }
    }

    for list_key in ["paths", "files"] {
        if let Some(Value::Array(items)) = args.get(list_key) {
            for item in items {
                match item {
                    Value::String(s) => add_path(s),
                    Value::Object(obj) => {
                        for path in extract_paths_from_tool_args(obj) {
                            add_path(&path);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // ACP / Devin content fallback payloads: {"content": [{"type": "diff", "path": "..."}]} or nested content object.
    if let Some(raw_content) = args.get("content")
        && !raw_content.is_null()
    {
        for path in extract_paths_from_raw_args(raw_content) {
            add_path(&path);
        }
    }

    if let Some(Value::String(grant_root)) = args.get("grantRoot") {
        add_path(grant_root);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AgentType, ChatMessage, Session};
    use crate::workspace::WorkspacePaths;
    use std::io::Cursor;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-gitdiff-parse-{}-{}-{}",
                std::process::id(),
                seq,
                label
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self { path: dir }
        }

        fn path(&self) -> &std::path::Path {
            &self.path
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn parse_git_status_z_handles_all_statuses_renames_and_duplicate_paths() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"?? untracked.txt\0");
        raw.extend_from_slice(b"R  new/name.rs\0old/name.rs\0");
        raw.extend_from_slice(b"C  copied.rs\0source.rs\0");
        raw.extend_from_slice(b"A  staged_add.rs\0");
        raw.extend_from_slice(b" D deleted.rs\0");
        raw.extend_from_slice(b" M modified.rs\0");
        raw.extend_from_slice(b"MM both.rs\0");
        // Staged deletion followed by recreated untracked file with the same path -> Modified.
        raw.extend_from_slice(b"D  recreated.rs\0?? recreated.rs\0");
        // Unicode path.
        raw.extend_from_slice(" M docs/tiếng-việt.md\0".as_bytes());
        // Malformed short token should be ignored.
        raw.extend_from_slice(b"bad\0");

        let entries = parse_git_status_z(&raw);
        assert_eq!(
            entries,
            vec![
                GitStatusEntry {
                    path: "untracked.txt".into(),
                    old_path: String::new(),
                    status: DiffFileStatus::Untracked,
                    staged: false,
                    unstaged: false,
                },
                GitStatusEntry {
                    path: "new/name.rs".into(),
                    old_path: "old/name.rs".into(),
                    status: DiffFileStatus::Renamed,
                    staged: true,
                    unstaged: false,
                },
                GitStatusEntry {
                    path: "copied.rs".into(),
                    old_path: "source.rs".into(),
                    status: DiffFileStatus::Added,
                    staged: true,
                    unstaged: false,
                },
                GitStatusEntry {
                    path: "staged_add.rs".into(),
                    old_path: String::new(),
                    status: DiffFileStatus::Added,
                    staged: true,
                    unstaged: false,
                },
                GitStatusEntry {
                    path: "deleted.rs".into(),
                    old_path: String::new(),
                    status: DiffFileStatus::Deleted,
                    staged: false,
                    unstaged: true,
                },
                GitStatusEntry {
                    path: "modified.rs".into(),
                    old_path: String::new(),
                    status: DiffFileStatus::Modified,
                    staged: false,
                    unstaged: true,
                },
                GitStatusEntry {
                    path: "both.rs".into(),
                    old_path: String::new(),
                    status: DiffFileStatus::Modified,
                    staged: true,
                    unstaged: true,
                },
                GitStatusEntry {
                    path: "recreated.rs".into(),
                    old_path: String::new(),
                    status: DiffFileStatus::Modified,
                    staged: true,
                    unstaged: true,
                },
                GitStatusEntry {
                    path: "docs/tiếng-việt.md".into(),
                    old_path: String::new(),
                    status: DiffFileStatus::Modified,
                    staged: false,
                    unstaged: true,
                },
            ]
        );
    }

    #[test]
    fn parse_numstat_z_handles_normal_renamed_and_binary_entries() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"12\t3\tsrc/main.rs\0");
        // 3-token NUL-delimited rename format: add\tdel\t\0old\0new\0
        raw.extend_from_slice(b"5\t1\t\0old/file.rs\0new/file.rs\0");
        // Binary file
        raw.extend_from_slice(b"-\t-\tassets/logo.png\0");
        // Renamed binary file
        raw.extend_from_slice(b"-\t-\t\0assets/old.png\0assets/new.png\0");

        let stats = parse_numstat_z(&raw);
        assert_eq!(stats.len(), 4);
        assert_eq!(
            stats.get("src/main.rs"),
            Some(&GitNumstat {
                additions: 12,
                deletions: 3,
                is_binary: false,
            })
        );
        assert_eq!(
            stats.get("new/file.rs"),
            Some(&GitNumstat {
                additions: 5,
                deletions: 1,
                is_binary: false,
            })
        );
        assert_eq!(
            stats.get("assets/logo.png"),
            Some(&GitNumstat {
                additions: 0,
                deletions: 0,
                is_binary: true,
            })
        );
        assert_eq!(
            stats.get("assets/new.png"),
            Some(&GitNumstat {
                additions: 0,
                deletions: 0,
                is_binary: true,
            })
        );
    }

    #[test]
    fn parse_name_status_z_handles_added_modified_deleted_and_renamed() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"A\0added.rs\0");
        raw.extend_from_slice(b"M\0modified.rs\0");
        raw.extend_from_slice(b"D\0deleted.rs\0");
        raw.extend_from_slice(b"R100\0old/path.rs\0new/path.rs\0");
        raw.extend_from_slice(b"C090\0src/orig.rs\0src/copy.rs\0");

        let entries = parse_name_status_z(&raw);
        assert_eq!(
            entries,
            vec![
                GitStatusEntry {
                    path: "added.rs".into(),
                    old_path: String::new(),
                    status: DiffFileStatus::Added,
                    staged: false,
                    unstaged: false,
                },
                GitStatusEntry {
                    path: "modified.rs".into(),
                    old_path: String::new(),
                    status: DiffFileStatus::Modified,
                    staged: false,
                    unstaged: false,
                },
                GitStatusEntry {
                    path: "deleted.rs".into(),
                    old_path: String::new(),
                    status: DiffFileStatus::Deleted,
                    staged: false,
                    unstaged: false,
                },
                GitStatusEntry {
                    path: "new/path.rs".into(),
                    old_path: "old/path.rs".into(),
                    status: DiffFileStatus::Renamed,
                    staged: false,
                    unstaged: false,
                },
                GitStatusEntry {
                    path: "src/copy.rs".into(),
                    old_path: "src/orig.rs".into(),
                    status: DiffFileStatus::Renamed,
                    staged: false,
                    unstaged: false,
                },
            ]
        );
    }

    #[test]
    fn parse_unified_diff_stream_parses_hunks_skips_no_newline_detects_binary_and_caps_lines_and_bytes()
     {
        // 1. Standard hunk header parsing
        assert_eq!(
            parse_hunk_header("@@ -10,4 +12,6 @@ fn demo()"),
            Some((10, 12))
        );
        assert_eq!(parse_hunk_header("@@ -0,0 +1 @@"), Some((0, 1)));
        assert_eq!(parse_hunk_header("@@ invalid @@"), None);

        // 2. Multi-hunk unified diff with CRLF and "\ No newline at end of file"
        let patch = concat!(
            "diff --git a/foo.rs b/foo.rs\r\n",
            "index 1111111..2222222 100644\r\n",
            "--- a/foo.rs\r\n",
            "+++ b/foo.rs\r\n",
            "@@ -1,3 +1,3 @@ fn main() {\r\n",
            " line1\r\n",
            "-old_line\r\n",
            "+new_line\r\n",
            "\\ No newline at end of file\r\n",
            "@@ -20 +20,2 @@\n",
            " tail\n",
            "+extra\n",
        );
        let parsed = parse_unified_diff_stream(Cursor::new(patch.as_bytes()));
        assert!(!parsed.is_binary);
        assert!(!parsed.truncated);
        assert_eq!(parsed.additions, 2);
        assert_eq!(parsed.deletions, 1);
        assert_eq!(parsed.hunks.len(), 2);
        assert_eq!(parsed.hunks[0].header, "@@ -1,3 +1,3 @@ fn main() {");
        assert_eq!(
            parsed.hunks[0].lines,
            vec![
                DiffLine {
                    line_type: DiffLineType::Context,
                    old_line: 1,
                    new_line: 1,
                    content: "line1".into(),
                },
                DiffLine {
                    line_type: DiffLineType::Del,
                    old_line: 2,
                    new_line: 0,
                    content: "old_line".into(),
                },
                DiffLine {
                    line_type: DiffLineType::Add,
                    old_line: 0,
                    new_line: 2,
                    content: "new_line".into(),
                },
            ]
        );
        assert_eq!(parsed.hunks[1].lines.len(), 2);
        assert_eq!(parsed.hunks[1].lines[1].new_line, 21);

        // 3. Binary detection (Binary files ... and GIT binary patch)
        let bin_patch = b"diff --git a/a.png b/a.png\nBinary files a/a.png and b/a.png differ\n";
        let bin_parsed = parse_unified_diff_stream(Cursor::new(bin_patch));
        assert!(bin_parsed.is_binary);
        assert!(bin_parsed.hunks.is_empty());

        let git_bin_patch = b"diff --git a/a.bin b/a.bin\nGIT binary patch\nliteral 4\n";
        let git_bin_parsed = parse_unified_diff_stream(Cursor::new(git_bin_patch));
        assert!(git_bin_parsed.is_binary);
        assert!(git_bin_parsed.hunks.is_empty());

        // 4. Non-UTF-8 lines never fail
        let mut non_utf8 = Vec::new();
        non_utf8.extend_from_slice(b"diff --git a/x b/x\n@@ -1 +1 @@\n+hello \xff world\n");
        let lossy = parse_unified_diff_stream(Cursor::new(non_utf8));
        assert_eq!(lossy.additions, 1);
        assert!(lossy.hunks[0].lines[0].content.contains('\u{FFFD}'));

        // 5. Line cap (MAX_DIFF_FILE_LINES) and never returning a trailing empty hunk header
        let mut many_lines = String::from("diff --git a/big.txt b/big.txt\n@@ -0,0 +1,1600 @@\n");
        for idx in 0..MAX_DIFF_FILE_LINES {
            many_lines.push_str(&format!("+line {idx}\n"));
        }
        many_lines.push_str("@@ -2000,0 +2000,1 @@\n+overflow\n");
        let line_capped = parse_unified_diff_stream(Cursor::new(many_lines.as_bytes()));
        assert!(line_capped.truncated);
        assert_eq!(line_capped.additions, MAX_DIFF_FILE_LINES);
        assert_eq!(line_capped.hunks.len(), 1);
        assert!(line_capped.hunks.iter().all(|h| !h.lines.is_empty()));

        // 6. Byte cap (MAX_DIFF_FILE_BYTES) splitting a single long multi-byte UTF-8 first line
        let header = "diff --git a/u.txt b/u.txt\n@@ -0,0 +1,1 @@\n";
        let mut huge_utf8 = String::from(header);
        huge_utf8.push('+');
        // Repeat 3-byte UTF-8 character '€' well past MAX_DIFF_FILE_BYTES
        while huge_utf8.len() <= MAX_DIFF_FILE_BYTES + 100 {
            huge_utf8.push('€');
        }
        huge_utf8.push('\n');
        let byte_capped = parse_unified_diff_stream(Cursor::new(huge_utf8.as_bytes()));
        assert!(byte_capped.truncated);
        assert_eq!(byte_capped.hunks.len(), 1);
        assert_eq!(byte_capped.hunks[0].lines.len(), 1);
        assert!(!byte_capped.hunks[0].lines[0].content.contains('\u{FFFD}'));
        assert!(
            header.len() + 1 + byte_capped.hunks[0].lines[0].content.len() <= MAX_DIFF_FILE_BYTES
        );

        // 7. Byte cap right after a second hunk header must not leave a trailing empty hunk
        let mut cap_after_hunk = String::from("diff --git a/b.txt b/b.txt\n@@ -1,1 +1,1 @@\n");
        let pad_line = format!("+{}\n", "a".repeat(1000));
        while cap_after_hunk.len() + pad_line.len() + 40 < MAX_DIFF_FILE_BYTES {
            cap_after_hunk.push_str(&pad_line);
        }
        cap_after_hunk.push_str("@@ -900,1 +900,1 @@\n");
        cap_after_hunk.push_str(&format!("+{}\n", "z".repeat(2000)));
        let no_empty_hunk = parse_unified_diff_stream(Cursor::new(cap_after_hunk.as_bytes()));
        assert!(no_empty_hunk.truncated);
        assert_eq!(no_empty_hunk.hunks.len(), 1);
        assert!(!no_empty_hunk.hunks[0].lines.is_empty());
    }

    #[test]
    fn extract_touched_files_from_messages_and_transcript_recovers_truncated_steps_and_all_arg_shapes()
     {
        // All 13 file-mutating tool names + all arg shapes + non-mutating tool ignored
        let msgs = vec![
            ChatMessage {
                tool_name: "read_file".into(),
                tool_args: r#"{"Path":"/repo/ignored.rs"}"#.into(),
                created_at_ms: 1_700_000_000_000,
                ..Default::default()
            },
            ChatMessage {
                tool_name: "edit_file".into(),
                tool_args: r#"{"Path":" \"/repo/a.rs\" "}"#.into(),
                created_at_ms: 1_700_000_010_000,
                ..Default::default()
            },
            ChatMessage {
                tool_name: "WRITE_FILE".into(),
                tool_args: r#"{"TargetFile":"/repo/b.rs"}"#.into(),
                created_at_ms: 1_700_000_020_000,
                ..Default::default()
            },
            ChatMessage {
                tool_name: "replace_file_content".into(),
                tool_args: r#"{"path":"/repo/c.rs"}"#.into(),
                created_at_ms: 1_700_000_030_000,
                ..Default::default()
            },
            ChatMessage {
                tool_name: "multi_replace_file_content".into(),
                tool_args: r#"{"file_path":"/repo/d.rs"}"#.into(),
                created_at_ms: 1_700_000_040_000,
                ..Default::default()
            },
            ChatMessage {
                tool_name: "write_to_file".into(),
                tool_args: r#"{"filePath":"/repo/e.rs"}"#.into(),
                created_at_ms: 1_700_000_050_000,
                ..Default::default()
            },
            ChatMessage {
                tool_name: "write".into(),
                tool_args: r#"{"file":"/repo/f.rs"}"#.into(),
                created_at_ms: 1_700_000_060_000,
                ..Default::default()
            },
            ChatMessage {
                tool_name: "create".into(),
                tool_args: r#"{"target_file":"/repo/g.rs"}"#.into(),
                created_at_ms: 1_700_000_070_000,
                ..Default::default()
            },
            ChatMessage {
                tool_name: "edit".into(),
                tool_args: r#"{"filename":"/repo/h.rs","file_name":"/repo/i.rs"}"#.into(),
                created_at_ms: 1_700_000_080_000,
                ..Default::default()
            },
            ChatMessage {
                tool_name: "patch".into(),
                tool_args: r#"{"old_path":"/repo/j1.rs","new_path":"/repo/j2.rs"}"#.into(),
                created_at_ms: 1_700_000_090_000,
                ..Default::default()
            },
            ChatMessage {
                tool_name: "apply_patch".into(),
                tool_args: r#"{"oldPath":"/repo/k1.rs","newPath":"/repo/k2.rs"}"#.into(),
                created_at_ms: 1_700_000_100_000,
                ..Default::default()
            },
            ChatMessage {
                tool_name: "multiedit".into(),
                tool_args: r#"{"paths":["/repo/l1.rs",{"path":"/repo/l2.rs"}],"files":["/repo/m.rs"]}"#
                    .into(),
                created_at_ms: 1_700_000_110_000,
                ..Default::default()
            },
            ChatMessage {
                tool_name: "file_change".into(),
                tool_args: r#"{"changes":[{"path":"/repo/n1.rs","movePath":"/repo/n2.rs"}],"grantRoot":"/repo/root"}"#
                    .into(),
                created_at_ms: 1_700_000_120_000,
                ..Default::default()
            },
            ChatMessage {
                tool_name: "editor".into(),
                tool_args: r#"{"content":[{"type":"diff","path":"/repo/o.rs"}]}"#.into(),
                created_at_ms: 1_700_000_130_000,
                ..Default::default()
            },
            // Trailing non-edit message updates last_step_ms without shifting first_edit_ms
            ChatMessage {
                tool_name: "run_command".into(),
                tool_args: r#"{"cmd":"cargo test"}"#.into(),
                created_at_ms: 1_700_000_200_000,
                ..Default::default()
            },
        ];

        let msg_scope = extract_touched_files_from_messages(&msgs);
        assert_eq!(msg_scope.first_edit_ms, Some(1_700_000_010_000));
        assert_eq!(msg_scope.last_step_ms, Some(1_700_000_200_000));
        for expected in [
            "/repo/a.rs",
            "/repo/b.rs",
            "/repo/c.rs",
            "/repo/d.rs",
            "/repo/e.rs",
            "/repo/f.rs",
            "/repo/g.rs",
            "/repo/h.rs",
            "/repo/i.rs",
            "/repo/j1.rs",
            "/repo/j2.rs",
            "/repo/k1.rs",
            "/repo/k2.rs",
            "/repo/l1.rs",
            "/repo/l2.rs",
            "/repo/m.rs",
            "/repo/n1.rs",
            "/repo/n2.rs",
            "/repo/o.rs",
            "/repo/root",
        ] {
            assert!(
                msg_scope.paths.iter().any(|p| p == expected),
                "missing expected path {expected}"
            );
        }
        assert!(!msg_scope.paths.iter().any(|p| p == "/repo/ignored.rs"));

        // Transcript extraction with step_index replacement + transcript_full.jsonl recovery
        let temp = TempDirGuard::new("transcript");
        let tx_path = temp.path().join("transcript.jsonl");
        let full_path = temp.path().join("transcript_full.jsonl");

        std::fs::write(
            &tx_path,
            concat!(
                // Step 1: initial edit later overwritten by newer step_index=1 entry
                r#"{"step_index":1,"created_at":"2026-12-14T01:00:00Z","tool_calls":[{"name":"edit_file","args":{"Path":"/repo/stale.rs"}}]}"#,
                "\n",
                r#"{"step_index":1,"created_at":"2026-12-14T01:00:05Z","tool_calls":[{"name":"edit_file","args":{"Path":"/repo/step1.rs"}}]}"#,
                "\n",
                // Step 2: truncated tool_calls flagged in truncated_fields -> must recover from transcript_full.jsonl
                r#"{"step_index":2,"created_at":"2026-12-14T01:01:00Z","truncated_fields":["tool_calls"],"tool_calls":[{"name":"edit_file","args":{"Path":"/repo/partial.rs"}}]}"#,
                "\n",
                // Step 3: unparseable tool_calls string -> must recover from transcript_full.jsonl
                r#"{"step_index":3,"created_at":"2026-12-14T01:02:00Z","tool_calls":"[truncated..."}"#,
                "\n",
                // Step 4: non-edit final step updates last_step_ms
                r#"{"step_index":4,"created_at":"2026-12-14T01:05:00Z","tool_calls":[{"name":"read_file","args":{"Path":"/repo/read_only.rs"}}]}"#,
                "\n"
            ),
        )
        .unwrap();

        std::fs::write(
            &full_path,
            concat!(
                r#"{"step_index":2,"created_at":"2026-12-14T01:01:00Z","tool_calls":[{"name":"edit_file","args":{"Path":"/repo/partial.rs"}},{"name":"write_file","args":{"TargetFile":"/repo/recovered2.rs"}}]}"#,
                "\n",
                r#"{"step_index":3,"created_at":"2026-12-14T01:02:00Z","tool_calls":[{"name":"apply_patch","args":{"oldPath":"/repo/old3.rs","newPath":"/repo/new3.rs"}}]}"#,
                "\n"
            ),
        )
        .unwrap();

        let tx_scope = extract_touched_files_from_transcript(&tx_path);
        assert_eq!(
            tx_scope.paths,
            vec![
                "/repo/new3.rs",
                "/repo/old3.rs",
                "/repo/partial.rs",
                "/repo/recovered2.rs",
                "/repo/step1.rs",
            ]
        );
        assert_eq!(
            tx_scope.first_edit_ms,
            crate::time_parse::parse_flexible_timestamp_ms("2026-12-14T01:00:05Z")
        );
        assert_eq!(
            tx_scope.last_step_ms,
            crate::time_parse::parse_flexible_timestamp_ms("2026-12-14T01:05:00Z")
        );
    }

    #[test]
    fn collect_session_diff_scope_merges_transcript_and_messages_and_rejects_unsafe_session_ids() {
        let temp = TempDirGuard::new("scope");
        let paths = WorkspacePaths::from_home(temp.path());

        let tx_dir = paths
            .antigravity_brain_dir
            .join("sess-1")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&tx_dir).unwrap();
        std::fs::write(
            tx_dir.join("transcript.jsonl"),
            r#"{"step_index":1,"created_at":"2026-12-14T02:00:00Z","tool_calls":[{"name":"edit_file","args":{"Path":"/repo/from_tx.rs"}}]}"#,
        )
        .unwrap();

        let cached = vec![ChatMessage {
            tool_name: "write_file".into(),
            tool_args: r#"{"Path":"/repo/from_msg.rs"}"#.into(),
            created_at_ms: 1_797_214_200_000,
            ..Default::default()
        }];

        // Single-agent Antigravity with non-empty transcript uses transcript directly.
        let single_agy = Session {
            id: "sess-1".into(),
            agent_type: AgentType::Antigravity,
            is_multi_agent: false,
            ..Default::default()
        };
        let single_scope = collect_session_diff_scope(&paths, &single_agy, Some(&cached));
        assert_eq!(single_scope.paths, vec!["/repo/from_tx.rs"]);

        // Multi-agent Antigravity merges both transcript and cached messages.
        let multi_agy = Session {
            id: "sess-1".into(),
            agent_type: AgentType::Antigravity,
            is_multi_agent: true,
            ..Default::default()
        };
        let multi_scope = collect_session_diff_scope(&paths, &multi_agy, Some(&cached));
        assert_eq!(
            multi_scope.paths,
            vec!["/repo/from_msg.rs", "/repo/from_tx.rs"]
        );

        // Unsafe traversal session.id must not read outside brain_dir.
        let escaped_dir = paths
            .antigravity_brain_dir
            .parent()
            .unwrap()
            .join("escaped")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&escaped_dir).unwrap();
        std::fs::write(
            escaped_dir.join("transcript.jsonl"),
            r#"{"step_index":1,"created_at":"2026-12-14T02:00:00Z","tool_calls":[{"name":"edit_file","args":{"Path":"/repo/secret.rs"}}]}"#,
        )
        .unwrap();

        let unsafe_sess = Session {
            id: "../escaped".into(),
            agent_type: AgentType::Antigravity,
            ..Default::default()
        };
        let unsafe_scope = collect_session_diff_scope(&paths, &unsafe_sess, Some(&[]));
        assert!(unsafe_scope.paths.is_empty());

        // Non-Antigravity agent uses cached_messages directly.
        let oc_sess = Session {
            id: "oc-1".into(),
            agent_type: AgentType::OpenCode,
            ..Default::default()
        };
        let oc_scope = collect_session_diff_scope(&paths, &oc_sess, Some(&cached));
        assert_eq!(oc_scope.paths, vec!["/repo/from_msg.rs"]);

        // When cached_messages is None and transcript has no edits, falls back to load_session_messages (hub.db).
        if let Some(parent) = paths.hub_db.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let conn = rusqlite::Connection::open(&paths.hub_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE kv_records (
                bucket TEXT NOT NULL,
                id TEXT NOT NULL,
                payload TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (bucket, id)
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO kv_records (bucket, id, payload, updated_at) VALUES (?1, ?2, ?3, '2026-12-14T02:00:00Z')",
            (
                "message",
                "oc-hub:1",
                r#"{"id":"m1","sessionId":"oc-hub","stepIndex":1,"role":"tool","toolName":"edit_file","toolArgs":"{\"Path\":\"/repo/from_hub.rs\"}","createdAt":1797214300}"#,
            ),
        )
        .unwrap();
        drop(conn);

        let oc_hub_sess = Session {
            id: "oc-hub".into(),
            agent_type: AgentType::OpenCode,
            ..Default::default()
        };
        let hub_scope = collect_session_diff_scope(&paths, &oc_hub_sess, None);
        assert_eq!(hub_scope.paths, vec!["/repo/from_hub.rs"]);
        assert_eq!(hub_scope.first_edit_ms, Some(1_797_214_300_000));
        assert_eq!(hub_scope.last_step_ms, Some(1_797_214_300_000));
    }

    fn sample_line(line_type: DiffLineType, old_line: u32, new_line: u32) -> DiffLine {
        DiffLine {
            line_type,
            old_line,
            new_line,
            content: String::new(),
        }
    }

    fn sample_diff(
        status: DiffFileStatus,
        additions: usize,
        deletions: usize,
        truncated: bool,
        hunks: Vec<DiffHunk>,
    ) -> SessionFileDiff {
        SessionFileDiff {
            path: "src/demo.rs".into(),
            status,
            additions,
            deletions,
            truncated,
            hunks,
            ..SessionFileDiff::default()
        }
    }

    #[test]
    fn map_diff_marks_pure_additions_on_working_tree_lines() {
        // Break: classifying insertions as Modified, or keying them by old-file numbers.
        let diff = sample_diff(
            DiffFileStatus::Modified,
            2,
            0,
            false,
            vec![DiffHunk {
                header: "@@ -10,3 +10,5 @@".into(),
                lines: vec![
                    sample_line(DiffLineType::Context, 10, 10),
                    sample_line(DiffLineType::Add, 0, 11),
                    sample_line(DiffLineType::Add, 0, 12),
                    sample_line(DiffLineType::Context, 11, 13),
                ],
            }],
        );

        let changes = map_diff_to_line_changes(&diff);

        assert_eq!(changes.status, Some(DiffFileStatus::Modified));
        assert_eq!(changes.additions, 2);
        assert_eq!(changes.deletions, 0);
        assert!(!changes.truncated);
        assert!(changes.deleted_markers.is_empty());
        assert_eq!(
            changes.lines,
            BTreeMap::from([(11, LineChangeKind::Added), (12, LineChangeKind::Added),])
        );
    }

    #[test]
    fn map_diff_anchors_top_deletion_on_line_one() {
        // Break: dropping a leading deletion, or anchoring it on the old line number.
        let diff = sample_diff(
            DiffFileStatus::Modified,
            0,
            1,
            false,
            vec![DiffHunk {
                header: "@@ -1,3 +1,2 @@".into(),
                lines: vec![
                    sample_line(DiffLineType::Del, 1, 0),
                    sample_line(DiffLineType::Context, 2, 1),
                    sample_line(DiffLineType::Context, 3, 2),
                ],
            }],
        );

        let changes = map_diff_to_line_changes(&diff);

        assert_eq!(changes.deleted_markers, vec![1]);
        assert_eq!(
            changes.lines,
            BTreeMap::from([(1, LineChangeKind::DeletedAbove)])
        );
    }

    #[test]
    fn map_diff_anchors_middle_deletion_on_the_following_line() {
        // Break: hanging a mid-file deletion on the previous line instead of the next survivor.
        let diff = sample_diff(
            DiffFileStatus::Modified,
            0,
            1,
            false,
            vec![DiffHunk {
                header: "@@ -4,4 +4,3 @@".into(),
                lines: vec![
                    sample_line(DiffLineType::Context, 4, 4),
                    sample_line(DiffLineType::Del, 5, 0),
                    sample_line(DiffLineType::Context, 6, 5),
                    sample_line(DiffLineType::Context, 7, 6),
                ],
            }],
        );

        let changes = map_diff_to_line_changes(&diff);

        assert_eq!(changes.deleted_markers, vec![5]);
        assert_eq!(
            changes.lines,
            BTreeMap::from([(5, LineChangeKind::DeletedAbove)])
        );
    }

    #[test]
    fn map_diff_anchors_eof_deletion_on_the_previous_line() {
        // Break: inventing a line past EOF, or marking the last survivor DeletedAbove.
        let with_context = sample_diff(
            DiffFileStatus::Modified,
            0,
            1,
            false,
            vec![DiffHunk {
                header: "@@ -8,3 +8,2 @@".into(),
                lines: vec![
                    sample_line(DiffLineType::Context, 8, 8),
                    sample_line(DiffLineType::Context, 9, 9),
                    sample_line(DiffLineType::Del, 10, 0),
                ],
            }],
        );
        let context_free = sample_diff(
            DiffFileStatus::Modified,
            0,
            1,
            false,
            vec![DiffHunk {
                header: "@@ -4 +3,0 @@".into(),
                lines: vec![sample_line(DiffLineType::Del, 4, 0)],
            }],
        );

        let with_context = map_diff_to_line_changes(&with_context);
        let context_free = map_diff_to_line_changes(&context_free);

        assert_eq!(with_context.deleted_markers, vec![9]);
        assert_eq!(
            with_context.lines,
            BTreeMap::from([(9, LineChangeKind::DeletedBelow)])
        );
        assert_eq!(context_free.deleted_markers, vec![3]);
        assert_eq!(
            context_free.lines,
            BTreeMap::from([(3, LineChangeKind::DeletedBelow)])
        );
    }

    #[test]
    fn map_diff_anchors_a_fully_deleted_file_on_line_one() {
        // Break: emitting no marker when the working tree has no surviving lines.
        let diff = sample_diff(
            DiffFileStatus::Deleted,
            0,
            2,
            false,
            vec![DiffHunk {
                header: "@@ -1,2 +0,0 @@".into(),
                lines: vec![
                    sample_line(DiffLineType::Del, 1, 0),
                    sample_line(DiffLineType::Del, 2, 0),
                ],
            }],
        );

        let changes = map_diff_to_line_changes(&diff);

        assert_eq!(changes.status, Some(DiffFileStatus::Deleted));
        assert_eq!(changes.deletions, 2);
        assert_eq!(changes.deleted_markers, vec![1]);
        assert_eq!(
            changes.lines,
            BTreeMap::from([(1, LineChangeKind::DeletedAbove)])
        );
    }

    #[test]
    fn map_diff_keeps_separate_markers_for_deletions_at_both_ends() {
        // Break: keeping only the first or last pure-deletion run in one hunk.
        let diff = sample_diff(
            DiffFileStatus::Modified,
            0,
            2,
            false,
            vec![DiffHunk {
                header: "@@ -1,4 +1,2 @@".into(),
                lines: vec![
                    sample_line(DiffLineType::Del, 1, 0),
                    sample_line(DiffLineType::Context, 2, 1),
                    sample_line(DiffLineType::Context, 3, 2),
                    sample_line(DiffLineType::Del, 4, 0),
                ],
            }],
        );

        let changes = map_diff_to_line_changes(&diff);

        assert_eq!(changes.deleted_markers, vec![1, 2]);
        assert_eq!(
            changes.lines,
            BTreeMap::from([
                (1, LineChangeKind::DeletedAbove),
                (2, LineChangeKind::DeletedBelow),
            ])
        );
    }

    #[test]
    fn map_diff_classifies_contiguous_delete_and_add_as_modified() {
        // Break: marking a replacement as Added and also emitting a deletion marker.
        let diff = sample_diff(
            DiffFileStatus::Modified,
            3,
            2,
            false,
            vec![DiffHunk {
                header: "@@ -2,4 +2,5 @@".into(),
                lines: vec![
                    sample_line(DiffLineType::Context, 2, 2),
                    sample_line(DiffLineType::Del, 3, 0),
                    sample_line(DiffLineType::Del, 4, 0),
                    sample_line(DiffLineType::Add, 0, 3),
                    sample_line(DiffLineType::Add, 0, 4),
                    sample_line(DiffLineType::Add, 0, 5),
                    sample_line(DiffLineType::Context, 5, 6),
                ],
            }],
        );

        let changes = map_diff_to_line_changes(&diff);

        assert!(changes.deleted_markers.is_empty());
        assert_eq!(changes.additions, 3);
        assert_eq!(changes.deletions, 2);
        assert_eq!(
            changes.lines,
            BTreeMap::from([
                (3, LineChangeKind::Modified),
                (4, LineChangeKind::Modified),
                (5, LineChangeKind::Modified),
            ])
        );
    }

    #[test]
    fn map_diff_preserves_working_tree_offsets_across_hunks() {
        // Break: numbering the second hunk from the old file, ignoring earlier insertions.
        let diff = sample_diff(
            DiffFileStatus::Modified,
            2,
            0,
            false,
            vec![
                DiffHunk {
                    header: "@@ -1,3 +1,4 @@".into(),
                    lines: vec![
                        sample_line(DiffLineType::Context, 1, 1),
                        sample_line(DiffLineType::Add, 0, 2),
                        sample_line(DiffLineType::Context, 2, 3),
                        sample_line(DiffLineType::Context, 3, 4),
                    ],
                },
                DiffHunk {
                    header: "@@ -20,3 +21,4 @@".into(),
                    lines: vec![
                        sample_line(DiffLineType::Context, 20, 21),
                        sample_line(DiffLineType::Add, 0, 22),
                        sample_line(DiffLineType::Context, 21, 23),
                        sample_line(DiffLineType::Context, 22, 24),
                    ],
                },
            ],
        );

        let changes = map_diff_to_line_changes(&diff);

        assert_eq!(
            changes.lines,
            BTreeMap::from([(2, LineChangeKind::Added), (22, LineChangeKind::Added)])
        );
    }

    #[test]
    fn map_diff_marks_every_line_added_for_untracked_and_added_files() {
        // Break: leaving new-file lines unmarked, or classifying them as Modified.
        let untracked = sample_diff(
            DiffFileStatus::Untracked,
            3,
            0,
            false,
            vec![DiffHunk {
                header: "@@ -0,0 +1,3 @@".into(),
                lines: vec![
                    sample_line(DiffLineType::Add, 0, 1),
                    sample_line(DiffLineType::Add, 0, 2),
                    sample_line(DiffLineType::Add, 0, 3),
                ],
            }],
        );
        let added = sample_diff(
            DiffFileStatus::Added,
            2,
            0,
            false,
            vec![DiffHunk {
                header: "@@ -0,0 +1,2 @@".into(),
                lines: vec![
                    sample_line(DiffLineType::Add, 0, 1),
                    sample_line(DiffLineType::Add, 0, 2),
                ],
            }],
        );

        let untracked = map_diff_to_line_changes(&untracked);
        let added = map_diff_to_line_changes(&added);

        assert_eq!(untracked.status, Some(DiffFileStatus::Untracked));
        assert_eq!(untracked.additions, 3);
        assert_eq!(untracked.deletions, 0);
        assert!(untracked.deleted_markers.is_empty());
        assert_eq!(
            untracked.lines,
            BTreeMap::from([
                (1, LineChangeKind::Added),
                (2, LineChangeKind::Added),
                (3, LineChangeKind::Added),
            ])
        );
        assert_eq!(added.status, Some(DiffFileStatus::Added));
        assert_eq!(
            added.lines,
            BTreeMap::from([(1, LineChangeKind::Added), (2, LineChangeKind::Added)])
        );
    }

    #[test]
    fn map_diff_returns_no_line_markers_for_an_empty_diff() {
        // Break: synthesizing a marker or a count when the diff has no hunks.
        let changes = map_diff_to_line_changes(&SessionFileDiff::default());

        assert_eq!(changes.status, Some(DiffFileStatus::Modified));
        assert_eq!(changes.additions, 0);
        assert_eq!(changes.deletions, 0);
        assert!(changes.lines.is_empty());
        assert!(changes.deleted_markers.is_empty());
        assert!(!changes.truncated);
    }

    #[test]
    fn map_diff_copies_truncated_flag_and_summary_counts() {
        // Break: clearing truncated, or recounting only the hunk lines that were parsed.
        let diff = sample_diff(
            DiffFileStatus::Modified,
            40,
            7,
            true,
            vec![DiffHunk {
                header: "@@ -1,1 +1,2 @@".into(),
                lines: vec![
                    sample_line(DiffLineType::Context, 1, 1),
                    sample_line(DiffLineType::Add, 0, 2),
                ],
            }],
        );

        let changes = map_diff_to_line_changes(&diff);

        assert!(changes.truncated);
        assert_eq!(changes.additions, 40);
        assert_eq!(changes.deletions, 7);
        assert_eq!(changes.lines, BTreeMap::from([(2, LineChangeKind::Added)]));
    }

    #[test]
    fn file_line_changes_json_uses_camel_case() {
        // Break: snake_case fields or variants, which would not match SessionFileDiff JSON.
        let diff = sample_diff(
            DiffFileStatus::Modified,
            1,
            2,
            false,
            vec![DiffHunk {
                header: "@@ -1,4 +1,3 @@".into(),
                lines: vec![
                    sample_line(DiffLineType::Context, 1, 1),
                    sample_line(DiffLineType::Del, 2, 0),
                    sample_line(DiffLineType::Add, 0, 2),
                    sample_line(DiffLineType::Context, 3, 3),
                    sample_line(DiffLineType::Del, 4, 0),
                ],
            }],
        );

        let changes = map_diff_to_line_changes(&diff);
        let value = serde_json::to_value(&changes).unwrap();

        assert!(value.get("deleted_markers").is_none());
        assert_eq!(value["status"], "modified");
        assert_eq!(value["additions"], 1);
        assert_eq!(value["deletions"], 2);
        assert_eq!(value["truncated"], false);
        assert_eq!(value["deletedMarkers"], serde_json::json!([3]));
        assert_eq!(value["lines"]["2"], "modified");
        assert_eq!(value["lines"]["3"], "deletedBelow");
        assert!(value["lines"].get("1").is_none());

        let restored: FileLineChanges = serde_json::from_value(value).unwrap();
        assert_eq!(restored, changes);
    }
}
