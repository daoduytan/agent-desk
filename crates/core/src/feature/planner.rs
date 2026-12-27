use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::models::{MAX_FEATURE_TITLE_CHARS, MAX_TASK_TITLE_CHARS};
use crate::models::AgentType;
use crate::workflow::WorkflowTemplate;

/// Maximum number of tasks retained from a single AI planning response.
pub const MAX_PLANNED_TASKS: usize = 30;

/// Remaining quota fraction at or below which an agent is treated as exhausted for task allocation.
pub const QUOTA_EXHAUSTED_THRESHOLD: f64 = 0.01;

/// Live availability and remaining quota information for a single enabled coding agent.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentAvailability {
    pub agent_type: AgentType,
    /// Lowest remaining quota fraction (`0.0..=1.0`) across quota buckets, or `None` when
    /// quota data is unavailable/unsupported for this agent.
    pub remaining_fraction: Option<f64>,
    /// True when the agent should not receive new primary task assignments.
    pub exhausted: bool,
}

impl AgentAvailability {
    /// Builds an availability entry treating an agent with unknown quota as usable.
    pub fn from_quota(agent_type: AgentType, remaining_fraction: Option<f64>) -> Self {
        let clamped = remaining_fraction.map(|f| f.clamp(0.0, 1.0));
        let exhausted = clamped.is_some_and(|f| f <= QUOTA_EXHAUSTED_THRESHOLD);
        Self {
            agent_type,
            remaining_fraction: clamped,
            exhausted,
        }
    }
}

/// Allocates `(primary_agent, fallback_agents)` for planned tasks based on enabled agents and
/// live quota availability.
///
/// - Exhausted agents are skipped whenever at least one healthy agent exists.
/// - Healthy AI-suggested agents are kept; blank or exhausted/disabled suggestions are assigned
///   round-robin across healthy agents (sorted highest remaining quota first, unknown = neutral).
/// - Each task's `fallback_agents` is populated with the remaining healthy agents (AI fallbacks
///   first, deduplicated, excluding the primary agent).
pub fn allocate_agents_for_tasks(
    tasks: &[PlannedTaskDraft],
    availability: &[AgentAvailability],
) -> Vec<(Option<AgentType>, Vec<AgentType>)> {
    let mut healthy: Vec<&AgentAvailability> = availability
        .iter()
        .filter(|entry| !entry.exhausted)
        .collect();

    // Deduplicate while preserving highest known remaining quota first.
    healthy.sort_by(|a, b| {
        let sa = a.remaining_fraction.unwrap_or(0.5);
        let sb = b.remaining_fraction.unwrap_or(0.5);
        sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut healthy_agents: Vec<AgentType> = Vec::new();
    for entry in healthy {
        if !healthy_agents.contains(&entry.agent_type) {
            healthy_agents.push(entry.agent_type.clone());
        }
    }

    if healthy_agents.is_empty() {
        return tasks
            .iter()
            .map(|task| (task.suggested_agent.clone(), task.fallback_agents.clone()))
            .collect();
    }

    let mut rr_cursor = 0usize;
    tasks
        .iter()
        .map(|task| {
            let primary = if let Some(ref suggested) = task.suggested_agent
                && healthy_agents.contains(suggested)
            {
                suggested.clone()
            } else {
                let picked = healthy_agents[rr_cursor % healthy_agents.len()].clone();
                rr_cursor = rr_cursor.saturating_add(1);
                picked
            };

            let mut fallbacks: Vec<AgentType> = Vec::new();
            for candidate in &task.fallback_agents {
                if candidate != &primary
                    && healthy_agents.contains(candidate)
                    && !fallbacks.contains(candidate)
                {
                    fallbacks.push(candidate.clone());
                }
            }
            for candidate in &healthy_agents {
                if candidate != &primary && !fallbacks.contains(candidate) {
                    fallbacks.push(candidate.clone());
                }
            }
            (Some(primary), fallbacks)
        })
        .collect()
}

/// Normalized feature draft parsed from a planning agent's output.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlannedFeatureDraft {
    pub title: Option<String>,
    pub tasks: Vec<PlannedTaskDraft>,
}

/// Normalized task draft parsed from a planning agent's output.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlannedTaskDraft {
    pub key: String,
    pub title: String,
    pub description: String,
    pub acceptance_criteria: Vec<String>,
    pub depends_on_keys: Vec<String>,
    pub suggested_agent: Option<AgentType>,
    pub fallback_agents: Vec<AgentType>,
}

/// Builds a read-only codebase analysis prompt instructing the agent to break down
/// `requirement` into ordered tasks and end with a single fenced JSON block.
pub fn build_planning_prompt(requirement: &str, existing_title: &str, note: &str) -> String {
    build_planning_prompt_with_context(requirement, existing_title, note, &[], None)
}

/// Builds a read-only codebase analysis prompt enriched with available agent choices
/// and an optional workflow template hint so the planner can emit a DAG with agent hints.
pub fn build_planning_prompt_with_context(
    requirement: &str,
    existing_title: &str,
    note: &str,
    available_agents: &[AgentType],
    template_hint: Option<&WorkflowTemplate>,
) -> String {
    let req = requirement.trim();
    let title = existing_title.trim();
    let note = note.trim();

    let mut prompt = String::from(
        "Analyze this workspace and produce an implementation task DAG plan for the feature below.\n\n\
         CRITICAL RULES:\n\
         - Read-only inspection ONLY: do NOT modify, create, or delete any files, and do NOT run commands that alter repository state.\n\
         - Inspect relevant codebase files first so each task references concrete modules, files, and symbols.\n\
         - Split the requirement into small, reasonably independent, dependency-ordered tasks (typically 1-20 tasks, maximum ",
    );
    prompt.push_str(&MAX_PLANNED_TASKS.to_string());
    prompt.push_str(
        ").\n\
         - Give each task a unique short slug `key`, specify prerequisite keys in `dependsOn` (acyclic DAG; leave empty `[]` for parallel root tasks), and optionally suggest `agentType` and `fallbackAgents`.\n\
         - End your response with EXACTLY ONE fenced JSON block (```json ... ```) matching this schema:\n\
         ```json\n\
         {\n\
           \"title\": \"Short concise feature title\",\n\
           \"tasks\": [\n\
             {\n\
               \"key\": \"short-unique-task-key\",\n\
               \"title\": \"Specific task title\",\n\
               \"description\": \"Scope, relevant files, and technical implementation details\",\n\
               \"acceptanceCriteria\": [\n\
                 \"Verifiable criterion 1\",\n\
                 \"Verifiable criterion 2\"\n\
               ],\n\
               \"dependsOn\": [],\n\
               \"agentType\": \"codex\",\n\
               \"fallbackAgents\": [\"opencode\"]\n\
             }\n\
           ]\n\
         }\n\
         ```\n",
    );

    if !available_agents.is_empty() {
        let mut seen_agents = HashSet::new();
        let mut agent_lines = Vec::new();
        for agent in available_agents {
            let id = agent.as_str().trim();
            if id.is_empty() || !seen_agents.insert(id.to_ascii_lowercase()) {
                continue;
            }
            let display = agent.display_name().trim();
            if display.eq_ignore_ascii_case(id) || display.is_empty() {
                agent_lines.push(format!("- {id}"));
            } else {
                agent_lines.push(format!("- {id} ({display})"));
            }
        }
        if !agent_lines.is_empty() {
            prompt.push_str(
                "\nAvailable Agents (use these identifiers for \"agentType\" and \"fallbackAgents\"):\n",
            );
            for line in agent_lines {
                prompt.push_str(&line);
                prompt.push('\n');
            }
        }
    }

    if let Some(template) = template_hint {
        prompt.push_str("\nWorkflow Template Hint (use as structural guidance when applicable):\n");
        let tpl_name = template.name.trim();
        if !tpl_name.is_empty() {
            prompt.push_str("- Template Name: ");
            prompt.push_str(tpl_name);
            prompt.push('\n');
        }
        let tpl_desc = template.description.trim();
        if !tpl_desc.is_empty() {
            prompt.push_str("- Description: ");
            prompt.push_str(tpl_desc);
            prompt.push('\n');
        }
        if let Some(default_agent) = &template.default_agent {
            prompt.push_str("- Default Agent: ");
            prompt.push_str(default_agent.as_str());
            prompt.push('\n');
        }
        if !template.steps.is_empty() {
            prompt.push_str("- Reference Steps:\n");
            for step in &template.steps {
                let step_id = step.id.trim();
                let step_title = step.title.trim();
                prompt.push_str("  - ");
                if !step_id.is_empty() {
                    prompt.push_str(step_id);
                } else {
                    prompt.push_str("step");
                }
                if !step_title.is_empty() {
                    prompt.push_str(": ");
                    prompt.push_str(step_title);
                }
                if let Some(agent) = &step.agent_type {
                    prompt.push_str(" [agent: ");
                    prompt.push_str(agent.as_str());
                    prompt.push(']');
                }
                let deps: Vec<&str> = step
                    .depends_on
                    .iter()
                    .map(|d| d.trim())
                    .filter(|d| !d.is_empty())
                    .collect();
                if !deps.is_empty() {
                    prompt.push_str(" (dependsOn: ");
                    prompt.push_str(&deps.join(", "));
                    prompt.push(')');
                }
                prompt.push('\n');
            }
        }
    }

    if !title.is_empty() {
        prompt.push_str("\nCurrent Title:\n");
        prompt.push_str(title);
        prompt.push('\n');
    }

    prompt.push_str("\nFeature Requirement:\n");
    prompt.push_str(req);
    prompt.push('\n');

    if !note.is_empty() {
        prompt.push_str("\nReviewer Note:\n");
        prompt.push_str(note);
        prompt.push('\n');
    }

    prompt
}

/// Builds a read-only brainstorming kickoff prompt following the interactive
/// `/brainstorming` rhythm (one clarifying question per turn, no task JSON yet).
pub fn build_brainstorm_kickoff_prompt(requirement: &str, existing_title: &str) -> String {
    let req = requirement.trim();
    let title = existing_title.trim();

    let mut prompt = String::from(
        "You are helping the user brainstorm and design a new feature before any tasks are created.\n\n\
         CRITICAL RULES:\n\
         - Read-only inspection ONLY: do NOT modify, create, or delete any files, and do NOT run commands that alter repository state.\n\
         - First inspect relevant codebase files so your observations and questions are grounded in the real project.\n\
         - Reflect back what you understand and what you found in the codebase briefly.\n\
         - Ask EXACTLY ONE concise clarifying question per turn in the user's language to settle the most important open point (intent, scope, constraints, UX flow, edge cases).\n\
         - do NOT output a task JSON block or jump straight to creating tasks during this phase.\n\
         - Once you understand enough, present 2-3 concrete approaches with trade-offs and a recommendation, then wait for the user's choice before summarizing a concise spec.\n",
    );

    if !title.is_empty() {
        prompt.push_str("\nCurrent Title:\n");
        prompt.push_str(title);
        prompt.push('\n');
    }

    prompt.push_str("\nFeature Requirement:\n");
    prompt.push_str(req);
    prompt.push('\n');

    prompt
}

/// Builds a read-only prompt asking the agent to summarize the brainstorming
/// conversation into a concise Markdown specification.
pub fn build_spec_draft_prompt(requirement: &str, existing_title: &str, note: &str) -> String {
    let req = requirement.trim();
    let title = existing_title.trim();
    let note = note.trim();

    let mut prompt = String::from(
        "Summarize everything agreed in this brainstorming conversation into a short, concrete design specification in Markdown.\n\n\
         CRITICAL RULES:\n\
         - Read-only inspection ONLY: do NOT modify, create, or delete any files, and do NOT run commands that alter repository state.\n\
         - Output ONLY the concise Markdown spec (no conversational preamble or epilogue).\n\
         - Include these sections:\n\
           1. Goal & Why\n\
           2. Scope (In Scope / Out of Scope)\n\
           3. Chosen Approach & Why\n\
           4. Design & Key Decisions\n\
           5. Open Questions (if any)\n",
    );

    if !title.is_empty() {
        prompt.push_str("\nFeature Title:\n");
        prompt.push_str(title);
        prompt.push('\n');
    }

    if !req.is_empty() {
        prompt.push_str("\nOriginal Requirement:\n");
        prompt.push_str(req);
        prompt.push('\n');
    }

    if !note.is_empty() {
        prompt.push_str("\nReviewer Note:\n");
        prompt.push_str(note);
        prompt.push('\n');
    }

    prompt
}

/// Extracts and normalizes a drafted Markdown specification from raw agent output.
///
/// If the entire trimmed output is wrapped in a single outer `markdown`/`md` fenced block,
/// that single wrapper fence is stripped. Multiple fenced blocks are kept verbatim.
pub fn extract_spec_markdown(raw_output: &str) -> Result<String, String> {
    let trimmed = raw_output.trim();
    if trimmed.is_empty() {
        return Err("Drafted spec output is empty".to_string());
    }

    if let Some(unwrapped) = unwrap_single_outer_markdown_fence(trimmed) {
        let cleaned = unwrapped.trim();
        if cleaned.is_empty() {
            return Err("Drafted spec output is empty".to_string());
        }
        return Ok(cleaned.to_string());
    }

    Ok(trimmed.to_string())
}

fn unwrap_single_outer_markdown_fence(input: &str) -> Option<&str> {
    let mut lines = input.lines();
    let first_line = lines.next()?.trim();
    let open_ticks = first_line.bytes().take_while(|&b| b == b'`').count();
    if open_ticks < 3 {
        return None;
    }
    let tag = first_line[open_ticks..].trim().to_ascii_lowercase();
    if !matches!(tag.as_str(), "markdown" | "md") {
        return None;
    }

    let first_end = input.find('\n')?;
    let rest = &input[first_end + 1..];

    let last_newline = rest.rfind('\n')?;
    let last_line = rest[last_newline + 1..].trim();
    let close_ticks = last_line.bytes().take_while(|&b| b == b'`').count();
    if close_ticks < open_ticks || !last_line[close_ticks..].trim().is_empty() {
        return None;
    }

    let inner = &rest[..last_newline];
    // Reject if an earlier closing fence terminates the opening block before the final line.
    for line in inner.lines() {
        let t = line.trim();
        let ticks = t.bytes().take_while(|&b| b == b'`').count();
        if ticks >= open_ticks && t[ticks..].trim().is_empty() {
            return None;
        }
    }

    Some(inner)
}

/// Builds a planning prompt that embeds an approved Markdown specification when present.
pub fn build_planning_prompt_from_spec(
    requirement: &str,
    existing_title: &str,
    spec_markdown: &str,
    note: &str,
) -> String {
    build_planning_prompt_from_spec_with_context(
        requirement,
        existing_title,
        spec_markdown,
        note,
        &[],
        None,
    )
}

/// Builds a planning prompt from an approved Markdown specification while providing enabled
/// coding agents and an optional workflow template hint for DAG task distribution.
pub fn build_planning_prompt_from_spec_with_context(
    requirement: &str,
    existing_title: &str,
    spec_markdown: &str,
    note: &str,
    available_agents: &[AgentType],
    template_hint: Option<&WorkflowTemplate>,
) -> String {
    let spec = spec_markdown.trim();
    if spec.is_empty() {
        return build_planning_prompt_with_context(
            requirement,
            existing_title,
            note,
            available_agents,
            template_hint,
        );
    }

    let mut prompt = build_planning_prompt_with_context(
        requirement,
        existing_title,
        note,
        available_agents,
        template_hint,
    );
    prompt.push_str("\nApproved Design Spec (follow this closely when splitting tasks):\n");
    prompt.push_str(spec);
    prompt.push('\n');
    prompt
}

/// Resiliently extracts and normalizes planned tasks (including DAG dependencies and agent hints)
/// from an agent's raw planning response.
pub fn parse_planning_response(raw_output: &str) -> Result<PlannedFeatureDraft, String> {
    parse_planned_tasks(raw_output)
}

/// Resiliently extracts and normalizes planned tasks from an agent's raw response.
pub fn parse_planned_tasks(raw_output: &str) -> Result<PlannedFeatureDraft, String> {
    let trimmed = raw_output.trim();
    if trimmed.is_empty() {
        return Err("Planning output is empty".to_string());
    }

    let fenced = extract_fenced_blocks(trimmed);

    for want_json_tag in [true, false] {
        if let Some(draft) = fenced
            .iter()
            .rev()
            .filter(|b| b.is_json_tag == want_json_tag)
            .find_map(|b| parse_json_candidate(&b.body))
        {
            return Ok(draft);
        }
    }

    if let Some(draft) = extract_last_raw_json_draft(trimmed) {
        return Ok(draft);
    }

    Err("No valid planned tasks JSON found in planning output".to_string())
}

struct FencedBlock {
    is_json_tag: bool,
    body: String,
}

fn extract_fenced_blocks(input: &str) -> Vec<FencedBlock> {
    let mut blocks = Vec::new();
    let mut open_ticks: Option<usize> = None;
    let mut is_json_tag = false;
    let mut body_lines: Vec<&str> = Vec::new();

    for line in input.lines() {
        let trimmed = line.trim();
        let tick_count = trimmed.bytes().take_while(|&b| b == b'`').count();

        if let Some(required_ticks) = open_ticks {
            if tick_count >= required_ticks && trimmed[tick_count..].trim().is_empty() {
                blocks.push(FencedBlock {
                    is_json_tag,
                    body: body_lines.join("\n"),
                });
                open_ticks = None;
                is_json_tag = false;
                body_lines.clear();
            } else {
                body_lines.push(line);
            }
            continue;
        }

        if tick_count >= 3 {
            let info = trimmed[tick_count..].trim();
            if !info.contains('`') {
                let tag = info.split_whitespace().next().unwrap_or("");
                open_ticks = Some(tick_count);
                is_json_tag = matches!(tag.to_ascii_lowercase().as_str(), "json" | "jsonc");
                body_lines.clear();
            }
        }
    }

    if open_ticks.is_some() && !body_lines.is_empty() {
        blocks.push(FencedBlock {
            is_json_tag,
            body: body_lines.join("\n"),
        });
    }

    blocks
}

fn extract_last_raw_json_draft(input: &str) -> Option<PlannedFeatureDraft> {
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    let mut last_valid: Option<PlannedFeatureDraft> = None;

    while pos < bytes.len() {
        let ch = bytes[pos];
        if (ch == b'{' || ch == b'[')
            && looks_like_json_candidate_start(bytes, pos)
            && let Some(len) = find_balanced_json_end(&input[pos..])
        {
            let end = pos.saturating_add(len);
            if let Some(draft) = parse_json_candidate(&input[pos..end]) {
                last_valid = Some(draft);
                pos = end;
                continue;
            }
        }
        pos = pos.saturating_add(1);
    }

    last_valid
}

fn looks_like_json_candidate_start(bytes: &[u8], start: usize) -> bool {
    let open = bytes[start];
    let mut idx = start.saturating_add(1);
    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx = idx.saturating_add(1);
    }
    let Some(&next) = bytes.get(idx) else {
        return false;
    };

    match open {
        b'{' => next == b'"',
        b'[' => {
            matches!(
                next,
                b'{' | b'[' | b'"' | b't' | b'f' | b'n' | b'-' | b'0'..=b'9'
            )
        }
        _ => false,
    }
}

fn find_balanced_json_end(input: &str) -> Option<usize> {
    let mut stack: Vec<u8> = Vec::new();
    let mut in_string = false;
    let mut escaped = false;

    for (idx, byte) in input.bytes().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
                continue;
            }
            match byte {
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }

        match byte {
            b'"' => in_string = true,
            b'{' => stack.push(b'}'),
            b'[' => stack.push(b']'),
            b'}' | b']' => {
                let expected = stack.pop()?;
                if byte != expected {
                    return None;
                }
                if stack.is_empty() {
                    return Some(idx.saturating_add(1));
                }
            }
            _ => {}
        }
    }

    None
}

fn parse_json_candidate(raw: &str) -> Option<PlannedFeatureDraft> {
    let value: Value = serde_json::from_str(raw.trim()).ok()?;
    match &value {
        Value::Object(map) => {
            let title = map
                .get("title")
                .and_then(Value::as_str)
                .map(|s| normalize_title(s, MAX_FEATURE_TITLE_CHARS))
                .filter(|s| !s.is_empty());
            let items = map.get("tasks").and_then(Value::as_array)?;
            let tasks = parse_task_items(items);
            if tasks.is_empty() {
                None
            } else {
                Some(PlannedFeatureDraft { title, tasks })
            }
        }
        Value::Array(items) => {
            let tasks = parse_task_items(items);
            if tasks.is_empty() {
                None
            } else {
                Some(PlannedFeatureDraft { title: None, tasks })
            }
        }
        _ => None,
    }
}

fn parse_task_items(items: &[Value]) -> Vec<PlannedTaskDraft> {
    let mut raw_keys: Vec<Option<String>> = Vec::new();
    let mut tasks = Vec::new();

    for item in items {
        if tasks.len() >= MAX_PLANNED_TASKS {
            break;
        }
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(raw_title) = obj.get("title").and_then(Value::as_str) else {
            continue;
        };
        let title = normalize_title(raw_title, MAX_TASK_TITLE_CHARS);
        if title.is_empty() {
            continue;
        }
        let raw_key = obj
            .get("key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let description = obj
            .get("description")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let acceptance_criteria = parse_string_list(
            obj.get("acceptanceCriteria")
                .or_else(|| obj.get("acceptance_criteria")),
        );
        let depends_on_keys =
            parse_string_list(obj.get("dependsOn").or_else(|| obj.get("depends_on")));
        let suggested_agent = obj
            .get("agentType")
            .or_else(|| obj.get("agent_type"))
            .and_then(Value::as_str)
            .and_then(AgentType::from_non_empty_str);
        let fallback_agents = parse_agent_list(
            obj.get("fallbackAgents")
                .or_else(|| obj.get("fallback_agents")),
        );

        raw_keys.push(raw_key);
        tasks.push(PlannedTaskDraft {
            key: String::new(),
            title,
            description,
            acceptance_criteria,
            depends_on_keys,
            suggested_agent,
            fallback_agents,
        });
    }

    let mut used_keys = HashSet::with_capacity(tasks.len());
    for (idx, maybe_key) in raw_keys.iter().enumerate() {
        if let Some(base) = maybe_key {
            tasks[idx].key = allocate_unique_key(base, &mut used_keys);
        }
    }
    for (idx, maybe_key) in raw_keys.iter().enumerate() {
        if maybe_key.is_none() {
            let base = format!("task-{}", idx.saturating_add(1));
            tasks[idx].key = allocate_unique_key(&base, &mut used_keys);
        }
    }

    sanitize_task_dag(&mut tasks);
    tasks
}

fn allocate_unique_key(base: &str, used_keys: &mut HashSet<String>) -> String {
    if used_keys.insert(base.to_string()) {
        return base.to_string();
    }
    let mut suffix: usize = 2;
    loop {
        let candidate = format!("{base}-{suffix}");
        if used_keys.insert(candidate.clone()) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

fn sanitize_task_dag(tasks: &mut [PlannedTaskDraft]) {
    let key_to_idx: HashMap<String, usize> = tasks
        .iter()
        .enumerate()
        .map(|(idx, task)| (task.key.clone(), idx))
        .collect();
    let mut accepted_deps: Vec<Vec<usize>> = vec![Vec::new(); tasks.len()];

    for task_idx in 0..tasks.len() {
        let raw_deps = std::mem::take(&mut tasks[task_idx].depends_on_keys);
        let mut clean_deps = Vec::with_capacity(raw_deps.len());
        let mut seen_for_task = HashSet::new();

        for dep_key in raw_deps {
            let Some(&dep_idx) = key_to_idx.get(&dep_key) else {
                continue;
            };
            if dep_idx == task_idx || !seen_for_task.insert(dep_idx) {
                continue;
            }
            if reaches_via_deps(&accepted_deps, dep_idx, task_idx) {
                continue;
            }
            accepted_deps[task_idx].push(dep_idx);
            clean_deps.push(dep_key);
        }

        tasks[task_idx].depends_on_keys = clean_deps;
    }
}

fn reaches_via_deps(accepted_deps: &[Vec<usize>], start: usize, target: usize) -> bool {
    let mut visited = vec![false; accepted_deps.len()];
    let mut stack = vec![start];
    if let Some(slot) = visited.get_mut(start) {
        *slot = true;
    }

    while let Some(node) = stack.pop() {
        if node == target {
            return true;
        }
        if let Some(parents) = accepted_deps.get(node) {
            for &parent in parents {
                if let Some(slot) = visited.get_mut(parent)
                    && !*slot
                {
                    *slot = true;
                    stack.push(parent);
                }
            }
        }
    }

    false
}

fn parse_string_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect(),
        Some(Value::String(single)) => {
            let trimmed = single.trim();
            if trimmed.is_empty() {
                Vec::new()
            } else {
                vec![trimmed.to_string()]
            }
        }
        _ => Vec::new(),
    }
}

fn parse_agent_list(value: Option<&Value>) -> Vec<AgentType> {
    let mut agents = Vec::new();
    let mut seen = HashSet::new();

    for raw in parse_string_list(value) {
        if let Some(agent) = AgentType::from_non_empty_str(&raw) {
            let dedupe_key = agent.as_str().to_ascii_lowercase();
            if seen.insert(dedupe_key) {
                agents.push(agent);
            }
        }
    }

    agents
}

fn normalize_title(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, max_chars)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    match text.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => text[..byte_idx].trim_end().to_string(),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planning_prompt_forbids_edits_and_includes_note() {
        let prompt = build_planning_prompt(
            "Add OAuth login with PKCE",
            "Auth Flow",
            "Split backend and frontend into separate tasks",
        );

        let lower = prompt.to_ascii_lowercase();
        assert!(
            lower.contains("do not modify") || lower.contains("read-only"),
            "prompt must explicitly forbid edits: {prompt}"
        );
        assert!(prompt.contains("Add OAuth login with PKCE"));
        assert!(prompt.contains("Auth Flow"));
        assert!(prompt.contains("Split backend and frontend into separate tasks"));
        assert!(prompt.contains("```json"));
        assert!(prompt.contains("\"acceptanceCriteria\""));
        assert!(prompt.contains("\"tasks\""));
    }

    #[test]
    fn planning_prompt_omits_blank_note_and_existing_title() {
        let prompt = build_planning_prompt("Build export", "   ", "  \n ");
        assert!(prompt.contains("Build export"));
        assert!(!prompt.contains("Reviewer Note"));
        assert!(!prompt.contains("Current Title"));
    }

    #[test]
    fn parse_prefers_last_json_fence_over_earlier_example() {
        let raw = r#"
Here is an example format I considered:
```json
{
  "title": "Example Only",
  "tasks": [
    { "title": "Wrong example task", "description": "Ignore me" }
  ]
}
```

After inspecting the repo, here is the real plan:
```json
{
  "title": "Feature Task Flow",
  "tasks": [
    {
      "title": "  Add   core models  ",
      "description": "  Create feature models in core  ",
      "acceptanceCriteria": ["  Feature compiles ", "", "Progress tests pass"]
    },
    {
      "title": "Add planner",
      "description": "Implement prompt and parser",
      "acceptance_criteria": ["Parser handles fences"]
    }
  ]
}
```
"#;

        let draft = parse_planned_tasks(raw).expect("should parse last json fence");
        assert_eq!(draft.title.as_deref(), Some("Feature Task Flow"));
        assert_eq!(draft.tasks.len(), 2);
        assert_eq!(draft.tasks[0].title, "Add core models");
        assert_eq!(draft.tasks[0].description, "Create feature models in core");
        assert_eq!(
            draft.tasks[0].acceptance_criteria,
            vec!["Feature compiles", "Progress tests pass"]
        );
        assert_eq!(draft.tasks[1].title, "Add planner");
        assert_eq!(
            draft.tasks[1].acceptance_criteria,
            vec!["Parser handles fences"]
        );
    }

    #[test]
    fn parse_accepts_bare_array_and_plain_fence() {
        let raw = r#"
Analysis complete.

```
[
  {
    "title": "First task",
    "description": "Details here",
    "acceptanceCriteria": ["Test passes"]
  },
  {
    "title": "Second task"
  }
]
```
"#;

        let draft = parse_planned_tasks(raw).expect("should parse bare array in plain fence");
        assert_eq!(draft.title, None);
        assert_eq!(draft.tasks.len(), 2);
        assert_eq!(draft.tasks[0].title, "First task");
        assert_eq!(draft.tasks[0].description, "Details here");
        assert_eq!(draft.tasks[0].acceptance_criteria, vec!["Test passes"]);
        assert_eq!(draft.tasks[1].title, "Second task");
        assert_eq!(draft.tasks[1].description, "");
        assert!(draft.tasks[1].acceptance_criteria.is_empty());
    }

    #[test]
    fn parse_skips_items_without_title_and_caps_at_30() {
        let mut items = Vec::new();
        items.push(r#"{ "description": "Missing title" }"#.to_string());
        items.push(r#"{ "title": "   \n\t  ", "description": "Blank title" }"#.to_string());
        for idx in 1..=35 {
            items.push(format!(
                r#"{{ "title": "  Task {idx}  ", "description": "Desc {idx}" }}"#
            ));
        }
        let raw = format!(
            "```json\n{{ \"title\": \"  Big   Plan \", \"tasks\": [{}] }}\n```",
            items.join(",")
        );

        let draft = parse_planned_tasks(&raw).expect("should parse valid tasks and cap at 30");
        assert_eq!(draft.title.as_deref(), Some("Big Plan"));
        assert_eq!(draft.tasks.len(), MAX_PLANNED_TASKS);
        assert_eq!(draft.tasks[0].title, "Task 1");
        assert_eq!(draft.tasks[29].title, "Task 30");
    }

    #[test]
    fn parse_falls_back_to_trailing_raw_json_object() {
        let raw = r#"
Let me explain the architecture first.
Note that an earlier example {"title": "Old", "tasks": [{"title": "Old task"}]} shouldn't win.

Final output without markdown fences:
{"title": "Trailing Plan", "tasks": [{"title": "Wire API", "description": "Add endpoints", "acceptanceCriteria": ["200 OK"]}]}
Hope that helps!
"#;

        let draft = parse_planned_tasks(raw).expect("should extract trailing raw JSON object");
        assert_eq!(draft.title.as_deref(), Some("Trailing Plan"));
        assert_eq!(draft.tasks.len(), 1);
        assert_eq!(draft.tasks[0].title, "Wire API");
        assert_eq!(draft.tasks[0].description, "Add endpoints");
        assert_eq!(draft.tasks[0].acceptance_criteria, vec!["200 OK"]);
    }

    #[test]
    fn parse_handles_json_strings_with_braces_brackets_and_escaped_quotes() {
        let raw = r#"
Prose with unmatched { and "unclosed quote before JSON.
Here is raw JSON:
{"title": "Resilient {Scanner} [Test]", "tasks": [{"title": "Handle \"quoted\" code", "description": "Update fn foo() { let a = arr[0]; println!(\"ok {}\", a); }", "acceptanceCriteria": ["Handles \\\"escapes\\\" and {braces}"]}]}
Trailing prose with } and ].
"#;

        let draft =
            parse_planned_tasks(raw).expect("balanced scanner should ignore brackets in strings");
        assert_eq!(draft.title.as_deref(), Some("Resilient {Scanner} [Test]"));
        assert_eq!(draft.tasks.len(), 1);
        assert_eq!(draft.tasks[0].title, "Handle \"quoted\" code");
        assert_eq!(
            draft.tasks[0].description,
            "Update fn foo() { let a = arr[0]; println!(\"ok {}\", a); }"
        );
        assert_eq!(
            draft.tasks[0].acceptance_criteria,
            vec!["Handles \\\"escapes\\\" and {braces}"]
        );
    }

    #[test]
    fn parse_truncates_titles_on_unicode_char_boundaries() {
        let long_feature_title = "Đ".repeat(MAX_FEATURE_TITLE_CHARS + 25);
        let long_task_title = "🚀".repeat(MAX_TASK_TITLE_CHARS + 10);
        let raw = format!(
            "```json\n{{\"title\": \"{long_feature_title}\", \"tasks\": [{{\"title\": \"{long_task_title}\"}}]}}\n```"
        );

        let draft = parse_planned_tasks(&raw).expect("should truncate long titles cleanly");
        assert_eq!(
            draft.title.as_ref().map(|s| s.chars().count()),
            Some(MAX_FEATURE_TITLE_CHARS)
        );
        assert_eq!(draft.tasks[0].title.chars().count(), MAX_TASK_TITLE_CHARS);
    }

    #[test]
    fn parse_handles_unclosed_trailing_json_fence_and_raw_array() {
        let unclosed = r#"
Earlier example:
```json
{ "title": "Old", "tasks": [{ "title": "Old task" }] }
```

Actual output (forgot closing fence):
```json
{ "title": "Latest", "tasks": [{ "title": "Latest task" }] }
"#;
        let draft = parse_planned_tasks(unclosed).expect("should prefer trailing unclosed fence");
        assert_eq!(draft.title.as_deref(), Some("Latest"));
        assert_eq!(draft.tasks.len(), 1);
        assert_eq!(draft.tasks[0].title, "Latest task");

        let raw_array = r#"
Here are the tasks without any fences:
[{"title": "Task A", "description": "Do A"}, {"title": "Task B"}]
"#;
        let arr_draft = parse_planned_tasks(raw_array).expect("should extract trailing raw array");
        assert_eq!(arr_draft.title, None);
        assert_eq!(arr_draft.tasks.len(), 2);
        assert_eq!(arr_draft.tasks[0].title, "Task A");
        assert_eq!(arr_draft.tasks[1].title, "Task B");
    }

    #[test]
    fn parse_rejects_prose_without_valid_tasks() {
        assert!(parse_planned_tasks("").is_err());
        assert!(parse_planned_tasks("Just some markdown prose without JSON.").is_err());
        assert!(
            parse_planned_tasks(
                "```json\n{\"title\": \"Empty\", \"tasks\": [{\"title\": \"  \"}]}\n```"
            )
            .is_err()
        );
    }

    #[test]
    fn brainstorm_kickoff_prompt_enforces_readonly_and_single_question_turn() {
        let prompt = build_brainstorm_kickoff_prompt(
            "Add interactive brainstorming before task generation",
            "Feature Brainstorming",
        );
        assert!(prompt.contains("Read-only inspection ONLY"));
        assert!(prompt.contains("EXACTLY ONE"));
        assert!(prompt.contains("do NOT output a task JSON"));
        assert!(prompt.contains("Feature Brainstorming"));
        assert!(prompt.contains("Add interactive brainstorming before task generation"));
    }

    #[test]
    fn spec_draft_prompt_requests_concise_markdown_only() {
        let prompt = build_spec_draft_prompt(
            "Add brainstorm phase",
            "Feature Brainstorming",
            "Keep phase 1 desktop only",
        );
        assert!(prompt.contains("Read-only inspection ONLY"));
        assert!(prompt.contains("Goal"));
        assert!(prompt.contains("Scope"));
        assert!(prompt.contains("Chosen Approach"));
        assert!(prompt.contains("Design"));
        assert!(prompt.contains("Open Questions"));
        assert!(prompt.contains("Keep phase 1 desktop only"));
        assert!(prompt.contains("ONLY the concise Markdown spec"));
    }

    #[test]
    fn extract_spec_markdown_trims_and_unwraps_single_markdown_fence() {
        let plain = "  \n# Spec Title\n\nBody text.\n  ";
        assert_eq!(
            extract_spec_markdown(plain).unwrap(),
            "# Spec Title\n\nBody text."
        );

        let fenced_md = "```markdown\n# Spec Title\n\n- Item 1\n```\n";
        assert_eq!(
            extract_spec_markdown(fenced_md).unwrap(),
            "# Spec Title\n\n- Item 1"
        );

        let fenced_short = "```md\n# Short\n```";
        assert_eq!(extract_spec_markdown(fenced_short).unwrap(), "# Short");

        let multiple = "```markdown\n# A\n```\n\nMiddle\n\n```rust\nfn x() {}\n```";
        assert_eq!(extract_spec_markdown(multiple).unwrap(), multiple);

        assert!(extract_spec_markdown("   \n  ").is_err());
    }

    #[test]
    fn planning_prompt_from_spec_embeds_approved_spec() {
        let with_spec = build_planning_prompt_from_spec(
            "Req text",
            "Feature Title",
            "# Approved Spec\n\n- Must use WorkflowEngine",
            "Split cleanly",
        );
        assert!(with_spec.contains("# Approved Spec"));
        assert!(with_spec.contains("Must use WorkflowEngine"));
        assert!(with_spec.contains("Split cleanly"));

        let empty_spec = build_planning_prompt_from_spec("Req text", "Feature Title", "   ", "");
        assert_eq!(
            empty_spec,
            build_planning_prompt("Req text", "Feature Title", "")
        );
    }

    #[test]
    fn test_parse_planning_response_extracts_dag_keys_deps_and_agents() {
        let raw = r#"
```json
{
  "title": "DAG Orchestration",
  "tasks": [
    {
      "key": "core-models",
      "title": "Add DAG models",
      "description": "Define structs",
      "acceptanceCriteria": ["Compiles cleanly"],
      "agentType": "codex",
      "fallbackAgents": ["opencode", "antigravity"]
    },
    {
      "key": "server-api",
      "title": "Expose API",
      "description": "Wire routes",
      "dependsOn": ["core-models"],
      "agent_type": "opencode",
      "fallback_agents": ["codex"]
    },
    {
      "key": "ui-panel",
      "title": "Render DAG UI",
      "depends_on": ["core-models", "server-api"]
    }
  ]
}
```
"#;

        let draft = parse_planning_response(raw).expect("should parse DAG tasks and agent hints");
        assert_eq!(draft.title.as_deref(), Some("DAG Orchestration"));
        assert_eq!(draft.tasks.len(), 3);

        assert_eq!(draft.tasks[0].key, "core-models");
        assert!(draft.tasks[0].depends_on_keys.is_empty());
        assert_eq!(
            draft.tasks[0].suggested_agent,
            Some(crate::models::AgentType::Codex)
        );
        assert_eq!(
            draft.tasks[0].fallback_agents,
            vec![
                crate::models::AgentType::OpenCode,
                crate::models::AgentType::Antigravity
            ]
        );

        assert_eq!(draft.tasks[1].key, "server-api");
        assert_eq!(draft.tasks[1].depends_on_keys, vec!["core-models"]);
        assert_eq!(
            draft.tasks[1].suggested_agent,
            Some(crate::models::AgentType::OpenCode)
        );
        assert_eq!(
            draft.tasks[1].fallback_agents,
            vec![crate::models::AgentType::Codex]
        );

        assert_eq!(draft.tasks[2].key, "ui-panel");
        assert_eq!(
            draft.tasks[2].depends_on_keys,
            vec!["core-models", "server-api"]
        );
        assert_eq!(draft.tasks[2].suggested_agent, None);
        assert!(draft.tasks[2].fallback_agents.is_empty());
    }

    #[test]
    fn test_parse_planning_response_sanitizes_self_loop_missing_key_and_cycle() {
        let raw = r#"
```json
{
  "title": "Sanitized DAG",
  "tasks": [
    {
      "key": "a",
      "title": "Task A",
      "dependsOn": ["a", "missing-key", "c"]
    },
    {
      "key": "b",
      "title": "Task B",
      "dependsOn": ["a", "a"]
    },
    {
      "key": "c",
      "title": "Task C",
      "dependsOn": ["b"]
    },
    {
      "title": "Task Without Key",
      "dependsOn": ["a"]
    },
    {
      "key": "a",
      "title": "Duplicate Key Task"
    }
  ]
}
```
"#;

        let draft =
            parse_planning_response(raw).expect("sanitization must not fail the whole plan");
        assert_eq!(draft.tasks.len(), 5);

        // Self-loop "a" and missing key "missing-key" dropped; "c" kept as first valid edge.
        assert_eq!(draft.tasks[0].key, "a");
        assert_eq!(draft.tasks[0].depends_on_keys, vec!["c"]);

        // Duplicate dependency "a" deduped; "b" -> "a" kept.
        assert_eq!(draft.tasks[1].key, "b");
        assert_eq!(draft.tasks[1].depends_on_keys, vec!["a"]);

        // "c" -> "b" would close cycle c -> b -> a -> c, so it must be dropped.
        assert_eq!(draft.tasks[2].key, "c");
        assert!(draft.tasks[2].depends_on_keys.is_empty());

        // Missing key synthesized and duplicate key suffixed so all keys are non-empty and unique.
        assert!(!draft.tasks[3].key.trim().is_empty());
        assert_eq!(draft.tasks[3].depends_on_keys, vec!["a"]);
        assert_ne!(draft.tasks[4].key, "a");
        assert!(!draft.tasks[4].key.trim().is_empty());

        let mut unique_keys = std::collections::HashSet::new();
        for task in &draft.tasks {
            assert!(
                unique_keys.insert(task.key.clone()),
                "duplicate key found: {}",
                task.key
            );
        }
    }

    #[test]
    fn test_build_planning_prompt_with_context_includes_agents_and_template_hint() {
        let template = crate::workflow::WorkflowTemplate {
            id: "tpl-feature-dag".to_string(),
            name: "Parallel Backend & Frontend".to_string(),
            description: "Split API and UI after shared schema".to_string(),
            default_agent: Some(crate::models::AgentType::Codex),
            steps: vec![
                crate::workflow::WorkflowStepSpec {
                    id: "schema".to_string(),
                    title: "Define Schema".to_string(),
                    agent_type: Some(crate::models::AgentType::Codex),
                    ..Default::default()
                },
                crate::workflow::WorkflowStepSpec {
                    id: "ui".to_string(),
                    title: "Build UI".to_string(),
                    depends_on: vec!["schema".to_string()],
                    agent_type: Some(crate::models::AgentType::OpenCode),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let prompt = build_planning_prompt_with_context(
            "Build hybrid orchestrator",
            "Hybrid Orchestrator",
            "Keep core independent",
            &[
                crate::models::AgentType::Codex,
                crate::models::AgentType::OpenCode,
            ],
            Some(&template),
        );

        assert!(prompt.contains("codex"));
        assert!(prompt.contains("opencode"));
        assert!(prompt.contains("Parallel Backend & Frontend"));
        assert!(prompt.contains("Define Schema"));
        assert!(prompt.contains("\"key\""));
        assert!(prompt.contains("\"dependsOn\""));
        assert!(prompt.contains("\"agentType\""));
        assert!(prompt.contains("\"fallbackAgents\""));
        assert_eq!(
            build_planning_prompt("Req", "Title", "Note"),
            build_planning_prompt_with_context("Req", "Title", "Note", &[], None)
        );
    }

    #[test]
    fn test_allocate_agents_skips_exhausted_and_round_robins_healthy() {
        let tasks = vec![
            PlannedTaskDraft {
                title: "T1".to_string(),
                suggested_agent: Some(AgentType::Antigravity),
                ..Default::default()
            },
            PlannedTaskDraft {
                title: "T2".to_string(),
                suggested_agent: None,
                ..Default::default()
            },
            PlannedTaskDraft {
                title: "T3".to_string(),
                suggested_agent: None,
                ..Default::default()
            },
        ];
        let availability = vec![
            AgentAvailability::from_quota(AgentType::Antigravity, Some(0.0)),
            AgentAvailability::from_quota(AgentType::Codex, Some(0.8)),
            AgentAvailability::from_quota(AgentType::OpenCode, Some(0.4)),
        ];

        let alloc = allocate_agents_for_tasks(&tasks, &availability);
        assert_eq!(alloc.len(), 3);
        assert_eq!(alloc[0].0, Some(AgentType::Codex));
        assert_eq!(alloc[0].1, vec![AgentType::OpenCode]);
        assert_eq!(alloc[1].0, Some(AgentType::OpenCode));
        assert_eq!(alloc[1].1, vec![AgentType::Codex]);
        assert_eq!(alloc[2].0, Some(AgentType::Codex));
    }

    #[test]
    fn test_allocate_agents_keeps_healthy_suggestion_and_gracefully_handles_all_exhausted() {
        let tasks = vec![PlannedTaskDraft {
            title: "T1".to_string(),
            suggested_agent: Some(AgentType::OpenCode),
            fallback_agents: vec![AgentType::Antigravity],
            ..Default::default()
        }];
        let healthy_mix = vec![
            AgentAvailability::from_quota(AgentType::Codex, Some(0.9)),
            AgentAvailability::from_quota(AgentType::OpenCode, Some(0.5)),
            AgentAvailability::from_quota(AgentType::Antigravity, Some(0.0)),
        ];
        let alloc = allocate_agents_for_tasks(&tasks, &healthy_mix);
        assert_eq!(alloc[0].0, Some(AgentType::OpenCode));
        assert_eq!(alloc[0].1, vec![AgentType::Codex]);

        let all_exhausted = vec![AgentAvailability::from_quota(
            AgentType::Antigravity,
            Some(0.0),
        )];
        let fallback_alloc = allocate_agents_for_tasks(&tasks, &all_exhausted);
        assert_eq!(fallback_alloc[0].0, Some(AgentType::OpenCode));
    }

    #[test]
    fn test_build_planning_prompt_from_spec_with_context_includes_agents() {
        let prompt = build_planning_prompt_from_spec_with_context(
            "Req",
            "Title",
            "## Design",
            "",
            &[AgentType::Codex, AgentType::OpenCode],
            None,
        );
        assert!(prompt.contains("Approved Design Spec"));
        assert!(prompt.contains("codex"));
        assert!(prompt.contains("opencode"));
    }
}
