use std::collections::{HashMap, HashSet};
use std::io::Cursor;

use crate::gitdiff::{DiffFileStatus, SessionFileDiff, parse_unified_diff_stream};
use crate::gitforge::models::{GitProvider, PRCherryPickLink, PullRequestSummary};

/// Parses a single-file unified diff patch string from GitHub/GitLab APIs into [`SessionFileDiff`].
pub fn parse_pr_unified_patch(
    path: &str,
    old_path: &str,
    status: DiffFileStatus,
    raw_patch: &str,
    is_binary: bool,
) -> SessionFileDiff {
    let mut out = SessionFileDiff {
        path: path.to_string(),
        old_path: old_path.to_string(),
        status,
        is_binary,
        truncated: false,
        additions: 0,
        deletions: 0,
        hunks: Vec::new(),
    };
    if is_binary || raw_patch.trim().is_empty() {
        return out;
    }

    let parsed = parse_unified_diff_stream(Cursor::new(raw_patch.as_bytes()));
    out.is_binary = parsed.is_binary;
    out.truncated = parsed.truncated;
    out.additions = parsed.additions;
    out.deletions = parsed.deletions;
    out.hunks = parsed.hunks;
    out
}

/// Extracts a same-repository parent PR/MR number from a PR/MR's description, title,
/// and source branch. Returns `0` when no valid parent reference is found or when
/// the extracted number equals `current_number`.
pub fn extract_cherry_pick_parent_number(
    _provider: GitProvider,
    title: &str,
    description: &str,
    source_branch: &str,
    current_number: i64,
) -> i64 {
    let parse_valid = |num: i64| -> i64 {
        if num > 0 && (current_number <= 0 || num != current_number) {
            num
        } else {
            0
        }
    };

    let desc = description.trim();
    if !desc.is_empty() {
        if let Some(n) = find_keyword_ref_in_text(desc, &["cherry-picked", "cherry-pick"]) {
            let valid = parse_valid(n);
            if valid > 0 {
                return valid;
            }
        }
        if let Some(n) = find_keyword_ref_in_text(desc, &["backported", "backport"]) {
            let valid = parse_valid(n);
            if valid > 0 {
                return valid;
            }
        }

        let lower_desc = desc.to_ascii_lowercase();
        let lower_branch = source_branch.trim().to_ascii_lowercase();
        let lower_title = title.trim().to_ascii_lowercase();
        let is_revert = lower_desc.contains("this reverts")
            || lower_branch.starts_with("revert-")
            || lower_title.starts_with("revert ");
        let has_cherry_pick_signal = lower_branch.starts_with("cherry-pick-")
            || lower_desc.contains("cherry-pick")
            || lower_title.contains("cherry-pick");
        if has_cherry_pick_signal
            && !is_revert
            && let Some(n) = find_see_merge_request_ref(desc)
        {
            let valid = parse_valid(n);
            if valid > 0 {
                return valid;
            }
        }
    }

    let clean_title = title.trim();
    if !clean_title.is_empty()
        && let Some(n) = find_title_cherry_pick_ref(clean_title)
    {
        let valid = parse_valid(n);
        if valid > 0 {
            return valid;
        }
    }

    0
}

/// Extracts the lowercase hex SHA prefix from a GitLab cherry-pick branch name
/// (e.g. `"cherry-pick-1a2b3c4d"` or `"cherry-pick-1a2b3c4d-1733800000"`).
pub fn extract_cherry_pick_branch_sha(source_branch: &str) -> String {
    let trimmed = source_branch.trim();
    let lower = trimmed.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("cherry-pick-") else {
        return String::new();
    };
    let (sha_part, suffix_part) = match rest.split_once('-') {
        Some((sha, suffix)) => (sha, Some(suffix)),
        None => (rest, None),
    };
    if !(7..=40).contains(&sha_part.len()) || !sha_part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return String::new();
    }
    if let Some(suffix) = suffix_part
        && (suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()))
    {
        return String::new();
    }
    sha_part.to_string()
}

/// Walks `direct_parent` pointers with cycle protection to find the root parent number
/// so UI trees never nest deeper than 1 level. Returns `0` when there is no parent or a cycle.
pub fn resolve_root_parent_number(child_num: i64, direct_parent: &HashMap<i64, i64>) -> i64 {
    if child_num <= 0 || direct_parent.is_empty() {
        return 0;
    }
    let Some(&first) = direct_parent.get(&child_num) else {
        return 0;
    };
    if first <= 0 || first == child_num {
        return 0;
    }
    let mut visited = HashSet::new();
    visited.insert(child_num);
    let mut cur = first;
    loop {
        if !visited.insert(cur) {
            return 0;
        }
        match direct_parent.get(&cur).copied() {
            Some(next) if next > 0 => {
                if next == cur {
                    return 0;
                }
                cur = next;
            }
            _ => return cur,
        }
    }
}

/// Matches a child PR's `cherry-pick-<sha>` source branch against known merged PRs in the same repo.
pub fn match_branch_sha_parent(
    pr: &PullRequestSummary,
    candidates: &HashMap<i64, PullRequestSummary>,
) -> i64 {
    let sha_prefix = extract_cherry_pick_branch_sha(&pr.source_branch);
    if sha_prefix.is_empty() {
        return 0;
    }
    let mut matched_num = 0_i64;
    for (&num, cand) in candidates {
        if num == pr.number {
            continue;
        }
        let msha = cand.merge_commit_sha.trim().to_ascii_lowercase();
        let mut is_match = !msha.is_empty() && msha.starts_with(&sha_prefix);
        if !is_match && cand.state.eq_ignore_ascii_case("merged") {
            let hsha = cand.head_sha.trim().to_ascii_lowercase();
            is_match = !hsha.is_empty() && hsha.starts_with(&sha_prefix);
        }
        if is_match {
            if matched_num != 0 && matched_num != num {
                return 0; // Ambiguous prefix match
            }
            matched_num = num;
        }
    }
    matched_num
}

/// Combines persisted SQLite cherry-pick links, description/title parsed parent numbers,
/// and `cherry-pick-<sha>` branch fallbacks into a `child_number -> direct_parent_number` map.
pub fn build_repo_parent_links(
    known_by_num: &HashMap<i64, PullRequestSummary>,
    persisted_links: &HashMap<i64, PRCherryPickLink>,
) -> HashMap<i64, i64> {
    let mut direct_parent = HashMap::with_capacity(known_by_num.len() + persisted_links.len());
    for (&child_num, link) in persisted_links {
        if child_num > 0 && link.parent_number > 0 && link.parent_number != child_num {
            direct_parent.insert(child_num, link.parent_number);
        }
    }
    for (&num, pr) in known_by_num {
        if direct_parent.get(&num).copied().unwrap_or(0) > 0 {
            continue;
        }
        if pr.cherry_pick_of_number > 0 && pr.cherry_pick_of_number != num {
            direct_parent.insert(num, pr.cherry_pick_of_number);
            continue;
        }
        let sha_parent = match_branch_sha_parent(pr, known_by_num);
        if sha_parent > 0 {
            direct_parent.insert(num, sha_parent);
        }
    }
    direct_parent
}

/// Returns a shallow summary copy with nested `cherry_picks` and `is_context_parent` cleared.
pub fn strip_nested_pr_fields(mut pr: PullRequestSummary) -> PullRequestSummary {
    pr.cherry_picks.clear();
    pr.is_context_parent = false;
    pr
}

/// Effective timestamp of a single PR summary (`merged_at` for merged PRs when available, else `updated_at`).
pub fn pr_timestamp(pr: &PullRequestSummary) -> i64 {
    if pr.state.eq_ignore_ascii_case("merged")
        && let Some(merged_at) = pr.merged_at
        && merged_at > 0
    {
        return merged_at;
    }
    pr.updated_at
}

/// Effective timestamp of a PR group (max of parent and any nested cherry-pick children).
pub fn effective_pr_timestamp(pr: &PullRequestSummary) -> i64 {
    let mut best = pr_timestamp(pr);
    for child in &pr.cherry_picks {
        best = best.max(pr_timestamp(child));
    }
    best
}

/// Sorts top-level PR summaries by newest effective activity descending.
pub fn sort_pr_summaries(out: &mut [PullRequestSummary]) {
    out.sort_by(|a, b| {
        effective_pr_timestamp(b)
            .cmp(&effective_pr_timestamp(a))
            .then_with(|| a.watched_repo_id.cmp(&b.watched_repo_id))
            .then_with(|| a.number.cmp(&b.number))
    });
}

/// Sorts nested cherry-pick children: open children first, then newest activity descending.
pub fn sort_child_pr_summaries(children: &mut [PullRequestSummary]) {
    children.sort_by(|a, b| {
        let a_open = a.state.eq_ignore_ascii_case("open");
        let b_open = b.state.eq_ignore_ascii_case("open");
        b_open
            .cmp(&a_open)
            .then_with(|| pr_timestamp(b).cmp(&pr_timestamp(a)))
            .then_with(|| b.number.cmp(&a.number))
    });
}

fn find_keyword_ref_in_text(text: &str, keywords: &[&str]) -> Option<i64> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut search_from = 0;
    while search_from < bytes.len() {
        let mut best_match: Option<(usize, usize)> = None;
        for kw in keywords {
            if let Some(rel) = lower[search_from..].find(kw) {
                let start = search_from + rel;
                let end = start + kw.len();
                let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
                let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
                if left_ok && right_ok {
                    match best_match {
                        Some((best_start, _)) if start >= best_start => {}
                        _ => best_match = Some((start, end)),
                    }
                }
            }
        }
        let Some((_start, after_kw)) = best_match else {
            break;
        };
        let rest = lower[after_kw..].trim_start();
        let after_prep = rest
            .strip_prefix("from")
            .or_else(|| rest.strip_prefix("of"))
            .filter(|s| s.starts_with(char::is_whitespace));
        if let Some(after_prep) = after_prep {
            let mut cursor = after_prep.trim_start();
            for prefix in ["merge request", "pull request", "mr", "pr"] {
                if let Some(after_label) = cursor.strip_prefix(prefix)
                    && (after_label.starts_with(char::is_whitespace)
                        || after_label.starts_with('!')
                        || after_label.starts_with('#'))
                {
                    cursor = after_label.trim_start();
                    break;
                }
            }
            if let Some(num) = parse_bang_or_hash_number(cursor) {
                return Some(num);
            }
        }
        search_from = after_kw;
    }
    None
}

fn find_see_merge_request_ref(text: &str) -> Option<i64> {
    let lower = text.to_ascii_lowercase();
    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find("see merge request") {
        let after = search_from + rel + "see merge request".len();
        let rest = lower[after..].trim_start();
        // Token until whitespace, e.g. `team/app!42` or `!42`
        let token = rest.split_whitespace().next().unwrap_or("");
        if let Some((_, after_bang)) = token.rsplit_once('!')
            && let Some(num) = parse_leading_digits(after_bang)
        {
            return Some(num);
        }
        search_from = after;
    }
    None
}

fn find_title_cherry_pick_ref(title: &str) -> Option<i64> {
    let lower = title.to_ascii_lowercase();
    for kw in ["cherry-pick", "backport"] {
        let mut search_from = 0;
        while let Some(rel) = lower[search_from..].find(kw) {
            let after_kw = search_from + rel + kw.len();
            let mut cursor = lower[after_kw..].trim_start();
            if let Some(after_prep) = cursor
                .strip_prefix("from")
                .or_else(|| cursor.strip_prefix("of"))
                .filter(|s| s.starts_with(char::is_whitespace))
            {
                cursor = after_prep.trim_start();
            }
            if let Some(num) = parse_bang_or_hash_number(cursor) {
                return Some(num);
            }
            search_from = after_kw;
        }
    }
    None
}

fn parse_bang_or_hash_number(s: &str) -> Option<i64> {
    let rest = s.strip_prefix('!').or_else(|| s.strip_prefix('#'))?;
    parse_leading_digits(rest)
}

fn parse_leading_digits(s: &str) -> Option<i64> {
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<i64>().ok().filter(|&n| n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_cherry_pick_parent_from_description_gitlab_native_and_title() {
        assert_eq!(
            extract_cherry_pick_parent_number(
                GitProvider::Gitlab,
                "Cherry-pick: Fix auth",
                "Cherry-picked from !42 (abcdef12)",
                "cherry-pick-abcdef12",
                55
            ),
            42
        );
        assert_eq!(
            extract_cherry_pick_parent_number(
                GitProvider::Github,
                "Backport #18",
                "Backported from pull request #18 to release/1.0",
                "backport-18",
                99
            ),
            18
        );
        // GitLab native web UI cherry-pick format
        assert_eq!(
            extract_cherry_pick_parent_number(
                GitProvider::Gitlab,
                "Cherry-pick 'Fix crash'",
                "Fix crash\n\nSee merge request team/app!77",
                "cherry-pick-deadbeef",
                88
            ),
            77
        );
        // Revert MR must NOT be misclassified as cherry-pick
        assert_eq!(
            extract_cherry_pick_parent_number(
                GitProvider::Gitlab,
                "Revert \"Fix crash\"",
                "This reverts merge request !77\n\nSee merge request team/app!77",
                "revert-deadbeef",
                89
            ),
            0
        );
        // Self-reference rejected
        assert_eq!(
            extract_cherry_pick_parent_number(
                GitProvider::Gitlab,
                "Cherry-pick !55",
                "Cherry-picked from !55",
                "cherry-pick-abcdef12",
                55
            ),
            0
        );
    }

    #[test]
    fn extracts_branch_sha_and_resolves_root_parent_without_cycles() {
        assert_eq!(
            extract_cherry_pick_branch_sha("cherry-pick-1A2B3C4D"),
            "1a2b3c4d"
        );
        assert_eq!(
            extract_cherry_pick_branch_sha("cherry-pick-1a2b3c4d-1733800000"),
            "1a2b3c4d"
        );
        assert_eq!(extract_cherry_pick_branch_sha("feature/login"), "");
        assert_eq!(extract_cherry_pick_branch_sha("cherry-pick-123"), "");

        // Chain C(3) -> B(2) -> A(1) flattens to root 1
        let mut chain = HashMap::new();
        chain.insert(3, 2);
        chain.insert(2, 1);
        assert_eq!(resolve_root_parent_number(3, &chain), 1);
        assert_eq!(resolve_root_parent_number(2, &chain), 1);

        // Cycle 1 -> 2 -> 1 returns 0
        let mut cycle = HashMap::new();
        cycle.insert(1, 2);
        cycle.insert(2, 1);
        assert_eq!(resolve_root_parent_number(1, &cycle), 0);
    }
}
