use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::gitdiff::{DiffFileStatus, DiffLineType, SessionFileDiff};
use crate::gitforge::models::{
    PRAgentReviewContextMode, PRAgentReviewStatus, PRDraftComment, PRDraftCommentSource,
    PRDraftSeverity, PRInlineReviewCommentInput, PRReviewDraft, PRReviewInput, PRReviewVerdict,
    PullRequestDetail, ReviewLineSide, now_epoch_ms,
};
use crate::review_prompt::{
    MAX_REVIEW_DIFF_BYTES, ReviewFocusPreset, push_code_block, truncate_diff_for_prompt,
};

/// Maximum unified diff bytes embedded in a PR agent review prompt in `diff_only` mode.
pub const MAX_PR_REVIEW_DIFF_BYTES: usize = MAX_REVIEW_DIFF_BYTES;

const MAX_PR_DESCRIPTION_BYTES: usize = 16 * 1024;
const MAX_REVIEW_THREADS_IN_PROMPT: usize = 50;
const MAX_THREAD_SNIPPET_BYTES: usize = 400;
const MAX_RAW_JSON_PROBES: usize = 256;
const FOLDED_NOTES_HEADER: &str = "### Additional Review Notes (outside current diff)";

static COMMENT_ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// Single inline comment parsed from an agent's structured PR review output.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedAgentComment {
    pub file_path: String,
    pub line: u32,
    pub side: ReviewLineSide,
    pub severity: PRDraftSeverity,
    pub body: String,
}

/// Structured result extracted from an agent's PR review response.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedAgentReview {
    pub summary: String,
    pub suggested_verdict: PRReviewVerdict,
    pub comments: Vec<ParsedAgentComment>,
    pub fallback_used: bool,
}

/// Result of validating an inline comment anchor against parsed PR file diffs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommentPositionValidation {
    pub file_path: String,
    pub old_path: String,
    pub out_of_diff: bool,
}

impl CommentPositionValidation {
    /// Returns `true` when the comment targets a valid line inside a diff hunk.
    pub fn is_valid(&self) -> bool {
        !self.out_of_diff
    }
}

/// Provider-ready review submission payload produced from a local [`PRReviewDraft`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PreparedReviewSubmission {
    pub input: PRReviewInput,
    pub folded_out_of_diff_count: usize,
    pub folded_comment_ids: Vec<String>,
    pub excluded_count: usize,
}

/// Builds a strictly read-only prompt instructing an agent to review a PR/MR and emit a single
/// fenced JSON block matching `{ summary, suggestedVerdict, comments }`.
pub fn build_pr_agent_review_prompt(
    detail: &PullRequestDetail,
    file_diffs: &HashMap<String, SessionFileDiff>,
    focus_preset: ReviewFocusPreset,
    custom_instructions: Option<&str>,
    context_mode: PRAgentReviewContextMode,
) -> String {
    build_pr_agent_review_prompt_with_diff_limit(
        detail,
        file_diffs,
        focus_preset,
        custom_instructions,
        context_mode,
        MAX_PR_REVIEW_DIFF_BYTES,
    )
}

fn build_pr_agent_review_prompt_with_diff_limit(
    detail: &PullRequestDetail,
    file_diffs: &HashMap<String, SessionFileDiff>,
    focus_preset: ReviewFocusPreset,
    custom_instructions: Option<&str>,
    context_mode: PRAgentReviewContextMode,
    max_diff_bytes: usize,
) -> String {
    let mut prompt = String::new();

    // 1. Read-only rules & context mode
    prompt.push_str(
        "You are performing a strictly read-only code review of a pull/merge request.\n\n",
    );
    prompt.push_str("Read-only rules (strictly enforced):\n");
    prompt.push_str("- Do NOT edit, create, delete, rename, or format any files.\n");
    prompt.push_str(
        "- Do NOT run any git mutation commands (for example: git commit, git checkout, \
         git switch, git reset, git restore, git stash, git apply, git rebase, git merge, \
         git cherry-pick, or git push).\n",
    );
    match context_mode {
        PRAgentReviewContextMode::Worktree => {
            prompt.push_str(
                "- Context mode: worktree. The PR head is checked out in a read-only worktree so \
                 you may inspect surrounding code without modifying files or git state. Any \
                 inline comments must still target lines inside the PR diff hunks.\n",
            );
        }
        PRAgentReviewContextMode::DiffOnly => {
            prompt.push_str(
                "- Context mode: diff_only. No local worktree is provided; base your review \
                 strictly on the PR metadata and unified diff below.\n",
            );
        }
    }
    prompt.push('\n');

    // 2. PR metadata
    let s = &detail.summary;
    prompt.push_str("PR/MR Metadata:\n");
    prompt.push_str(&format!("- Provider: {}\n", s.provider.display_name()));
    prompt.push_str(&format!("- Repository: {}\n", s.repo_full_name));
    prompt.push_str(&format!("- Number: #{}\n", s.number));
    prompt.push_str(&format!("- Title: {}\n", s.title));
    if !s.author.trim().is_empty() {
        prompt.push_str(&format!("- Author: {}\n", s.author.trim()));
    }
    prompt.push_str(&format!(
        "- Branches: {} -> {}\n",
        s.source_branch, s.target_branch
    ));
    if !s.head_sha.trim().is_empty() {
        prompt.push_str(&format!("- Head SHA: {}\n", s.head_sha.trim()));
    }
    if s.draft {
        prompt.push_str("- Status: draft\n");
    }
    prompt.push_str("- Description:\n");
    let desc = detail.body.trim();
    if desc.is_empty() {
        prompt.push_str("  (no description provided)\n");
    } else {
        let (capped_desc, truncated) = truncate_utf8_bytes(desc, MAX_PR_DESCRIPTION_BYTES);
        for line in capped_desc.lines() {
            prompt.push_str("  ");
            prompt.push_str(line);
            prompt.push('\n');
        }
        if truncated {
            prompt.push_str("  ... [description truncated]\n");
        }
    }
    prompt.push('\n');

    // 3. Focus preset & custom/extra instructions
    let custom_text = custom_instructions
        .map(str::trim)
        .filter(|text| !text.is_empty());
    prompt.push_str(&format!("Focus preset: {}\n", focus_preset.label()));
    match focus_preset {
        ReviewFocusPreset::Custom => {
            prompt.push_str("Focus instructions: ");
            prompt.push_str(
                custom_text.unwrap_or_else(|| ReviewFocusPreset::Custom.default_instructions()),
            );
            prompt.push('\n');
        }
        preset => {
            prompt.push_str("Focus instructions: ");
            prompt.push_str(preset.default_instructions());
            prompt.push('\n');
            if let Some(extra) = custom_text {
                prompt.push_str("Additional instructions: ");
                prompt.push_str(extra);
                prompt.push('\n');
            }
        }
    }
    prompt.push('\n');

    // 4. Existing review threads summary (avoid duplicate suggestions)
    if !detail.review_threads.is_empty() {
        prompt.push_str("Existing review threads (do NOT repeat issues already raised below):\n");
        let total_threads = detail.review_threads.len();
        for (idx, thread) in detail
            .review_threads
            .iter()
            .take(MAX_REVIEW_THREADS_IN_PROMPT)
            .enumerate()
        {
            let mut flags = Vec::new();
            if thread.is_resolved {
                flags.push("resolved");
            }
            if thread.is_outdated {
                flags.push("outdated");
            }
            let status = if flags.is_empty() {
                "open".to_string()
            } else {
                flags.join(", ")
            };
            let location = if thread.line > 0 {
                format!("{}:{}", thread.file_path, thread.line)
            } else {
                thread.file_path.clone()
            };
            prompt.push_str(&format!(
                "{}. `{location}` ({}, {status})",
                idx.saturating_add(1),
                thread.side.as_str()
            ));
            if let Some(root) = thread.comments.first() {
                let author = root.author.trim();
                let snippet = single_line_snippet(&root.body, MAX_THREAD_SNIPPET_BYTES);
                if !author.is_empty() && !snippet.is_empty() {
                    prompt.push_str(&format!(": {author}: {snippet}"));
                } else if !snippet.is_empty() {
                    prompt.push_str(&format!(": {snippet}"));
                }
                let replies = thread.comments.len().saturating_sub(1);
                if replies == 1 {
                    prompt.push_str(" (+1 reply)");
                } else if replies > 1 {
                    prompt.push_str(&format!(" (+{replies} replies)"));
                }
            }
            prompt.push('\n');
        }
        if total_threads > MAX_REVIEW_THREADS_IN_PROMPT {
            let omitted = total_threads.saturating_sub(MAX_REVIEW_THREADS_IN_PROMPT);
            prompt.push_str(&format!("... ({omitted} more review thread(s) omitted)\n"));
        }
        prompt.push('\n');
    }

    // 5. Changed files summary (deterministic ordering)
    let ordered_paths = collect_ordered_file_paths(detail, file_diffs);
    let summary_by_path: HashMap<&str, &crate::gitdiff::DiffFileSummary> =
        detail.files.iter().map(|f| (f.path.as_str(), f)).collect();

    prompt.push_str("Changed files:\n");
    if ordered_paths.is_empty() {
        prompt.push_str("- (none)\n");
    } else {
        for path in &ordered_paths {
            let summary = summary_by_path.get(path.as_str()).copied();
            let diff = file_diffs.get(path.as_str());
            let status = summary
                .map(|f| f.status)
                .or_else(|| diff.map(|d| d.status))
                .unwrap_or(DiffFileStatus::Modified);
            let old_path = summary
                .map(|f| f.old_path.as_str())
                .filter(|p| !p.trim().is_empty())
                .or_else(|| {
                    diff.map(|d| d.old_path.as_str())
                        .filter(|p| !p.trim().is_empty())
                })
                .unwrap_or("");
            let additions = summary
                .map(|f| f.additions)
                .or_else(|| diff.map(|d| d.additions))
                .unwrap_or(0);
            let deletions = summary
                .map(|f| f.deletions)
                .or_else(|| diff.map(|d| d.deletions))
                .unwrap_or(0);
            let is_binary =
                summary.is_some_and(|f| f.is_binary) || diff.is_some_and(|d| d.is_binary);
            let is_truncated = diff.is_some_and(|d| d.truncated);

            let display_path =
                if status == DiffFileStatus::Renamed && !old_path.is_empty() && old_path != path {
                    format!("{old_path} -> {path}")
                } else {
                    path.clone()
                };
            let mut tags = String::new();
            if is_binary {
                tags.push_str(" [binary]");
            }
            if is_truncated {
                tags.push_str(" [truncated]");
            }
            prompt.push_str(&format!(
                "- [{}] `{display_path}` (+{additions}/-{deletions}){tags}\n",
                diff_status_label(status)
            ));
        }
    }
    if detail.diff_truncated {
        prompt.push_str("Note: PR file list/diff was truncated by the provider.\n");
    }
    prompt.push('\n');

    // 6. Diff context (diff_only mode only)
    if context_mode == PRAgentReviewContextMode::DiffOnly {
        prompt.push_str("Unified diff:\n");
        let unified = render_unified_diff(&ordered_paths, file_diffs);
        if unified.trim().is_empty() {
            prompt.push_str("(no diff available)\n\n");
        } else {
            let (truncated, _was_truncated) = truncate_diff_for_prompt(&unified, max_diff_bytes);
            push_code_block(&mut prompt, "diff", &truncated);
            prompt.push('\n');
        }
    }

    // 7. Required JSON output schema
    prompt.push_str(
        "Output format:\n\
         End your final response with a single fenced `json` code block matching this exact schema:\n",
    );
    prompt.push_str(
        "```json\n\
         {\n\
           \"summary\": \"Concise overall review summary.\",\n\
           \"suggestedVerdict\": \"comment\",\n\
           \"comments\": [\n\
             {\n\
               \"filePath\": \"path/to/file.rs\",\n\
               \"line\": 42,\n\
               \"side\": \"new\",\n\
               \"severity\": \"warning\",\n\
               \"body\": \"Actionable explanation and suggested fix.\"\n\
             }\n\
           ]\n\
         }\n\
         ```\n\
         Allowed values:\n\
         - `suggestedVerdict`: `approve` | `request_changes` | `comment`\n\
         - `side`: `new` | `old`\n\
         - `severity`: `info` | `suggestion` | `warning` | `critical`\n\
         - Anchor every comment to a 1-based line number visible in the diff hunks (`new` for \
           added/context lines, `old` for deleted/context lines).\n",
    );

    prompt
}

/// Extracts structured PR review findings from raw agent output, falling back gracefully to raw
/// text in `summary` with `fallback_used = true` when no valid review JSON is present.
pub fn parse_agent_review_output(raw: &str) -> ParsedAgentReview {
    let trimmed_raw = raw.trim();
    if trimmed_raw.is_empty() {
        return ParsedAgentReview {
            summary: String::new(),
            suggested_verdict: PRReviewVerdict::Comment,
            comments: Vec::new(),
            fallback_used: true,
        };
    }

    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let blocks = extract_fenced_code_blocks(&normalized);

    // 1. Last valid fenced `json` block
    if let Some(parsed) = blocks
        .iter()
        .filter(|b| b.lang.eq_ignore_ascii_case("json"))
        .rev()
        .find_map(|b| parse_review_json_str(&b.content))
    {
        return parsed;
    }

    // 2. Last valid unlabeled fenced block
    if let Some(parsed) = blocks
        .iter()
        .filter(|b| b.lang.is_empty())
        .rev()
        .find_map(|b| parse_review_json_str(&b.content))
    {
        return parsed;
    }

    // 3. Raw JSON object fallback
    if let Some(parsed) = parse_review_json_str(trimmed_raw) {
        return parsed;
    }
    if let Some(parsed) = scan_last_raw_review_json(&normalized) {
        return parsed;
    }

    // 4. Graceful fallback
    ParsedAgentReview {
        summary: trimmed_raw.to_string(),
        suggested_verdict: PRReviewVerdict::Comment,
        comments: Vec::new(),
        fallback_used: true,
    }
}

/// Validates that `(file_path, line, side)` lands on a line inside `file_diffs` and normalizes
/// `file_path` and `old_path` from the matched [`SessionFileDiff`].
pub fn validate_comment_position(
    file_path: &str,
    line: u32,
    side: ReviewLineSide,
    file_diffs: &HashMap<String, SessionFileDiff>,
) -> CommentPositionValidation {
    let normalized_input = normalize_file_path(file_path);
    let Some(diff) = find_matching_file_diff(file_path, file_diffs) else {
        return CommentPositionValidation {
            file_path: normalized_input,
            old_path: String::new(),
            out_of_diff: true,
        };
    };

    let resolved_file_path = {
        let trimmed = diff.path.trim();
        if trimmed.is_empty() {
            normalized_input
        } else {
            trimmed.to_string()
        }
    };
    let resolved_old_path = diff.old_path.trim().to_string();

    if line == 0 || diff.is_binary || diff.hunks.is_empty() {
        return CommentPositionValidation {
            file_path: resolved_file_path,
            old_path: resolved_old_path,
            out_of_diff: true,
        };
    }

    let matched = diff.hunks.iter().any(|hunk| {
        hunk.lines.iter().any(|l| match side {
            ReviewLineSide::Old => {
                matches!(l.line_type, DiffLineType::Del | DiffLineType::Context)
                    && l.old_line == line
            }
            ReviewLineSide::New => {
                matches!(l.line_type, DiffLineType::Add | DiffLineType::Context)
                    && l.new_line == line
            }
        })
    });

    CommentPositionValidation {
        file_path: resolved_file_path,
        old_path: resolved_old_path,
        out_of_diff: !matched,
    }
}

/// Merges parsed agent findings into an optional existing draft, preserving human comments and
/// replacing prior agent findings.
pub fn merge_agent_review_into_draft(
    existing_draft: Option<&PRReviewDraft>,
    parsed: &ParsedAgentReview,
    head_sha: &str,
    file_diffs: &HashMap<String, SessionFileDiff>,
) -> PRReviewDraft {
    let now = now_epoch_ms();
    let trimmed_sha = head_sha.trim();
    let final_head_sha = if !trimmed_sha.is_empty() {
        trimmed_sha.to_string()
    } else {
        existing_draft
            .map(|d| d.head_sha.clone())
            .unwrap_or_default()
    };

    let agent_sourced = existing_draft.is_some_and(is_draft_agent_sourced);
    let overall_body = match existing_draft {
        None => parsed.summary.trim().to_string(),
        Some(prev) if prev.overall_body.trim().is_empty() || agent_sourced => {
            parsed.summary.trim().to_string()
        }
        Some(prev) => prev.overall_body.clone(),
    };
    let verdict = match existing_draft {
        None => parsed.suggested_verdict,
        Some(prev) if prev.verdict == PRReviewVerdict::Comment || agent_sourced => {
            parsed.suggested_verdict
        }
        Some(prev) => prev.verdict,
    };

    let mut comments: Vec<PRDraftComment> = existing_draft
        .map(|d| {
            d.comments
                .iter()
                .filter(|c| c.source == PRDraftCommentSource::Human)
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    for c in &parsed.comments {
        let body = c.body.trim();
        if body.is_empty() {
            continue;
        }
        let pos = validate_comment_position(&c.file_path, c.line, c.side, file_diffs);
        comments.push(PRDraftComment {
            id: generate_draft_comment_id("agent"),
            file_path: pos.file_path,
            old_path: pos.old_path,
            line: c.line,
            side: c.side,
            body: body.to_string(),
            source: PRDraftCommentSource::Agent,
            severity: c.severity,
            included: true,
            out_of_diff: pos.out_of_diff,
            created_at: now,
        });
    }

    PRReviewDraft {
        head_sha: final_head_sha,
        verdict,
        overall_body,
        comments,
        agent_run: existing_draft.and_then(|d| d.agent_run.clone()),
        updated_at: now,
    }
}

/// Re-validates every comment in `draft` against updated diffs and optionally updates `head_sha`.
/// Returns `true` if the draft changed.
pub fn revalidate_draft_against_diffs(
    draft: &mut PRReviewDraft,
    new_head_sha: &str,
    file_diffs: &HashMap<String, SessionFileDiff>,
) -> bool {
    let mut changed = false;
    let trimmed_sha = new_head_sha.trim();
    if !trimmed_sha.is_empty() && draft.head_sha != trimmed_sha {
        draft.head_sha = trimmed_sha.to_string();
        changed = true;
    }

    for comment in &mut draft.comments {
        let file_matched = find_matching_file_diff(&comment.file_path, file_diffs).is_some();
        let pos =
            validate_comment_position(&comment.file_path, comment.line, comment.side, file_diffs);
        if file_matched {
            if comment.file_path != pos.file_path {
                comment.file_path = pos.file_path;
                changed = true;
            }
            if comment.old_path != pos.old_path {
                comment.old_path = pos.old_path;
                changed = true;
            }
        }
        if comment.out_of_diff != pos.out_of_diff {
            comment.out_of_diff = pos.out_of_diff;
            changed = true;
        }
    }

    if changed {
        draft.updated_at = now_epoch_ms();
    }
    changed
}

/// Converts a local [`PRReviewDraft`] into a [`PreparedReviewSubmission`], filtering to
/// `included == true` comments and folding out-of-diff comments into `overall_body`.
pub fn prepare_review_submission_payload(
    draft: &PRReviewDraft,
    action_override: Option<PRReviewVerdict>,
    body_override: Option<&str>,
) -> PreparedReviewSubmission {
    let action = action_override
        .unwrap_or(draft.verdict)
        .as_str()
        .to_string();
    let base_body = body_override.unwrap_or(&draft.overall_body).trim();

    let mut inline_comments = Vec::new();
    let mut folded_lines = Vec::new();
    let mut folded_comment_ids = Vec::new();
    let mut excluded_count = 0usize;

    for comment in &draft.comments {
        if !comment.included {
            excluded_count = excluded_count.saturating_add(1);
            continue;
        }
        let body = comment.body.trim();
        if body.is_empty() {
            continue;
        }
        let trimmed_path = comment.file_path.trim();
        if comment.out_of_diff || comment.line == 0 || trimmed_path.is_empty() {
            folded_comment_ids.push(comment.id.clone());
            folded_lines.push(format_folded_comment(comment, body));
        } else {
            inline_comments.push(PRInlineReviewCommentInput {
                id: comment.id.clone(),
                file_path: trimmed_path.to_string(),
                old_path: comment.old_path.trim().to_string(),
                line: comment.line,
                side: comment.side,
                body: body.to_string(),
            });
        }
    }

    let final_body = if folded_lines.is_empty() {
        base_body.to_string()
    } else {
        let mut section = String::from(FOLDED_NOTES_HEADER);
        section.push('\n');
        section.push_str(&folded_lines.join("\n"));
        if base_body.is_empty() {
            section
        } else {
            format!("{base_body}\n\n{section}")
        }
    };

    let commit_sha = {
        let sha = draft.head_sha.trim();
        (!sha.is_empty()).then(|| sha.to_string())
    };

    let folded_out_of_diff_count = folded_comment_ids.len();
    PreparedReviewSubmission {
        input: PRReviewInput {
            action,
            body: final_body,
            commit_sha,
            comments: inline_comments,
            clear_draft: true,
        },
        folded_out_of_diff_count,
        folded_comment_ids,
        excluded_count,
    }
}

fn is_draft_agent_sourced(draft: &PRReviewDraft) -> bool {
    draft
        .agent_run
        .as_ref()
        .is_some_and(|r| r.status == PRAgentReviewStatus::Completed)
        || draft
            .comments
            .iter()
            .any(|c| c.source == PRDraftCommentSource::Agent)
}

fn generate_draft_comment_id(prefix: &str) -> String {
    let mut bytes = [0u8; 6];
    rand::thread_rng().fill_bytes(&mut bytes);
    let seq = COMMENT_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{prefix}-{hex}-{seq}")
}

fn format_folded_comment(comment: &PRDraftComment, body: &str) -> String {
    let severity = comment.severity.as_str().to_ascii_uppercase();
    let path = comment.file_path.trim();
    let location = if path.is_empty() {
        "(general)".to_string()
    } else if comment.line == 0 {
        format!("`{path}`")
    } else {
        format!("`{path}:{}` ({})", comment.line, comment.side.as_str())
    };
    let mut lines = body.lines();
    let first = lines.next().unwrap_or("");
    let mut out = format!("- **[{severity}]** {location}: {first}");
    for rest in lines {
        out.push_str("\n  ");
        out.push_str(rest);
    }
    out
}

fn diff_status_label(status: DiffFileStatus) -> &'static str {
    match status {
        DiffFileStatus::Modified => "modified",
        DiffFileStatus::Added => "added",
        DiffFileStatus::Deleted => "deleted",
        DiffFileStatus::Renamed => "renamed",
        DiffFileStatus::Untracked => "untracked",
    }
}

fn collect_ordered_file_paths(
    detail: &PullRequestDetail,
    file_diffs: &HashMap<String, SessionFileDiff>,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for file in &detail.files {
        if !file.path.trim().is_empty() && seen.insert(file.path.clone()) {
            out.push(file.path.clone());
        }
    }
    let mut extras: Vec<&String> = file_diffs
        .keys()
        .filter(|k| !k.trim().is_empty() && !seen.contains(*k))
        .collect();
    extras.sort();
    for key in extras {
        seen.insert(key.clone());
        out.push(key.clone());
    }
    out
}

fn render_unified_diff(
    ordered_paths: &[String],
    file_diffs: &HashMap<String, SessionFileDiff>,
) -> String {
    let mut out = String::new();
    for path in ordered_paths {
        let Some(diff) = file_diffs.get(path.as_str()) else {
            continue;
        };
        let old_path = if diff.old_path.trim().is_empty() {
            path.as_str()
        } else {
            diff.old_path.trim()
        };
        out.push_str(&format!("diff --git a/{old_path} b/{path}\n"));
        match diff.status {
            DiffFileStatus::Added | DiffFileStatus::Untracked => {
                out.push_str("--- /dev/null\n");
                out.push_str(&format!("+++ b/{path}\n"));
            }
            DiffFileStatus::Deleted => {
                out.push_str(&format!("--- a/{old_path}\n"));
                out.push_str("+++ /dev/null\n");
            }
            DiffFileStatus::Modified | DiffFileStatus::Renamed => {
                out.push_str(&format!("--- a/{old_path}\n"));
                out.push_str(&format!("+++ b/{path}\n"));
            }
        }
        if diff.is_binary {
            out.push_str(&format!("Binary files a/{old_path} and b/{path} differ\n"));
            continue;
        }
        for hunk in &diff.hunks {
            out.push_str(&hunk.header);
            out.push('\n');
            for line in &hunk.lines {
                let prefix = match line.line_type {
                    DiffLineType::Context => ' ',
                    DiffLineType::Add => '+',
                    DiffLineType::Del => '-',
                };
                out.push(prefix);
                out.push_str(&line.content);
                out.push('\n');
            }
        }
        if diff.truncated {
            out.push_str("... [file diff truncated]\n");
        }
    }
    out
}

fn floor_char_boundary(input: &str, index: usize) -> usize {
    if index >= input.len() {
        return input.len();
    }
    let mut idx = index;
    while idx > 0 && !input.is_char_boundary(idx) {
        idx = idx.saturating_sub(1);
    }
    idx
}

fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> (&str, bool) {
    if input.len() <= max_bytes {
        return (input, false);
    }
    let end = floor_char_boundary(input, max_bytes);
    (&input[..end], true)
}

fn single_line_snippet(text: &str, max_bytes: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let (slice, truncated) = truncate_utf8_bytes(&collapsed, max_bytes);
    if truncated {
        format!("{slice}...")
    } else {
        slice.to_string()
    }
}

struct FencedCodeBlock {
    lang: String,
    content: String,
}

fn extract_fenced_code_blocks(text: &str) -> Vec<FencedCodeBlock> {
    let mut blocks = Vec::new();
    let mut open_char: Option<char> = None;
    let mut open_len: usize = 0;
    let mut open_lang = String::new();
    let mut buf = String::new();

    for line in text.split('\n') {
        if let Some(fence_ch) = open_char {
            let trimmed = line.trim();
            if trimmed.len() >= open_len && trimmed.chars().all(|c| c == fence_ch) {
                blocks.push(FencedCodeBlock {
                    lang: std::mem::take(&mut open_lang),
                    content: std::mem::take(&mut buf),
                });
                open_char = None;
                open_len = 0;
                continue;
            }
            if !buf.is_empty() {
                buf.push('\n');
            }
            buf.push_str(line);
            continue;
        }

        let trimmed_start = line.trim_start_matches([' ', '\t']);
        let Some(ch @ ('`' | '~')) = trimmed_start.chars().next() else {
            continue;
        };
        let len = trimmed_start.chars().take_while(|c| *c == ch).count();
        if len < 3 {
            continue;
        }
        let info = &trimmed_start[len.saturating_mul(ch.len_utf8())..];
        if ch == '`' && info.contains('`') {
            continue;
        }
        let lang = info.split_whitespace().next().unwrap_or("").to_string();
        open_char = Some(ch);
        open_len = len;
        open_lang = lang;
        buf.clear();
    }

    if open_char.is_some() && !buf.trim().is_empty() {
        blocks.push(FencedCodeBlock {
            lang: open_lang,
            content: buf,
        });
    }

    blocks
}

fn parse_review_json_str(raw: &str) -> Option<ParsedAgentReview> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let value: Value = serde_json::from_str(trimmed).ok()?;
    parse_review_json_value(&value)
}

fn scan_last_raw_review_json(text: &str) -> Option<ParsedAgentReview> {
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let mut probes = 0usize;
    let mut last_valid: Option<ParsedAgentReview> = None;

    while pos < bytes.len() && probes < MAX_RAW_JSON_PROBES {
        let Some(rel) = text[pos..].find('{') else {
            break;
        };
        let start = pos.saturating_add(rel);
        let rest = &text[start.saturating_add(1)..];
        if !rest.trim_start().starts_with('"') {
            pos = start.saturating_add(1);
            continue;
        }
        probes = probes.saturating_add(1);
        let mut stream = serde_json::Deserializer::from_str(&text[start..]).into_iter::<Value>();
        if let Some(Ok(val)) = stream.next() {
            if let Some(parsed) = parse_review_json_value(&val) {
                last_valid = Some(parsed);
            }
            let advance = stream.byte_offset().max(1);
            pos = start.saturating_add(advance);
        } else {
            pos = start.saturating_add(1);
        }
    }

    last_valid
}

fn parse_review_json_value(value: &Value) -> Option<ParsedAgentReview> {
    let obj = value.as_object()?;
    let mut has_review_key = false;

    let summary_val = obj
        .get("summary")
        .or_else(|| obj.get("overallSummary"))
        .or_else(|| obj.get("overallBody"));
    let summary = match summary_val {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => {
            has_review_key = true;
            s.trim().to_string()
        }
        Some(_) => return None,
    };

    let verdict_val = obj
        .get("suggestedVerdict")
        .or_else(|| obj.get("suggested_verdict"))
        .or_else(|| obj.get("verdict"));
    let suggested_verdict = match verdict_val {
        None | Some(Value::Null) => PRReviewVerdict::Comment,
        Some(Value::String(s)) => {
            if let Some(v) = parse_verdict_lenient(s) {
                has_review_key = true;
                v
            } else {
                PRReviewVerdict::Comment
            }
        }
        Some(_) => PRReviewVerdict::Comment,
    };

    let comments = match obj.get("comments") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            has_review_key = true;
            items.iter().filter_map(parse_agent_comment_value).collect()
        }
        Some(_) => return None,
    };

    if !has_review_key {
        return None;
    }

    Some(ParsedAgentReview {
        summary,
        suggested_verdict,
        comments,
        fallback_used: false,
    })
}

fn parse_agent_comment_value(value: &Value) -> Option<ParsedAgentComment> {
    let obj = value.as_object()?;
    let body = obj
        .get("body")
        .or_else(|| obj.get("comment"))
        .or_else(|| obj.get("message"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();

    let file_path = obj
        .get("filePath")
        .or_else(|| obj.get("file_path"))
        .or_else(|| obj.get("path"))
        .and_then(Value::as_str)
        .map(normalize_file_path)
        .unwrap_or_default();

    let line = obj
        .get("line")
        .and_then(|v| match v {
            Value::Number(n) => n.as_u64().and_then(|u| u32::try_from(u).ok()),
            Value::String(s) => s.trim().parse::<u32>().ok(),
            _ => None,
        })
        .unwrap_or(0);

    let side = obj
        .get("side")
        .and_then(Value::as_str)
        .and_then(ReviewLineSide::parse)
        .unwrap_or(ReviewLineSide::New);

    let severity = obj
        .get("severity")
        .and_then(Value::as_str)
        .map(parse_severity_lenient)
        .unwrap_or(PRDraftSeverity::Info);

    Some(ParsedAgentComment {
        file_path,
        line,
        side,
        severity,
        body,
    })
}

fn parse_verdict_lenient(raw: &str) -> Option<PRReviewVerdict> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "approve" | "approved" => Some(PRReviewVerdict::Approve),
        "request_changes" | "request-changes" | "changes_requested" | "changes-requested"
        | "requestchanges" => Some(PRReviewVerdict::RequestChanges),
        "comment" | "commented" => Some(PRReviewVerdict::Comment),
        _ => None,
    }
}

fn parse_severity_lenient(raw: &str) -> PRDraftSeverity {
    match raw.trim().to_ascii_lowercase().as_str() {
        "critical" | "error" | "blocker" | "high" => PRDraftSeverity::Critical,
        "warning" | "warn" | "medium" => PRDraftSeverity::Warning,
        "suggestion" | "nit" | "nitpick" | "low" => PRDraftSeverity::Suggestion,
        _ => PRDraftSeverity::Info,
    }
}

fn normalize_file_path(raw: &str) -> String {
    let mut path = raw.trim().replace('\\', "/");
    while let Some(stripped) = path.strip_prefix("./") {
        path = stripped.to_string();
    }
    while let Some(stripped) = path.strip_prefix('/') {
        path = stripped.to_string();
    }
    path
}

fn find_matching_file_diff<'a>(
    file_path: &str,
    file_diffs: &'a HashMap<String, SessionFileDiff>,
) -> Option<&'a SessionFileDiff> {
    let trimmed = file_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(diff) = file_diffs.get(trimmed) {
        return Some(diff);
    }

    let normalized = normalize_file_path(trimmed);
    if normalized.is_empty() {
        return None;
    }
    if let Some(diff) = file_diffs.get(&normalized) {
        return Some(diff);
    }

    let stripped = normalized
        .strip_prefix("a/")
        .or_else(|| normalized.strip_prefix("b/"));
    if let Some(s) = stripped
        && let Some(diff) = file_diffs.get(s)
    {
        return Some(diff);
    }

    let mut keys: Vec<&String> = file_diffs.keys().collect();
    keys.sort();
    for candidate in [Some(normalized.as_str()), stripped].into_iter().flatten() {
        if let Some(diff) = keys
            .iter()
            .filter_map(|k| file_diffs.get(*k))
            .find(|d| normalize_file_path(&d.path) == candidate)
        {
            return Some(diff);
        }
        if let Some(diff) = keys.iter().filter_map(|k| file_diffs.get(*k)).find(|d| {
            !d.old_path.trim().is_empty() && normalize_file_path(&d.old_path) == candidate
        }) {
            return Some(diff);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gitdiff::{DiffFileStatus, DiffFileSummary};
    use crate::gitforge::lineage::parse_pr_unified_patch;
    use crate::gitforge::models::{
        GitProvider, PRAgentReviewRun, PRAgentReviewStatus, PRDraftComment, PRDraftCommentSource,
        PullRequestComment, PullRequestReviewThread, PullRequestSummary,
    };

    fn sample_detail() -> PullRequestDetail {
        PullRequestDetail {
            summary: PullRequestSummary {
                id: "repo-1#42".to_string(),
                watched_repo_id: "repo-1".to_string(),
                account_id: "acc-1".to_string(),
                provider: GitProvider::Github,
                repo_full_name: "acme/agent-desk".to_string(),
                number: 42,
                title: "Add structured PR review".to_string(),
                author: "octocat".to_string(),
                source_branch: "feat/pr-review".to_string(),
                target_branch: "main".to_string(),
                head_sha: "abc123def".to_string(),
                draft: true,
                ..Default::default()
            },
            body: "Implements read-only PR agent review helpers.".to_string(),
            files: vec![
                DiffFileSummary {
                    path: "src/lib.rs".to_string(),
                    status: DiffFileStatus::Modified,
                    additions: 2,
                    deletions: 1,
                    ..Default::default()
                },
                DiffFileSummary {
                    path: "src/new_name.rs".to_string(),
                    old_path: "src/old_name.rs".to_string(),
                    status: DiffFileStatus::Renamed,
                    additions: 1,
                    deletions: 0,
                    ..Default::default()
                },
            ],
            review_threads: vec![PullRequestReviewThread {
                id: "t-1".to_string(),
                file_path: "src/lib.rs".to_string(),
                line: 11,
                side: ReviewLineSide::New,
                is_resolved: false,
                is_outdated: true,
                comments: vec![
                    PullRequestComment {
                        id: "c-1".to_string(),
                        author: "alice".to_string(),
                        body: "Already flagged missing bounds check here.".to_string(),
                        kind: "comment".to_string(),
                        created_at: 100,
                        ..Default::default()
                    },
                    PullRequestComment {
                        id: "c-2".to_string(),
                        author: "bob".to_string(),
                        body: "Will fix in next commit.".to_string(),
                        kind: "comment".to_string(),
                        created_at: 200,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn sample_file_diffs() -> HashMap<String, SessionFileDiff> {
        let mut diffs = HashMap::new();
        let lib_patch = "@@ -10,4 +10,5 @@\n context_before\n-old_line\n+new_line_1\n+new_line_2\n context_after\n";
        diffs.insert(
            "src/lib.rs".to_string(),
            parse_pr_unified_patch("src/lib.rs", "", DiffFileStatus::Modified, lib_patch, false),
        );
        let renamed_patch = "@@ -1,2 +1,3 @@\n keep\n+added_after_rename\n end\n";
        diffs.insert(
            "src/new_name.rs".to_string(),
            parse_pr_unified_patch(
                "src/new_name.rs",
                "src/old_name.rs",
                DiffFileStatus::Renamed,
                renamed_patch,
                false,
            ),
        );
        let bin_diff =
            parse_pr_unified_patch("assets/logo.png", "", DiffFileStatus::Modified, "", true);
        diffs.insert("assets/logo.png".to_string(), bin_diff);
        diffs
    }

    #[test]
    fn prompt_diff_only_includes_metadata_threads_readonly_rules_schema_and_diff() {
        let detail = sample_detail();
        let diffs = sample_file_diffs();
        let prompt = build_pr_agent_review_prompt(
            &detail,
            &diffs,
            ReviewFocusPreset::BugsAndSecurity,
            Some("Check integer overflows carefully."),
            PRAgentReviewContextMode::DiffOnly,
        );

        assert!(prompt.contains("GitHub"));
        assert!(prompt.contains("acme/agent-desk"));
        assert!(prompt.contains("#42"));
        assert!(prompt.contains("Add structured PR review"));
        assert!(prompt.contains("feat/pr-review -> main"));
        assert!(prompt.contains("abc123def"));
        assert!(prompt.contains("draft"));
        assert!(prompt.contains("Implements read-only PR agent review helpers."));
        assert!(prompt.contains("octocat"));

        // Focus preset + additional instructions
        assert!(prompt.contains("Bugs & security"));
        assert!(prompt.contains("correctness bugs"));
        assert!(prompt.contains("Check integer overflows carefully."));

        // Existing review thread deduplication
        assert!(prompt.contains("Existing review threads"));
        assert!(prompt.contains("src/lib.rs:11"));
        assert!(prompt.contains("outdated"));
        assert!(prompt.contains("alice"));
        assert!(prompt.contains("Already flagged missing bounds check here."));
        assert!(prompt.contains("(+1 reply)"));

        // Read-only instructions
        assert!(prompt.contains("read-only"));
        assert!(prompt.contains("git commit"));
        assert!(prompt.contains("git push"));

        // Changed files summary and unified diff embedded
        assert!(prompt.contains("src/old_name.rs -> src/new_name.rs"));
        assert!(prompt.contains("diff --git a/src/lib.rs b/src/lib.rs"));
        assert!(prompt.contains("+new_line_1"));
        assert!(prompt.contains("Binary files a/assets/logo.png and b/assets/logo.png differ"));

        // JSON schema instructions
        assert!(prompt.contains("suggestedVerdict"));
        assert!(prompt.contains("filePath"));
        assert!(prompt.contains("request_changes"));
        assert!(prompt.contains("critical"));
    }

    #[test]
    fn prompt_worktree_mode_omits_unified_diff_body_and_keeps_file_summary() {
        let detail = sample_detail();
        let diffs = sample_file_diffs();
        let prompt = build_pr_agent_review_prompt(
            &detail,
            &diffs,
            ReviewFocusPreset::Custom,
            Some("Verify API backward compatibility only."),
            PRAgentReviewContextMode::Worktree,
        );

        assert!(prompt.contains("Focus preset: Custom"));
        assert!(prompt.contains("Verify API backward compatibility only."));
        assert!(prompt.contains("worktree"));
        assert!(prompt.contains("src/lib.rs"));
        assert!(prompt.contains("src/old_name.rs -> src/new_name.rs"));
        assert!(prompt.contains("assets/logo.png"));
        assert!(!prompt.contains("diff --git a/src/lib.rs b/src/lib.rs"));
        assert!(!prompt.contains("+new_line_1"));
    }

    #[test]
    fn prompt_truncates_large_utf8_diff_safely_and_caps_threads() {
        let mut detail = sample_detail();
        detail.review_threads = (0..55)
            .map(|idx| PullRequestReviewThread {
                id: format!("t-{idx}"),
                file_path: "src/lib.rs".to_string(),
                line: idx + 1,
                side: ReviewLineSide::New,
                is_resolved: idx % 2 == 0,
                comments: vec![PullRequestComment {
                    id: format!("c-{idx}"),
                    author: "reviewer".to_string(),
                    body: format!("Note {idx} {}", "é".repeat(300)),
                    ..Default::default()
                }],
                ..Default::default()
            })
            .collect();

        let mut diffs = HashMap::new();
        let mut patch = String::from("@@ -1,1 +1,1 @@\n+");
        patch.push_str(&"é".repeat(200));
        patch.push_str("TAIL_MUST_NOT_APPEAR\n");
        diffs.insert(
            "src/big.rs".to_string(),
            parse_pr_unified_patch("src/big.rs", "", DiffFileStatus::Modified, &patch, false),
        );

        let prompt = build_pr_agent_review_prompt_with_diff_limit(
            &detail,
            &diffs,
            ReviewFocusPreset::TestsAndEdgeCases,
            None,
            PRAgentReviewContextMode::DiffOnly,
            180,
        );

        assert!(prompt.contains("[diff truncated]"));
        assert!(!prompt.contains("TAIL_MUST_NOT_APPEAR"));
        assert!(prompt.contains("5 more review thread(s) omitted"));
        assert!(prompt.is_char_boundary(prompt.len()));
    }

    #[test]
    fn parse_extracts_last_valid_fenced_json_block_and_skips_invalid_trailing_blocks() {
        let raw = r#"Let me think through this carefully.

```json
{"summary":"Earlier draft","suggestedVerdict":"comment","comments":[]}
```

More analysis with a fake block:
```json
{ not valid json at all
```

```json
{"status":"ok"}
```

Final answer:
```json
{
  "summary": "Found one real bug and one nit.",
  "suggestedVerdict": "request-changes",
  "comments": [
    {
      "filePath": "./src\\lib.rs",
      "line": 11,
      "side": "right",
      "severity": "error",
      "body": "  Validate bounds before indexing.  "
    },
    {
      "file_path": "src/lib.rs",
      "line": "10",
      "side": "left",
      "severity": "nit",
      "body": "Keep old behavior documented."
    },
    {
      "filePath": "src/lib.rs",
      "line": 12,
      "body": "   "
    }
  ]
}
```
"#;

        let parsed = parse_agent_review_output(raw);
        assert!(!parsed.fallback_used);
        assert_eq!(parsed.summary, "Found one real bug and one nit.");
        assert_eq!(parsed.suggested_verdict, PRReviewVerdict::RequestChanges);
        assert_eq!(parsed.comments.len(), 2);
        assert_eq!(parsed.comments[0].file_path, "src/lib.rs");
        assert_eq!(parsed.comments[0].line, 11);
        assert_eq!(parsed.comments[0].side, ReviewLineSide::New);
        assert_eq!(parsed.comments[0].severity, PRDraftSeverity::Critical);
        assert_eq!(parsed.comments[0].body, "Validate bounds before indexing.");
        assert_eq!(parsed.comments[1].line, 10);
        assert_eq!(parsed.comments[1].side, ReviewLineSide::Old);
        assert_eq!(parsed.comments[1].severity, PRDraftSeverity::Suggestion);

        let trailing_bad = format!(
            "{raw}\n```json\n{{broken trailing json\n```\n```json\n{{\"unrelated\":true}}\n```"
        );
        let parsed_trailing = parse_agent_review_output(&trailing_bad);
        assert_eq!(parsed_trailing, parsed);
    }

    #[test]
    fn parse_supports_tilde_four_backtick_unlabeled_and_raw_json_fallback() {
        let tilde = "Thoughts\n~~~JSON\n{\"summary\":\"Tilde ok\",\"suggestedVerdict\":\"approved\",\"comments\":[]}\n~~~";
        let parsed_tilde = parse_agent_review_output(tilde);
        assert!(!parsed_tilde.fallback_used);
        assert_eq!(parsed_tilde.summary, "Tilde ok");
        assert_eq!(parsed_tilde.suggested_verdict, PRReviewVerdict::Approve);

        let four_bt = "````json\n{\"summary\":\"Code ```inside``` ok\",\"suggestedVerdict\":\"comment\",\"comments\":[]}\n````";
        let parsed_bt = parse_agent_review_output(four_bt);
        assert!(!parsed_bt.fallback_used);
        assert_eq!(parsed_bt.summary, "Code ```inside``` ok");

        let unlabeled = "Result:\n```\n{\"overallBody\":\"Unlabeled ok\",\"verdict\":\"request_changes\",\"comments\":[]}\n```";
        let parsed_unlabeled = parse_agent_review_output(unlabeled);
        assert!(!parsed_unlabeled.fallback_used);
        assert_eq!(parsed_unlabeled.summary, "Unlabeled ok");
        assert_eq!(
            parsed_unlabeled.suggested_verdict,
            PRReviewVerdict::RequestChanges
        );

        let raw_with_prose = "Note {not json} and {\"unrelated\": 1} then {\"summary\":\"Raw hit\",\"suggestedVerdict\":\"comment\",\"comments\":[{\"path\":\"src/lib.rs\",\"line\":11,\"severity\":\"warn\",\"comment\":\"Careful\"}]} trailing";
        let parsed_raw = parse_agent_review_output(raw_with_prose);
        assert!(!parsed_raw.fallback_used);
        assert_eq!(parsed_raw.summary, "Raw hit");
        assert_eq!(parsed_raw.comments.len(), 1);
        assert_eq!(parsed_raw.comments[0].severity, PRDraftSeverity::Warning);
        assert_eq!(parsed_raw.comments[0].body, "Careful");
    }

    #[test]
    fn parse_falls_back_gracefully_on_non_json_or_unrelated_json() {
        let plain = "  Looks mostly fine, just rename the variable.  ";
        let parsed_plain = parse_agent_review_output(plain);
        assert!(parsed_plain.fallback_used);
        assert_eq!(
            parsed_plain.summary,
            "Looks mostly fine, just rename the variable."
        );
        assert_eq!(parsed_plain.suggested_verdict, PRReviewVerdict::Comment);
        assert!(parsed_plain.comments.is_empty());

        let unrelated = "```json\n{\"status\":\"ok\",\"count\":3}\n```";
        let parsed_unrelated = parse_agent_review_output(unrelated);
        assert!(parsed_unrelated.fallback_used);
        assert_eq!(parsed_unrelated.summary, unrelated);
        assert!(parsed_unrelated.comments.is_empty());
    }

    #[test]
    fn validate_comment_position_checks_add_del_context_and_renames() {
        let diffs = sample_file_diffs();

        // Hunk in src/lib.rs: @@ -10,4 +10,5 @@
        // old=10/new=10 context_before
        // old=11        old_line (Del)
        // new=11        new_line_1 (Add)
        // new=12        new_line_2 (Add)
        // old=12/new=13 context_after
        assert_eq!(
            validate_comment_position("src/lib.rs", 10, ReviewLineSide::Old, &diffs),
            CommentPositionValidation {
                file_path: "src/lib.rs".to_string(),
                old_path: String::new(),
                out_of_diff: false,
            }
        );
        assert!(
            validate_comment_position("src/lib.rs", 10, ReviewLineSide::New, &diffs).is_valid()
        );
        assert!(
            validate_comment_position("src/lib.rs", 11, ReviewLineSide::Old, &diffs).is_valid()
        );
        assert!(
            validate_comment_position("src/lib.rs", 11, ReviewLineSide::New, &diffs).is_valid()
        );
        assert!(
            validate_comment_position("src/lib.rs", 12, ReviewLineSide::New, &diffs).is_valid()
        );
        assert!(
            validate_comment_position("src/lib.rs", 12, ReviewLineSide::Old, &diffs).is_valid()
        );
        assert!(
            validate_comment_position("src/lib.rs", 13, ReviewLineSide::New, &diffs).is_valid()
        );

        // Out-of-hunk or wrong side
        assert!(
            validate_comment_position("src/lib.rs", 13, ReviewLineSide::Old, &diffs).out_of_diff
        );
        assert!(
            validate_comment_position("src/lib.rs", 99, ReviewLineSide::New, &diffs).out_of_diff
        );
        assert!(
            validate_comment_position("src/lib.rs", 0, ReviewLineSide::New, &diffs).out_of_diff
        );

        // Binary and missing files
        assert!(
            validate_comment_position("assets/logo.png", 1, ReviewLineSide::New, &diffs)
                .out_of_diff
        );
        assert_eq!(
            validate_comment_position("./src/missing.rs", 5, ReviewLineSide::New, &diffs),
            CommentPositionValidation {
                file_path: "src/missing.rs".to_string(),
                old_path: String::new(),
                out_of_diff: true,
            }
        );
        assert_eq!(
            validate_comment_position("./a/missing.rs", 5, ReviewLineSide::New, &diffs),
            CommentPositionValidation {
                file_path: "a/missing.rs".to_string(),
                old_path: String::new(),
                out_of_diff: true,
            }
        );

        // Renamed file matched by new path and old path, plus b/ prefix normalization
        assert_eq!(
            validate_comment_position("b/src/new_name.rs", 2, ReviewLineSide::New, &diffs),
            CommentPositionValidation {
                file_path: "src/new_name.rs".to_string(),
                old_path: "src/old_name.rs".to_string(),
                out_of_diff: false,
            }
        );
        assert_eq!(
            validate_comment_position("src/old_name.rs", 1, ReviewLineSide::Old, &diffs),
            CommentPositionValidation {
                file_path: "src/new_name.rs".to_string(),
                old_path: "src/old_name.rs".to_string(),
                out_of_diff: false,
            }
        );
    }

    #[test]
    fn merge_preserves_human_comments_and_respects_running_agent_run() {
        let diffs = sample_file_diffs();
        let existing = PRReviewDraft {
            head_sha: "old-sha".to_string(),
            verdict: PRReviewVerdict::RequestChanges,
            overall_body: "Human overall note.".to_string(),
            comments: vec![
                PRDraftComment {
                    id: "human-1".to_string(),
                    file_path: "src/lib.rs".to_string(),
                    old_path: String::new(),
                    line: 10,
                    side: ReviewLineSide::New,
                    body: "Keep this human comment.".to_string(),
                    source: PRDraftCommentSource::Human,
                    severity: PRDraftSeverity::Warning,
                    included: false,
                    out_of_diff: false,
                    created_at: 10,
                },
                PRDraftComment {
                    id: "agent-old".to_string(),
                    file_path: "src/lib.rs".to_string(),
                    old_path: String::new(),
                    line: 11,
                    side: ReviewLineSide::New,
                    body: "Old agent comment to replace.".to_string(),
                    source: PRDraftCommentSource::Agent,
                    severity: PRDraftSeverity::Info,
                    included: true,
                    out_of_diff: false,
                    created_at: 20,
                },
            ],
            agent_run: Some(PRAgentReviewRun {
                run_id: "run-1".to_string(),
                status: PRAgentReviewStatus::Running,
                ..Default::default()
            }),
            updated_at: 30,
        };

        // First test with ONLY human comment + Running status: must NOT overwrite human body/verdict!
        let mut human_only_running = existing.clone();
        human_only_running
            .comments
            .retain(|c| c.source == PRDraftCommentSource::Human);

        let parsed = ParsedAgentReview {
            summary: "Agent summary.".to_string(),
            suggested_verdict: PRReviewVerdict::Approve,
            comments: vec![
                ParsedAgentComment {
                    file_path: "b/src/new_name.rs".to_string(),
                    line: 2,
                    side: ReviewLineSide::New,
                    severity: PRDraftSeverity::Suggestion,
                    body: "Add doc comment.".to_string(),
                },
                ParsedAgentComment {
                    file_path: "src/missing.rs".to_string(),
                    line: 50,
                    side: ReviewLineSide::New,
                    severity: PRDraftSeverity::Critical,
                    body: "Missing file finding.".to_string(),
                },
                ParsedAgentComment {
                    file_path: "src/lib.rs".to_string(),
                    line: 11,
                    side: ReviewLineSide::New,
                    severity: PRDraftSeverity::Info,
                    body: "   ".to_string(),
                },
            ],
            fallback_used: false,
        };

        let merged_running =
            merge_agent_review_into_draft(Some(&human_only_running), &parsed, "new-sha", &diffs);
        assert_eq!(merged_running.head_sha, "new-sha");
        assert_eq!(merged_running.overall_body, "Human overall note.");
        assert_eq!(merged_running.verdict, PRReviewVerdict::RequestChanges);
        assert_eq!(merged_running.comments.len(), 3);
        assert_eq!(merged_running.comments[0].id, "human-1");
        assert!(!merged_running.comments[0].included);
        assert_eq!(
            merged_running.comments[1].source,
            PRDraftCommentSource::Agent
        );
        assert_eq!(merged_running.comments[1].file_path, "src/new_name.rs");
        assert_eq!(merged_running.comments[1].old_path, "src/old_name.rs");
        assert!(merged_running.comments[1].included);
        assert!(!merged_running.comments[1].out_of_diff);
        assert!(merged_running.comments[2].out_of_diff);
        assert!(merged_running.comments[2].included);
        assert_ne!(merged_running.comments[1].id, merged_running.comments[2].id);

        // When draft already has agent comments (or Completed run), agent summary & verdict replace.
        let merged_agent =
            merge_agent_review_into_draft(Some(&existing), &parsed, "new-sha", &diffs);
        assert_eq!(merged_agent.overall_body, "Agent summary.");
        assert_eq!(merged_agent.verdict, PRReviewVerdict::Approve);
        assert_eq!(merged_agent.comments.len(), 3);
        assert!(merged_agent.comments.iter().all(|c| c.id != "agent-old"));
        assert!(merged_agent.agent_run.is_some());

        // When existing_draft is None, initialize directly from parsed output.
        let merged_none = merge_agent_review_into_draft(None, &parsed, "fresh-sha", &diffs);
        assert_eq!(merged_none.head_sha, "fresh-sha");
        assert_eq!(merged_none.overall_body, "Agent summary.");
        assert_eq!(merged_none.verdict, PRReviewVerdict::Approve);
        assert_eq!(merged_none.comments.len(), 2);
        assert!(merged_none.agent_run.is_none());

        // Existing draft with empty overall_body + Comment verdict + human comment updates summary/verdict while keeping human comment.
        let empty_human_draft = PRReviewDraft {
            head_sha: "base-sha".to_string(),
            verdict: PRReviewVerdict::Comment,
            overall_body: "   ".to_string(),
            comments: vec![PRDraftComment {
                id: "human-keep".to_string(),
                file_path: "src/lib.rs".to_string(),
                old_path: String::new(),
                line: 10,
                side: ReviewLineSide::New,
                body: "Preserve me too.".to_string(),
                source: PRDraftCommentSource::Human,
                severity: PRDraftSeverity::Info,
                included: true,
                out_of_diff: false,
                created_at: 5,
            }],
            agent_run: None,
            updated_at: 10,
        };
        let merged_empty =
            merge_agent_review_into_draft(Some(&empty_human_draft), &parsed, "", &diffs);
        assert_eq!(merged_empty.head_sha, "base-sha");
        assert_eq!(merged_empty.overall_body, "Agent summary.");
        assert_eq!(merged_empty.verdict, PRReviewVerdict::Approve);
        assert_eq!(merged_empty.comments.len(), 3);
        assert_eq!(merged_empty.comments[0].id, "human-keep");
    }

    #[test]
    fn revalidate_updates_head_sha_flips_out_of_diff_and_preserves_missing_paths() {
        let diffs = sample_file_diffs();
        let mut draft = PRReviewDraft {
            head_sha: "sha-1".to_string(),
            comments: vec![
                PRDraftComment {
                    id: "c1".to_string(),
                    file_path: "src/old_name.rs".to_string(),
                    old_path: String::new(),
                    line: 1,
                    side: ReviewLineSide::Old,
                    body: "Valid after rename match.".to_string(),
                    included: false,
                    out_of_diff: true,
                    ..Default::default()
                },
                PRDraftComment {
                    id: "c2".to_string(),
                    file_path: "src/lib.rs".to_string(),
                    line: 99,
                    side: ReviewLineSide::New,
                    body: "Now out of diff.".to_string(),
                    included: true,
                    out_of_diff: false,
                    ..Default::default()
                },
                PRDraftComment {
                    id: "c3".to_string(),
                    file_path: "removed/file.rs".to_string(),
                    old_path: "removed/prev.rs".to_string(),
                    line: 4,
                    side: ReviewLineSide::New,
                    body: "File vanished.".to_string(),
                    included: true,
                    out_of_diff: false,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        assert!(revalidate_draft_against_diffs(&mut draft, "sha-2", &diffs));
        assert_eq!(draft.head_sha, "sha-2");
        assert_eq!(draft.comments[0].file_path, "src/new_name.rs");
        assert_eq!(draft.comments[0].old_path, "src/old_name.rs");
        assert!(!draft.comments[0].out_of_diff);
        assert!(!draft.comments[0].included);
        assert!(draft.comments[1].out_of_diff);
        assert!(draft.comments[2].out_of_diff);
        assert_eq!(draft.comments[2].file_path, "removed/file.rs");
        assert_eq!(draft.comments[2].old_path, "removed/prev.rs");
        assert!(draft.updated_at > 0);

        // Idempotent second call reports no changes
        assert!(!revalidate_draft_against_diffs(&mut draft, "sha-2", &diffs));
    }

    #[test]
    fn prepare_submission_filters_included_and_folds_out_of_diff_comments() {
        let draft = PRReviewDraft {
            head_sha: "deadbeef".to_string(),
            verdict: PRReviewVerdict::Comment,
            overall_body: "Initial summary.".to_string(),
            comments: vec![
                PRDraftComment {
                    id: "in-1".to_string(),
                    file_path: "src/lib.rs".to_string(),
                    old_path: "src/prev.rs".to_string(),
                    line: 11,
                    side: ReviewLineSide::New,
                    body: "Fix this line.".to_string(),
                    severity: PRDraftSeverity::Warning,
                    included: true,
                    out_of_diff: false,
                    ..Default::default()
                },
                PRDraftComment {
                    id: "skip-1".to_string(),
                    file_path: "src/lib.rs".to_string(),
                    line: 12,
                    side: ReviewLineSide::New,
                    body: "Do not send me.".to_string(),
                    included: false,
                    out_of_diff: false,
                    ..Default::default()
                },
                PRDraftComment {
                    id: "fold-1".to_string(),
                    file_path: "src/other.rs".to_string(),
                    line: 42,
                    side: ReviewLineSide::Old,
                    body: "Line 1\nLine 2".to_string(),
                    severity: PRDraftSeverity::Critical,
                    included: true,
                    out_of_diff: true,
                    ..Default::default()
                },
                PRDraftComment {
                    id: "fold-2".to_string(),
                    file_path: "src/general.rs".to_string(),
                    line: 0,
                    side: ReviewLineSide::New,
                    body: "File-level note.".to_string(),
                    severity: PRDraftSeverity::Suggestion,
                    included: true,
                    out_of_diff: false,
                    ..Default::default()
                },
                PRDraftComment {
                    id: "empty-1".to_string(),
                    file_path: "src/lib.rs".to_string(),
                    line: 13,
                    side: ReviewLineSide::New,
                    body: "   ".to_string(),
                    included: true,
                    out_of_diff: false,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let prepared = prepare_review_submission_payload(
            &draft,
            Some(PRReviewVerdict::RequestChanges),
            Some("Override body."),
        );

        assert_eq!(prepared.input.action, "request_changes");
        assert_eq!(prepared.input.commit_sha.as_deref(), Some("deadbeef"));
        assert!(prepared.input.clear_draft);
        assert_eq!(prepared.excluded_count, 1);
        assert_eq!(prepared.folded_out_of_diff_count, 2);
        assert_eq!(prepared.folded_comment_ids, vec!["fold-1", "fold-2"]);
        assert_eq!(prepared.input.comments.len(), 1);
        assert_eq!(prepared.input.comments[0].id, "in-1");
        assert_eq!(prepared.input.comments[0].old_path, "src/prev.rs");
        assert!(
            prepared.input.body.starts_with(
                "Override body.\n\n### Additional Review Notes (outside current diff)\n"
            )
        );
        assert!(
            prepared
                .input
                .body
                .contains("- **[CRITICAL]** `src/other.rs:42` (old): Line 1\n  Line 2")
        );
        assert!(
            prepared
                .input
                .body
                .contains("- **[SUGGESTION]** `src/general.rs`: File-level note.")
        );

        // Empty base body + empty file_path should omit leading blank lines and label as (general).
        let empty_base_draft = PRReviewDraft {
            head_sha: String::new(),
            verdict: PRReviewVerdict::Approve,
            overall_body: "   ".to_string(),
            comments: vec![PRDraftComment {
                id: "gen-1".to_string(),
                file_path: "   ".to_string(),
                line: 0,
                side: ReviewLineSide::New,
                body: "General architectural note.".to_string(),
                severity: PRDraftSeverity::Info,
                included: true,
                out_of_diff: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let prepared_empty_base = prepare_review_submission_payload(&empty_base_draft, None, None);
        assert_eq!(prepared_empty_base.input.action, "approve");
        assert!(prepared_empty_base.input.commit_sha.is_none());
        assert!(
            prepared_empty_base
                .input
                .body
                .starts_with("### Additional Review Notes (outside current diff)\n")
        );
        assert!(
            prepared_empty_base
                .input
                .body
                .contains("- **[INFO]** (general): General architectural note.")
        );
    }

    #[test]
    fn validate_and_render_added_deleted_and_gitlab_modified_files() {
        let mut diffs = HashMap::new();
        diffs.insert(
            "src/added.rs".to_string(),
            parse_pr_unified_patch(
                "src/added.rs",
                "",
                DiffFileStatus::Added,
                "@@ -0,0 +1,2 @@\n+line1\n+line2\n",
                false,
            ),
        );
        diffs.insert(
            "src/deleted.rs".to_string(),
            parse_pr_unified_patch(
                "src/deleted.rs",
                "src/deleted.rs",
                DiffFileStatus::Deleted,
                "@@ -1,2 +0,0 @@\n-old1\n-old2\n",
                false,
            ),
        );
        diffs.insert(
            "src/gl_mod.rs".to_string(),
            parse_pr_unified_patch(
                "src/gl_mod.rs",
                "src/gl_mod.rs",
                DiffFileStatus::Modified,
                "@@ -1,2 +1,2 @@\n ctx\n-before\n+after\n",
                false,
            ),
        );

        assert!(
            validate_comment_position("src/added.rs", 2, ReviewLineSide::New, &diffs).is_valid()
        );
        assert!(
            validate_comment_position("src/added.rs", 2, ReviewLineSide::Old, &diffs).out_of_diff
        );

        let del_pos = validate_comment_position("src/deleted.rs", 1, ReviewLineSide::Old, &diffs);
        assert!(del_pos.is_valid());
        assert_eq!(del_pos.old_path, "src/deleted.rs");
        assert!(
            validate_comment_position("src/deleted.rs", 1, ReviewLineSide::New, &diffs).out_of_diff
        );

        let gl_pos = validate_comment_position("src/gl_mod.rs", 2, ReviewLineSide::New, &diffs);
        assert!(gl_pos.is_valid());
        assert_eq!(gl_pos.old_path, "src/gl_mod.rs");

        let detail = PullRequestDetail::default();
        let prompt = build_pr_agent_review_prompt(
            &detail,
            &diffs,
            ReviewFocusPreset::BugsAndSecurity,
            None,
            PRAgentReviewContextMode::DiffOnly,
        );
        assert!(prompt.contains("--- /dev/null\n+++ b/src/added.rs\n"));
        assert!(prompt.contains("--- a/src/deleted.rs\n+++ /dev/null\n"));
    }

    #[test]
    fn prompt_handles_empty_description_threads_diffs_and_blank_custom_focus() {
        let detail = PullRequestDetail::default();
        let diffs = HashMap::new();
        let prompt = build_pr_agent_review_prompt(
            &detail,
            &diffs,
            ReviewFocusPreset::Custom,
            Some("   "),
            PRAgentReviewContextMode::DiffOnly,
        );

        assert!(prompt.contains("(no description provided)"));
        assert!(prompt.contains("(no diff available)"));
        assert!(prompt.contains("Review the changes for correctness"));
        assert!(!prompt.contains("Existing review threads"));
    }
}
