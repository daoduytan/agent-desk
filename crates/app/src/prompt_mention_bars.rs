//! Pure, GPU-free parsing and formatting state for composer mention preview bars:
//! - `SkillChipBar`: leading `/skill` or `$skill` token detection, conversion, and removal.
//! - `AgentMentionPreviewBar`: `@agent` (built-in coding agents) and `@subagent`
//!   single-routing or multi-agent chain detection outside code blocks and emails.

use agent_desk_core::extensions::{CustomSubagent, ExtensionModelMode};
use agent_desk_core::models::AgentType;
use agent_desk_core::skills::SkillInfo;

fn normalize_subagent_handle(raw: &str) -> String {
    raw.trim().trim_start_matches('@').to_ascii_lowercase()
}

use crate::attachment_state::{find_excluded_code_ranges, is_valid_preceding_boundary};

// ---------------------------------------------------------------------------
// SkillChipBar state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillPrefix {
    Slash,
    Dollar,
}

impl SkillPrefix {
    pub fn as_char(self) -> char {
        match self {
            Self::Slash => '/',
            Self::Dollar => '$',
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Slash => "/",
            Self::Dollar => "$",
        }
    }
}

/// Returns the native skill invocation prefix expected by the target coding agent:
/// Codex uses `$skill-name`, while other agents use `/skill-name`.
pub fn skill_prefix_for_agent(agent: &AgentType) -> SkillPrefix {
    if matches!(agent, AgentType::Codex) {
        SkillPrefix::Dollar
    } else {
        SkillPrefix::Slash
    }
}

pub fn format_skill_token(skill_name: &str, agent: &AgentType) -> String {
    let clean = skill_name.trim().trim_start_matches(['/', '$']).trim();
    format!("{}{clean}", skill_prefix_for_agent(agent).as_str())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveLeadingSkill {
    pub prefix: SkillPrefix,
    pub name: String,
    pub raw_token: String,
    pub source: Option<String>,
    pub description: Option<String>,
}

fn is_skill_name_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | ':' | '-')
}

/// Matches `^\s*([/$])([a-zA-Z][a-zA-Z0-9_:-]*)(\s+|$)` and returns
/// `(ws_start_len, prefix, name, end_with_ws, has_trailing_ws)`.
fn match_leading_skill_span(text: &str) -> Option<(usize, SkillPrefix, &str, usize, bool)> {
    let ws_len = text
        .char_indices()
        .find(|(_, ch)| !ch.is_whitespace())
        .map_or(text.len(), |(idx, _)| idx);
    let rest = &text[ws_len..];
    let mut chars = rest.char_indices();
    let (_, first) = chars.next()?;
    let prefix = match first {
        '/' => SkillPrefix::Slash,
        '$' => SkillPrefix::Dollar,
        _ => return None,
    };
    let name_start = first.len_utf8();
    let after_prefix = &rest[name_start..];
    let first_name_ch = after_prefix.chars().next()?;
    if !first_name_ch.is_ascii_alphabetic() {
        return None;
    }
    let name_len = after_prefix
        .char_indices()
        .find(|(_, ch)| !is_skill_name_char(*ch))
        .map_or(after_prefix.len(), |(idx, _)| idx);
    let name = &after_prefix[..name_len];
    let after_name_idx = ws_len.saturating_add(name_start).saturating_add(name_len);
    let after_name = &text[after_name_idx..];

    if after_name.is_empty() {
        return Some((ws_len, prefix, name, after_name_idx, false));
    }
    let trailing_ws_len = after_name
        .char_indices()
        .find(|(_, ch)| !ch.is_whitespace())
        .map_or(after_name.len(), |(idx, _)| idx);
    if trailing_ws_len == 0 {
        // Followed immediately by a non-whitespace char (e.g. `/Users/foo` or `/foo.rs`).
        return None;
    }
    Some((
        ws_len,
        prefix,
        name,
        after_name_idx.saturating_add(trailing_ws_len),
        true,
    ))
}

/// Detects an active leading skill command (`/skill` or `$skill`) in a composer draft.
/// Matches Go's `extractLeadingSkill`: requires either trailing whitespace or a known skill match.
pub fn extract_leading_skill(
    prompt: &str,
    available_skills: &[&SkillInfo],
) -> Option<ActiveLeadingSkill> {
    let (_ws_len, prefix, name, _end_with_ws, has_trailing_ws) = match_leading_skill_span(prompt)?;
    let matched = available_skills
        .iter()
        .copied()
        .find(|sk| sk.name.eq_ignore_ascii_case(name));
    if !has_trailing_ws && matched.is_none() {
        return None;
    }
    let canonical_name = matched.map_or_else(|| name.to_string(), |sk| sk.name.clone());
    let source = matched
        .map(|sk| sk.source.trim().to_string())
        .filter(|s| !s.is_empty());
    let description = matched
        .map(|sk| sk.description.trim().to_string())
        .filter(|s| !s.is_empty());
    Some(ActiveLeadingSkill {
        prefix,
        name: canonical_name,
        raw_token: format!("{}{name}", prefix.as_str()),
        source,
        description,
    })
}

/// Removes the leading skill token and its trailing whitespace from the prompt.
pub fn strip_leading_skill(prompt: &str) -> String {
    let Some((_ws_len, _prefix, _name, end_with_ws, _has_trailing_ws)) =
        match_leading_skill_span(prompt)
    else {
        return prompt.to_string();
    };
    prompt[end_with_ws..].to_string()
}

/// Converts the leading skill prefix (`/` <-> `$`) to match `agent`.
pub fn convert_leading_skill_for_agent(prompt: &str, agent: &AgentType) -> String {
    let Some((ws_len, prefix, _name, _end_with_ws, _has_trailing_ws)) =
        match_leading_skill_span(prompt)
    else {
        return prompt.to_string();
    };
    let expected = skill_prefix_for_agent(agent);
    if prefix == expected {
        return prompt.to_string();
    }
    let after_prefix = ws_len.saturating_add(prefix.as_char().len_utf8());
    format!(
        "{}{}{}",
        &prompt[..ws_len],
        expected.as_str(),
        &prompt[after_prefix..]
    )
}

// ---------------------------------------------------------------------------
// AgentMentionPreviewBar state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct BuiltinMentionSpec {
    pub(crate) agent_type: AgentType,
    pub(crate) handle: &'static str,
    pub(crate) aliases: &'static [&'static str],
}

pub(crate) const BUILTIN_MENTION_SPECS: &[BuiltinMentionSpec] = &[
    BuiltinMentionSpec {
        agent_type: AgentType::Antigravity,
        handle: "@agy",
        aliases: &["agy", "antigravity"],
    },
    BuiltinMentionSpec {
        agent_type: AgentType::OpenCode,
        handle: "@opencode",
        aliases: &["opencode", "oc"],
    },
    BuiltinMentionSpec {
        agent_type: AgentType::Codex,
        handle: "@codex",
        aliases: &["codex"],
    },
    BuiltinMentionSpec {
        agent_type: AgentType::Cline,
        handle: "@cline",
        aliases: &["cline"],
    },
    BuiltinMentionSpec {
        agent_type: AgentType::Cursor,
        handle: "@grok",
        aliases: &["grok-build", "cursor-cli", "grok", "cursor"],
    },
    BuiltinMentionSpec {
        agent_type: AgentType::Devin,
        handle: "@devin",
        aliases: &["devin-cli", "devin"],
    },
];

#[derive(Debug, Clone)]
struct MentionCandidate {
    alias_lower: String,
    agent_type: AgentType,
    handle: String,
    subagent: Option<CustomSubagent>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMentionSegment {
    pub agent_type: AgentType,
    pub handle: String,
    pub display_name: String,
    pub subagent_handle: Option<String>,
    pub subagent_name: Option<String>,
    pub read_only: bool,
    pub resolved_model: Option<String>,
    pub is_empty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedAgentMentionPrompt {
    None,
    Single {
        agent_type: AgentType,
        handle: String,
        display_name: String,
        subagent_handle: Option<String>,
        subagent_name: Option<String>,
        read_only: bool,
        resolved_model: Option<String>,
        error: Option<String>,
    },
    Multi {
        segments: Vec<AgentMentionSegment>,
        error: Option<String>,
    },
}

fn is_ident_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn is_trailing_mention_boundary(text: &str, end_byte: usize) -> bool {
    let Some(next) = text[end_byte..].chars().next() else {
        return true;
    };
    !is_ident_char(next)
}

fn is_in_excluded_ranges(idx: usize, ranges: &[std::ops::Range<usize>]) -> bool {
    ranges.iter().any(|r| r.contains(&idx))
}

fn build_mention_candidates(
    custom_subagents: &[&CustomSubagent],
    default_agent: &AgentType,
) -> Vec<MentionCandidate> {
    let mut out = Vec::new();
    let mut builtin_aliases = std::collections::HashSet::new();

    for spec in BUILTIN_MENTION_SPECS {
        for alias in spec.aliases {
            let lower = alias.to_ascii_lowercase();
            builtin_aliases.insert(lower.clone());
            out.push(MentionCandidate {
                alias_lower: lower,
                agent_type: spec.agent_type.clone(),
                handle: spec.handle.to_string(),
                subagent: None,
            });
        }
    }

    for sub in custom_subagents {
        let clean_handle = normalize_subagent_handle(&sub.handle);
        if clean_handle.is_empty() || builtin_aliases.contains(&clean_handle) {
            continue;
        }
        let target_agent = if sub.model_binding.mode == ExtensionModelMode::Pinned {
            sub.model_binding
                .pinned_agent
                .clone()
                .unwrap_or_else(|| default_agent.clone())
        } else {
            default_agent.clone()
        };
        out.push(MentionCandidate {
            alias_lower: clean_handle.clone(),
            agent_type: target_agent,
            handle: format!("@{clean_handle}"),
            subagent: Some((*sub).clone()),
        });
    }

    // Match longest alias first (e.g. `grok-build` before `grok`).
    out.sort_by_key(|b| std::cmp::Reverse(b.alias_lower.len()));
    out
}

fn resolve_subagent_model(sub: &CustomSubagent, current_agent: &AgentType) -> Option<String> {
    match sub.model_binding.mode {
        ExtensionModelMode::Inherit => None,
        ExtensionModelMode::PerAgent => sub
            .model_binding
            .models_by_agent
            .get(current_agent)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        ExtensionModelMode::Pinned => {
            Some(sub.model_binding.pinned_model.trim().to_string()).filter(|s| !s.is_empty())
        }
    }
}

fn has_instructions_outside(source: &str, spans: &[(usize, usize)]) -> bool {
    let mut cursor = 0usize;
    for &(start, end) in spans {
        if cursor < start && source[cursor..start].chars().any(|ch| ch.is_alphanumeric()) {
            return true;
        }
        cursor = end;
    }
    source[cursor..].chars().any(|ch| ch.is_alphanumeric())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMentionSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub agent_type: AgentType,
    pub handle: String,
    pub is_subagent: bool,
}

/// Finds all valid built-in `@agent` and custom `@subagent` mention byte spans
/// outside inline code, fenced code blocks, and emails.
pub fn parse_agent_mention_prompt_spans(
    prompt: &str,
    custom_subagents: &[&CustomSubagent],
    current_agent: &AgentType,
) -> Vec<AgentMentionSpan> {
    if prompt.is_empty() || !prompt.contains('@') {
        return Vec::new();
    }
    let excluded = find_excluded_code_ranges(prompt);
    let candidates = build_mention_candidates(custom_subagents, current_agent);
    let mut spans = Vec::new();
    let mut search_from = 0usize;

    while search_from < prompt.len() {
        let Some(rel_at) = prompt[search_from..].find('@') else {
            break;
        };
        let at_idx = search_from.saturating_add(rel_at);
        let after_at = at_idx.saturating_add(1);

        if !is_in_excluded_ranges(at_idx, &excluded) && is_valid_preceding_boundary(prompt, at_idx)
        {
            let tail_lower = prompt[after_at..].to_ascii_lowercase();
            let mut matched = None;
            for cand in &candidates {
                if tail_lower.starts_with(&cand.alias_lower) {
                    let end_byte = after_at.saturating_add(cand.alias_lower.len());
                    if end_byte <= prompt.len()
                        && prompt.is_char_boundary(end_byte)
                        && is_trailing_mention_boundary(prompt, end_byte)
                    {
                        matched = Some((end_byte, cand.clone()));
                        break;
                    }
                }
            }
            if let Some((end_byte, cand)) = matched {
                spans.push(AgentMentionSpan {
                    start_byte: at_idx,
                    end_byte,
                    agent_type: cand.agent_type,
                    handle: cand.handle,
                    is_subagent: cand.subagent.is_some(),
                });
                search_from = end_byte;
                continue;
            }
        }
        search_from = after_at;
    }
    spans
}

/// Parses a composer prompt for valid built-in `@agent` and custom `@subagent` mentions
/// outside fenced code blocks, inline backticks, and emails.
pub fn parse_agent_mention_prompt(
    prompt: &str,
    custom_subagents: &[&CustomSubagent],
    current_agent: &AgentType,
) -> ParsedAgentMentionPrompt {
    if prompt.trim().is_empty() || !prompt.contains('@') {
        return ParsedAgentMentionPrompt::None;
    }

    let excluded = find_excluded_code_ranges(prompt);
    let candidates = build_mention_candidates(custom_subagents, current_agent);
    let mut matches: Vec<(usize, usize, MentionCandidate)> = Vec::new();
    let mut search_from = 0usize;

    while search_from < prompt.len() {
        let Some(rel_at) = prompt[search_from..].find('@') else {
            break;
        };
        let at_idx = search_from.saturating_add(rel_at);
        let after_at = at_idx.saturating_add(1);

        if !is_in_excluded_ranges(at_idx, &excluded) && is_valid_preceding_boundary(prompt, at_idx)
        {
            let tail = &prompt[after_at..];
            let tail_lower = tail.to_ascii_lowercase();
            let mut matched = None;
            for cand in &candidates {
                if tail_lower.starts_with(&cand.alias_lower) {
                    // Ensure the byte slice in original `prompt` is a valid char boundary.
                    let alias_len = cand.alias_lower.len();
                    let end_byte = after_at.saturating_add(alias_len);
                    if end_byte <= prompt.len()
                        && prompt.is_char_boundary(end_byte)
                        && is_trailing_mention_boundary(prompt, end_byte)
                    {
                        matched = Some((end_byte, cand.clone()));
                        break;
                    }
                }
            }
            if let Some((end_byte, cand)) = matched {
                matches.push((at_idx, end_byte, cand));
                search_from = end_byte;
                continue;
            }
        }
        search_from = after_at;
    }

    if matches.is_empty() {
        return ParsedAgentMentionPrompt::None;
    }

    let spans: Vec<(usize, usize)> = matches.iter().map(|(s, e, _)| (*s, *e)).collect();
    let has_instructions = has_instructions_outside(prompt, &spans);

    if matches.len() == 1 {
        let (_, _, cand) = matches.remove(0);
        if let Some(sub) = cand.subagent {
            let clean_handle = normalize_subagent_handle(&sub.handle);
            let sub_name = if sub.name.trim().is_empty() {
                clean_handle.clone()
            } else {
                sub.name.trim().to_string()
            };
            let resolved_model = resolve_subagent_model(&sub, current_agent);
            let read_only = sub.permission_mode.eq_ignore_ascii_case("read_only");
            let error = (!has_instructions).then(|| format!("Enter instructions for {sub_name}"));
            return ParsedAgentMentionPrompt::Single {
                display_name: sub_name.clone(),
                agent_type: cand.agent_type,
                handle: cand.handle,
                subagent_handle: Some(clean_handle),
                subagent_name: Some(sub_name),
                read_only,
                resolved_model,
                error,
            };
        }

        let display_name = cand.agent_type.display_name().to_string();
        let error = (!has_instructions).then(|| format!("Enter instructions for {display_name}"));
        return ParsedAgentMentionPrompt::Single {
            agent_type: cand.agent_type,
            handle: cand.handle,
            display_name,
            subagent_handle: None,
            subagent_name: None,
            read_only: false,
            resolved_model: None,
            error,
        };
    }

    let mut segments = Vec::with_capacity(matches.len());
    for (idx, (_, end, cand)) in matches.iter().enumerate() {
        let next_start = matches
            .get(idx.saturating_add(1))
            .map_or(prompt.len(), |(s, _, _)| *s);
        let seg_text = &prompt[*end..next_start];
        let is_empty = !seg_text.chars().any(|ch| ch.is_alphanumeric());
        if let Some(sub) = &cand.subagent {
            let clean_handle = normalize_subagent_handle(&sub.handle);
            let sub_name = if sub.name.trim().is_empty() {
                clean_handle.clone()
            } else {
                sub.name.trim().to_string()
            };
            segments.push(AgentMentionSegment {
                agent_type: cand.agent_type.clone(),
                handle: cand.handle.clone(),
                display_name: sub_name.clone(),
                subagent_handle: Some(clean_handle),
                subagent_name: Some(sub_name),
                read_only: sub.permission_mode.eq_ignore_ascii_case("read_only"),
                resolved_model: resolve_subagent_model(sub, current_agent),
                is_empty,
            });
        } else {
            segments.push(AgentMentionSegment {
                agent_type: cand.agent_type.clone(),
                handle: cand.handle.clone(),
                display_name: cand.agent_type.display_name().to_string(),
                subagent_handle: None,
                subagent_name: None,
                read_only: false,
                resolved_model: None,
                is_empty,
            });
        }
    }

    let error =
        (!has_instructions).then(|| "Enter instructions for the mentioned agents".to_string());
    ParsedAgentMentionPrompt::Multi { segments, error }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::extensions::{ExtensionModelBinding, ExtensionScope};

    fn make_skill(name: &str, source: &str, desc: &str) -> SkillInfo {
        SkillInfo {
            name: name.to_string(),
            source: source.to_string(),
            description: desc.to_string(),
            path: String::new(),
            workspace_path: String::new(),
            model_binding: None,
        }
    }

    fn make_subagent(handle: &str, name: &str, read_only: bool) -> CustomSubagent {
        CustomSubagent {
            id: format!("sub-{handle}"),
            handle: handle.to_string(),
            name: name.to_string(),
            permission_mode: if read_only { "read_only" } else { "default" }.to_string(),
            scope: ExtensionScope::Global,
            model_binding: ExtensionModelBinding::default(),
            ..CustomSubagent::default()
        }
    }

    #[test]
    fn extract_convert_and_strip_leading_skill() {
        let brain = make_skill("brainstorming", "superpowers", "Design before coding");
        let skills = [(&brain)];

        // Exact known skill matches even without trailing space.
        let found = extract_leading_skill("/brainstorming", &skills).expect("known skill");
        assert_eq!(found.prefix, SkillPrefix::Slash);
        assert_eq!(found.name, "brainstorming");
        assert_eq!(found.raw_token, "/brainstorming");
        assert_eq!(found.source.as_deref(), Some("superpowers"));
        assert_eq!(found.description.as_deref(), Some("Design before coding"));

        // Unknown skill requires trailing whitespace.
        assert!(extract_leading_skill("/custom-cmd", &skills).is_none());
        let custom = extract_leading_skill("/custom-cmd hello", &skills).expect("spaced skill");
        assert_eq!(custom.name, "custom-cmd");
        assert_eq!(custom.source, None);

        // Paths are never treated as skills.
        assert!(extract_leading_skill("/Users/me/file.rs", &skills).is_none());

        // Codex expects `$` prefix; convert swaps `/` -> `$`.
        assert_eq!(
            convert_leading_skill_for_agent("/brainstorming plan this", &AgentType::Codex),
            "$brainstorming plan this"
        );
        assert_eq!(
            convert_leading_skill_for_agent("$brainstorming plan this", &AgentType::OpenCode),
            "/brainstorming plan this"
        );
        assert_eq!(strip_leading_skill("  /brainstorming  do it"), "do it");
    }

    #[test]
    fn parse_single_and_multi_agent_mentions_and_ignore_code_or_email() {
        let reviewer = make_subagent("reviewer", "Code Reviewer", true);
        let subs = [&reviewer];

        // Email and code blocks are ignored.
        assert_eq!(
            parse_agent_mention_prompt(
                "contact dev@opencode.ai please",
                &subs,
                &AgentType::Antigravity
            ),
            ParsedAgentMentionPrompt::None
        );
        assert_eq!(
            parse_agent_mention_prompt("check `@codex` here", &subs, &AgentType::Antigravity),
            ParsedAgentMentionPrompt::None
        );
        assert_eq!(
            parse_agent_mention_prompt("```\n@codex run\n```", &subs, &AgentType::Antigravity),
            ParsedAgentMentionPrompt::None
        );

        // Single built-in coding agent without instructions shows error.
        let empty = parse_agent_mention_prompt("@codex", &subs, &AgentType::Antigravity);
        match empty {
            ParsedAgentMentionPrompt::Single {
                agent_type,
                handle,
                error,
                ..
            } => {
                assert_eq!(agent_type, AgentType::Codex);
                assert_eq!(handle, "@codex");
                assert_eq!(error.as_deref(), Some("Enter instructions for Codex"));
            }
            other => panic!("expected Single, got {other:?}"),
        }

        // Single custom subagent with instructions.
        let single_sub =
            parse_agent_mention_prompt("@reviewer kiểm tra diff", &subs, &AgentType::OpenCode);
        match single_sub {
            ParsedAgentMentionPrompt::Single {
                agent_type,
                subagent_handle,
                subagent_name,
                read_only,
                error,
                ..
            } => {
                assert_eq!(agent_type, AgentType::OpenCode);
                assert_eq!(subagent_handle.as_deref(), Some("reviewer"));
                assert_eq!(subagent_name.as_deref(), Some("Code Reviewer"));
                assert!(read_only);
                assert_eq!(error, None);
            }
            other => panic!("expected Single subagent, got {other:?}"),
        }

        // Multi-agent chain combining built-in and custom subagent.
        let multi = parse_agent_mention_prompt(
            "@codex viết code rồi @reviewer review lại",
            &subs,
            &AgentType::Antigravity,
        );
        match multi {
            ParsedAgentMentionPrompt::Multi {
                segments, error, ..
            } => {
                assert_eq!(error, None);
                assert_eq!(segments.len(), 2);
                assert_eq!(segments[0].agent_type, AgentType::Codex);
                assert_eq!(segments[0].handle, "@codex");
                assert!(!segments[0].is_empty);
                assert_eq!(segments[1].subagent_handle.as_deref(), Some("reviewer"));
                assert!(segments[1].read_only);
            }
            other => panic!("expected Multi, got {other:?}"),
        }
    }
}
