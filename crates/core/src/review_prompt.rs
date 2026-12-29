use serde::{Deserialize, Serialize};

use crate::gitdiff::DiffLineType;

/// Maximum diff bytes embedded in a review prompt before deterministic truncation.
pub const MAX_REVIEW_DIFF_BYTES: usize = 64 * 1024;
/// Maximum staged diff bytes embedded in a commit message prompt before deterministic truncation.
pub const MAX_COMMIT_DIFF_BYTES: usize = 32 * 1024;

const DIFF_TRUNCATION_MARKER: &str = "\n... [diff truncated]\n";

/// One inline review comment anchored to a file and a line in a unified diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineReviewComment {
    pub file_path: String,
    pub line: u32,
    pub line_type: DiffLineType,
    pub body: String,
}

impl InlineReviewComment {
    pub fn new(
        file_path: impl Into<String>,
        line: u32,
        line_type: DiffLineType,
        body: impl Into<String>,
    ) -> Self {
        Self {
            file_path: file_path.into(),
            line,
            line_type,
            body: body.into(),
        }
    }
}

/// Review lens applied when building a review prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFocusPreset {
    #[default]
    BugsAndSecurity,
    MaintainabilityAndStyle,
    TestsAndEdgeCases,
    Custom,
}

impl ReviewFocusPreset {
    /// Human-readable preset label for prompt headers.
    pub fn label(self) -> &'static str {
        match self {
            Self::BugsAndSecurity => "Bugs & security",
            Self::MaintainabilityAndStyle => "Maintainability & style",
            Self::TestsAndEdgeCases => "Tests & edge cases",
            Self::Custom => "Custom",
        }
    }

    /// Built-in focus instructions, or a fallback when `Custom` has no extra text.
    pub fn default_instructions(self) -> &'static str {
        match self {
            Self::BugsAndSecurity => {
                "Prioritize correctness bugs, error handling gaps, and security vulnerabilities. \
                 Flag risky behavior with concrete failure scenarios and suggested fixes."
            }
            Self::MaintainabilityAndStyle => {
                "Focus on readability, modularity, naming, duplication, complexity, and consistency \
                 with the surrounding codebase. Prefer actionable, low-noise suggestions."
            }
            Self::TestsAndEdgeCases => {
                "Focus on missing or weak tests, boundary conditions, error paths, regressions, and \
                 untested behavior. Suggest concrete test cases where coverage is missing."
            }
            Self::Custom => {
                "Review the changes for correctness, security, clarity, and missing test coverage."
            }
        }
    }
}

/// Pure input describing a code review request to send to a coding agent.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewPromptInput {
    #[serde(default)]
    pub diff: String,
    #[serde(default)]
    pub comments: Vec<InlineReviewComment>,
    #[serde(default)]
    pub focus_preset: ReviewFocusPreset,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_focus: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overall_note: Option<String>,
}

impl ReviewPromptInput {
    pub fn new(diff: impl Into<String>, focus_preset: ReviewFocusPreset) -> Self {
        Self {
            diff: diff.into(),
            focus_preset,
            ..Self::default()
        }
    }

    pub fn with_comments(mut self, comments: Vec<InlineReviewComment>) -> Self {
        self.comments = comments;
        self
    }

    pub fn with_custom_focus(mut self, custom_focus: impl Into<String>) -> Self {
        self.custom_focus = Some(custom_focus.into());
        self
    }

    pub fn with_overall_note(mut self, overall_note: impl Into<String>) -> Self {
        self.overall_note = Some(overall_note.into());
        self
    }
}

/// Builds a review prompt containing focus instructions, anchored inline comments, and diff context.
pub fn build_review_prompt(input: &ReviewPromptInput) -> String {
    let mut prompt = String::new();
    prompt.push_str(
        "You are reviewing code changes. Give concrete, actionable feedback anchored to files and \
         lines.\n\n",
    );

    let custom_focus = input
        .custom_focus
        .as_deref()
        .map(str::trim)
        .filter(|focus| !focus.is_empty());
    let focus_text = match input.focus_preset {
        ReviewFocusPreset::Custom => {
            custom_focus.unwrap_or_else(|| ReviewFocusPreset::Custom.default_instructions())
        }
        preset => preset.default_instructions(),
    };
    prompt.push_str("Focus preset: ");
    prompt.push_str(input.focus_preset.label());
    prompt.push('\n');
    prompt.push_str("Focus instructions: ");
    prompt.push_str(focus_text);
    prompt.push_str("\n\n");

    if !input.comments.is_empty() {
        prompt.push_str("Inline review comments:\nAddress every comment below before finishing.\n");
        for (idx, comment) in input.comments.iter().enumerate() {
            let file_path = comment.file_path.trim();
            let display_path = if file_path.is_empty() {
                "(unknown file)"
            } else {
                file_path
            };
            prompt.push_str(&format!(
                "{}. `{display_path}:{}` ({})\n",
                idx.saturating_add(1),
                comment.line,
                line_type_label(comment.line_type)
            ));
            let body = comment.body.trim();
            if !body.is_empty() {
                prompt.push_str(body);
                prompt.push('\n');
            }
        }
        prompt.push('\n');
    }

    if let Some(note) = input
        .overall_note
        .as_deref()
        .map(str::trim)
        .filter(|note| !note.is_empty())
    {
        prompt.push_str("Overall review note:\n");
        prompt.push_str(note);
        prompt.push_str("\n\n");
    }

    prompt.push_str("Diff context:\n");
    if input.diff.trim().is_empty() {
        prompt.push_str("(no diff provided)\n");
    } else {
        let (diff, _truncated) = truncate_diff_for_prompt(&input.diff, MAX_REVIEW_DIFF_BYTES);
        push_code_block(&mut prompt, "diff", &diff);
    }

    prompt
}

/// Builds a concise Conventional Commit prompt from a staged diff, truncating oversized diffs safely.
pub fn build_commit_message_prompt(staged_diff: &str) -> String {
    let mut prompt = String::new();
    prompt
        .push_str("Write a concise Conventional Commit message for the staged changes below.\n\n");
    prompt.push_str("Rules:\n");
    prompt.push_str("- Format the subject as `<type>(<optional scope>): <summary>`.\n");
    prompt.push_str(
        "- Use one allowed type: feat, fix, docs, style, refactor, perf, test, build, ci, chore, \
         or revert.\n",
    );
    prompt.push_str(
        "- Use lowercase imperative mood, keep the subject at most 72 characters, and omit the \
         trailing period.\n",
    );
    prompt.push_str(
        "- Add a short body only when it clarifies non-obvious motivation or breaking changes.\n",
    );
    prompt
        .push_str("- Return only the commit message, with no code fences or extra commentary.\n\n");
    prompt.push_str("Staged diff:\n");

    if staged_diff.trim().is_empty() {
        prompt.push_str("(no staged changes)\n");
    } else {
        let (diff, _truncated) = truncate_diff_for_prompt(staged_diff, MAX_COMMIT_DIFF_BYTES);
        push_code_block(&mut prompt, "diff", &diff);
    }

    prompt
}

fn line_type_label(line_type: DiffLineType) -> &'static str {
    match line_type {
        DiffLineType::Add => "added",
        DiffLineType::Del => "deleted",
        DiffLineType::Context => "context",
    }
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

/// Truncates `diff` to at most `max_bytes` on a UTF-8 boundary, appending a fixed marker when it fits.
///
/// Returns `(truncated_diff, was_truncated)`. Truncation is deterministic and never splits a
/// multi-byte character. When `max_bytes` is smaller than the marker, the diff is simply cut to
/// the byte budget without a marker.
pub(crate) fn truncate_diff_for_prompt(diff: &str, max_bytes: usize) -> (String, bool) {
    if diff.len() <= max_bytes {
        return (diff.to_string(), false);
    }

    if max_bytes <= DIFF_TRUNCATION_MARKER.len() {
        let end = floor_char_boundary(diff, max_bytes);
        return (diff[..end].to_string(), true);
    }

    let prefix_budget = max_bytes.saturating_sub(DIFF_TRUNCATION_MARKER.len());
    let end = floor_char_boundary(diff, prefix_budget);
    let mut truncated = String::with_capacity(end.saturating_add(DIFF_TRUNCATION_MARKER.len()));
    truncated.push_str(&diff[..end]);
    truncated.push_str(DIFF_TRUNCATION_MARKER);
    (truncated, true)
}

fn code_fence_for(content: &str) -> String {
    let mut max_run = 0usize;
    let mut current_run = 0usize;
    for ch in content.chars() {
        if ch == '`' {
            current_run = current_run.saturating_add(1);
            max_run = max_run.max(current_run);
        } else {
            current_run = 0;
        }
    }
    "`".repeat(max_run.saturating_add(1).max(3))
}

pub(crate) fn push_code_block(out: &mut String, language: &str, content: &str) {
    let fence = code_fence_for(content);
    out.push_str(&fence);
    out.push_str(language);
    out.push('\n');
    out.push_str(content);
    if !content.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&fence);
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_comment(
        path: &str,
        line: u32,
        line_type: DiffLineType,
        body: &str,
    ) -> InlineReviewComment {
        InlineReviewComment::new(path, line, line_type, body)
    }

    #[test]
    fn review_prompt_without_comments_omits_comment_section_and_keeps_diff() {
        let input = ReviewPromptInput::new(
            "diff --git a/src/lib.rs b/src/lib.rs\n+pub fn added() {}\n",
            ReviewFocusPreset::BugsAndSecurity,
        );

        let prompt = build_review_prompt(&input);

        assert!(prompt.contains("Bugs & security"));
        assert!(prompt.contains("security vulnerabilities"));
        assert!(!prompt.contains("Inline review comments"));
        assert!(prompt.contains("+pub fn added() {}"));
    }

    #[test]
    fn review_prompt_anchors_multiple_comments_across_files_in_order() {
        let input = ReviewPromptInput::new(
            "diff --git a/src/lib.rs b/web/app.ts\n",
            ReviewFocusPreset::MaintainabilityAndStyle,
        )
        .with_comments(vec![
            sample_comment(
                "src/lib.rs",
                12,
                DiffLineType::Add,
                "Use saturating_add for the counter update.",
            ),
            sample_comment(
                "web/app.ts",
                7,
                DiffLineType::Del,
                "Keep this old fallback for Safari.",
            ),
            sample_comment(
                "src/lib.rs",
                20,
                DiffLineType::Context,
                "Extract the shared helper.",
            ),
        ]);

        let prompt = build_review_prompt(&input);
        let first = prompt
            .find("src/lib.rs:12")
            .expect("first anchored comment missing");
        let second = prompt
            .find("web/app.ts:7")
            .expect("second anchored comment missing");
        let third = prompt
            .find("src/lib.rs:20")
            .expect("third anchored comment missing");

        assert!(prompt.contains("Inline review comments"));
        assert!(prompt.contains("(added)"));
        assert!(prompt.contains("(deleted)"));
        assert!(prompt.contains("(context)"));
        assert!(prompt.contains("Use saturating_add for the counter update."));
        assert!(prompt.contains("Keep this old fallback for Safari."));
        assert!(prompt.contains("Extract the shared helper."));
        assert!(first < second);
        assert!(second < third);
    }

    #[test]
    fn review_prompt_formats_every_builtin_focus_preset() {
        let bugs = build_review_prompt(&ReviewPromptInput::new(
            "+fn main() {}\n",
            ReviewFocusPreset::BugsAndSecurity,
        ));
        let maintainability = build_review_prompt(&ReviewPromptInput::new(
            "+fn main() {}\n",
            ReviewFocusPreset::MaintainabilityAndStyle,
        ));
        let tests = build_review_prompt(&ReviewPromptInput::new(
            "+fn main() {}\n",
            ReviewFocusPreset::TestsAndEdgeCases,
        ));

        assert!(bugs.contains("Bugs & security"));
        assert!(bugs.contains("correctness bugs"));
        assert!(maintainability.contains("Maintainability & style"));
        assert!(maintainability.contains("readability"));
        assert!(tests.contains("Tests & edge cases"));
        assert!(tests.contains("boundary conditions"));
        assert_ne!(bugs, maintainability);
        assert_ne!(maintainability, tests);
    }

    #[test]
    fn review_prompt_uses_custom_focus_text_and_overall_note() {
        let input = ReviewPromptInput::new("+let x = 1;\n", ReviewFocusPreset::Custom)
            .with_comments(vec![sample_comment(
                "src/main.rs",
                3,
                DiffLineType::Add,
                "Rename x to something descriptive.",
            )])
            .with_custom_focus("Only review naming and API ergonomics.")
            .with_overall_note("Please keep the public API stable.");

        let prompt = build_review_prompt(&input);

        assert!(prompt.contains("Focus preset: Custom"));
        assert!(prompt.contains("Only review naming and API ergonomics."));
        assert!(prompt.contains("Please keep the public API stable."));
        assert!(!prompt.contains("security vulnerabilities"));
    }

    #[test]
    fn review_prompt_custom_preset_without_text_falls_back_cleanly() {
        let input = ReviewPromptInput::new("+let x = 1;\n", ReviewFocusPreset::Custom)
            .with_custom_focus("   ");

        let prompt = build_review_prompt(&input);

        assert!(prompt.contains("Focus preset: Custom"));
        assert!(prompt.contains("Review the changes for correctness"));
    }

    #[test]
    fn review_prompt_truncates_oversized_diff_on_utf8_boundary() {
        let exact = "a".repeat(MAX_REVIEW_DIFF_BYTES);
        let exact_prompt = build_review_prompt(&ReviewPromptInput::new(
            exact.clone(),
            ReviewFocusPreset::BugsAndSecurity,
        ));
        assert!(!exact_prompt.contains("[diff truncated]"));
        assert!(exact_prompt.contains(&exact));

        let mut oversized = "é".repeat(MAX_REVIEW_DIFF_BYTES); // 2 bytes per char
        oversized.push_str("tail-marker-should-not-appear");
        let prompt = build_review_prompt(&ReviewPromptInput::new(
            oversized,
            ReviewFocusPreset::BugsAndSecurity,
        ));
        assert!(prompt.contains("[diff truncated]"));
        assert!(!prompt.contains("tail-marker-should-not-appear"));
        assert!(prompt.is_char_boundary(prompt.len()));
        let diff_section = prompt
            .split("```diff\n")
            .nth(1)
            .and_then(|rest| rest.split("\n```").next())
            .expect("diff fence missing");
        assert!(diff_section.len() <= MAX_REVIEW_DIFF_BYTES);
    }

    #[test]
    fn commit_prompt_contains_conventional_commit_rules_and_staged_diff() {
        let prompt = build_commit_message_prompt(
            "diff --git a/crates/core/src/lib.rs b/crates/core/src/lib.rs\n+pub mod review_prompt;\n",
        );

        assert!(prompt.contains("Conventional Commit"));
        assert!(prompt.contains("feat"));
        assert!(prompt.contains("fix"));
        assert!(prompt.contains("Staged diff"));
        assert!(prompt.contains("+pub mod review_prompt;"));
    }

    #[test]
    fn commit_prompt_handles_empty_staged_diff() {
        let prompt = build_commit_message_prompt("   \n");

        assert!(prompt.contains("Conventional Commit"));
        assert!(prompt.contains("(no staged changes)"));
    }

    #[test]
    fn commit_prompt_truncates_oversized_diff_deterministically() {
        let exact = "b".repeat(MAX_COMMIT_DIFF_BYTES);
        let exact_prompt = build_commit_message_prompt(&exact);
        assert!(!exact_prompt.contains("[diff truncated]"));
        assert!(exact_prompt.contains(&exact));

        let mut oversized = "c".repeat(MAX_COMMIT_DIFF_BYTES - 1);
        oversized.push('é'); // crosses boundary by one extra byte
        oversized.push_str("tail-marker-should-not-appear");

        let first = build_commit_message_prompt(&oversized);
        let second = build_commit_message_prompt(&oversized);

        assert_eq!(first, second);
        assert!(first.contains("[diff truncated]"));
        assert!(!first.contains("tail-marker-should-not-appear"));
        let diff_section = first
            .split("```diff\n")
            .nth(1)
            .and_then(|rest| rest.split("\n```").next())
            .expect("diff fence missing");
        assert!(diff_section.len() <= MAX_COMMIT_DIFF_BYTES);
    }

    #[test]
    fn truncation_helper_respects_exact_boundaries_and_tiny_budgets() {
        let input = "abcdef";
        let (exact, exact_truncated) = truncate_diff_for_prompt(input, 6);
        assert_eq!(exact, "abcdef");
        assert!(!exact_truncated);

        let (one_less, truncated) = truncate_diff_for_prompt(input, 5);
        assert!(truncated);
        assert!(one_less.len() <= 5);
        assert_eq!(one_less, truncate_diff_for_prompt(input, 5).0);

        let (zero, zero_truncated) = truncate_diff_for_prompt(input, 0);
        assert_eq!(zero, "");
        assert!(zero_truncated);

        let marker_len = DIFF_TRUNCATION_MARKER.len();
        let multi = "🙂".repeat(20);
        let (tiny, tiny_truncated) = truncate_diff_for_prompt(&multi, marker_len + 2);
        assert!(tiny_truncated);
        assert!(tiny.is_char_boundary(tiny.len()));
        assert!(tiny.len() <= marker_len + 2);
    }
}
