use serde_json::Value;

use super::models::{MAX_FEATURE_TITLE_CHARS, MAX_TASK_TITLE_CHARS};

/// Maximum number of tasks retained from a single AI planning response.
pub const MAX_PLANNED_TASKS: usize = 30;

/// Normalized feature draft parsed from a planning agent's output.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlannedFeatureDraft {
    pub title: Option<String>,
    pub tasks: Vec<PlannedTaskDraft>,
}

/// Normalized task draft parsed from a planning agent's output.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlannedTaskDraft {
    pub title: String,
    pub description: String,
    pub acceptance_criteria: Vec<String>,
}

/// Builds a read-only codebase analysis prompt instructing the agent to break down
/// `requirement` into ordered tasks and end with a single fenced JSON block.
pub fn build_planning_prompt(requirement: &str, existing_title: &str, note: &str) -> String {
    let req = requirement.trim();
    let title = existing_title.trim();
    let note = note.trim();

    let mut prompt = String::from(
        "Analyze this workspace and produce an implementation task plan for the feature below.\n\n\
         CRITICAL RULES:\n\
         - Read-only inspection ONLY: do NOT modify, create, or delete any files, and do NOT run commands that alter repository state.\n\
         - Inspect relevant codebase files first so each task references concrete modules, files, and symbols.\n\
         - Split the requirement into small, reasonably independent, dependency-ordered tasks (typically 1-20 tasks, maximum ",
    );
    prompt.push_str(&MAX_PLANNED_TASKS.to_string());
    prompt.push_str(
        ").\n\
         - End your response with EXACTLY ONE fenced JSON block (```json ... ```) matching this schema:\n\
         ```json\n\
         {\n\
           \"title\": \"Short concise feature title\",\n\
           \"tasks\": [\n\
             {\n\
               \"title\": \"Specific task title\",\n\
               \"description\": \"Scope, relevant files, and technical implementation details\",\n\
               \"acceptanceCriteria\": [\n\
                 \"Verifiable criterion 1\",\n\
                 \"Verifiable criterion 2\"\n\
               ]\n\
             }\n\
           ]\n\
         }\n\
         ```\n",
    );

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
        let description = obj
            .get("description")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let acceptance_criteria = parse_acceptance_criteria(
            obj.get("acceptanceCriteria")
                .or_else(|| obj.get("acceptance_criteria")),
        );

        tasks.push(PlannedTaskDraft {
            title,
            description,
            acceptance_criteria,
        });
    }

    tasks
}

fn parse_acceptance_criteria(value: Option<&Value>) -> Vec<String> {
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
}
