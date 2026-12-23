use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Single structured question presented by an `ask_question` / `user_question` tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskQuestionItem {
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default, alias = "is_multi_select")]
    pub is_multi_select: bool,
}

/// User-selected or auto-selected response for a single [`AskQuestionItem`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskQuestionAnswer {
    pub question: String,
    #[serde(default)]
    pub selected_options: Vec<String>,
    #[serde(default)]
    pub custom_text: String,
    #[serde(default)]
    pub skipped: bool,
}

/// Returns `true` if `tool_name` identifies an interactive question tool
/// (`ask_question` or `user_question`, trimmed, ASCII case-insensitive).
pub fn is_ask_tool(tool_name: &str) -> bool {
    let trimmed = tool_name.trim();
    trimmed.eq_ignore_ascii_case("ask_question") || trimmed.eq_ignore_ascii_case("user_question")
}

/// Extracts structured question items from tool arguments (`{ "questions": ... }`
/// or an array/encoded JSON string up to 2 encoding layers).
pub fn parse_ask_question_items(args: &Value) -> Vec<AskQuestionItem> {
    let mut current = Cow::Borrowed(args);
    let mut layers_remaining = 2usize;
    let mut extracted_questions_key = false;

    let array_val = loop {
        match current.as_ref() {
            Value::Array(_) => break current,
            Value::Object(map) if !extracted_questions_key => {
                extracted_questions_key = true;
                let Some(next) = map.get("questions").cloned() else {
                    return Vec::new();
                };
                current = Cow::Owned(next);
            }
            Value::String(raw) if layers_remaining > 0 => {
                layers_remaining = layers_remaining.saturating_sub(1);
                let Some(decoded) = decode_json_string_once(raw) else {
                    return Vec::new();
                };
                current = Cow::Owned(decoded);
            }
            _ => return Vec::new(),
        }
    };

    let Some(items) = array_val.as_array() else {
        return Vec::new();
    };

    items
        .iter()
        .filter_map(parse_single_question_item)
        .collect()
}

/// Parses raw JSON text and extracts structured [`AskQuestionItem`] entries.
pub fn parse_ask_question_items_from_json(args_json: &str) -> Vec<AskQuestionItem> {
    let trimmed = args_json.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return Vec::new();
    };
    parse_ask_question_items(&val)
}

/// Extracts structured question items from an assistant [`crate::models::ChatMessage`]
/// (from `ask_question`/`user_question` tool args or a raw JSON array in `content`),
/// matching Go's `extractQuestionsFromMessage`.
pub fn extract_questions_from_message(msg: &crate::models::ChatMessage) -> Vec<AskQuestionItem> {
    if !msg.role.trim().eq_ignore_ascii_case("assistant") {
        return Vec::new();
    }
    if is_ask_tool(&msg.tool_name) && !msg.tool_args.trim().is_empty() {
        let from_args = parse_ask_question_items_from_json(&msg.tool_args);
        if !from_args.is_empty() {
            return from_args;
        }
    }
    let trimmed = msg.content.trim();
    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        let from_content = parse_ask_question_items_from_json(trimmed);
        if !from_content.is_empty() {
            return from_content;
        }
    }
    Vec::new()
}

/// Returns `true` if `option` contains a recognized recommendation marker
/// (`(recommended)`, `(khuyên dùng)`, or `(đề xuất)`), UTF-8 case-insensitive.
pub fn is_recommended_option(option: &str) -> bool {
    let trimmed = option.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_lowercase();
    lower.contains("(recommended)")
        || lower.contains("(khuyên dùng)")
        || lower.contains("(đề xuất)")
}

/// Checks whether `option` is recommended and strips any leading recommendation prefix
/// while never returning an empty label when `option` has non-whitespace text.
pub fn split_recommended_option(option: &str) -> (bool, String) {
    let trimmed = option.trim();
    if !is_recommended_option(trimmed) {
        return (false, trimmed.to_string());
    }

    for prefix in ["(recommended)", "(khuyên dùng)", "(đề xuất)"] {
        if let Some(rest) = strip_prefix_case_insensitive(trimmed, prefix) {
            let label = rest.trim();
            if !label.is_empty() {
                return (true, label.to_string());
            }
            return (true, trimmed.to_string());
        }
    }

    (true, trimmed.to_string())
}

/// Formats structured answers into a concise single-line summary.
pub fn format_ask_question_answers_summary(answers: &[AskQuestionAnswer]) -> String {
    let mut parts = Vec::with_capacity(answers.len());
    for ans in answers {
        if ans.skipped {
            continue;
        }
        let Some(val) = format_answer_value(ans) else {
            continue;
        };
        let q = ans.question.trim();
        if !q.is_empty() && answers.len() > 1 {
            parts.push(format!("{q}: {val}"));
        } else {
            parts.push(val);
        }
    }
    parts.join(" | ")
}

/// Formats the decision `reason` returned to the Antigravity `PreToolUse` hook for ask tools.
pub fn format_ask_question_hook_reason(
    allow: bool,
    reason: Option<&str>,
    answers: Option<&[AskQuestionAnswer]>,
) -> String {
    if !allow {
        return "User skipped the question via Agent Desk.".to_string();
    }

    let entries = answers.unwrap_or(&[]);
    let mut lines = Vec::with_capacity(entries.len());
    for ans in entries {
        let val = match format_answer_value(ans) {
            Some(v) => v,
            None if ans.skipped => "(skipped)".to_string(),
            None => continue,
        };
        let q = ans.question.trim();
        if q.is_empty() {
            lines.push(format!("- {val}"));
        } else {
            lines.push(format!("- {q}: {val}"));
        }
    }

    if !lines.is_empty() {
        return format!(
            "User answered via Agent Desk (do not ask again):\n{}",
            lines.join("\n")
        );
    }

    if let Some(r) = reason.map(str::trim).filter(|r| !r.is_empty()) {
        return r.to_string();
    }

    "User answered via Agent Desk (do not ask again).".to_string()
}

fn decode_json_string_once(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str::<Value>(trimmed).ok()
}

fn parse_single_question_item(item: &Value) -> Option<AskQuestionItem> {
    let obj = item.as_object()?;
    let question = obj
        .get("question")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|q| !q.is_empty())?;

    let options = obj
        .get("options")
        .and_then(Value::as_array)
        .map(|raw_opts| {
            raw_opts
                .iter()
                .filter_map(parse_question_option)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let is_multi_select = obj
        .get("isMultiSelect")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || obj
            .get("is_multi_select")
            .and_then(Value::as_bool)
            .unwrap_or(false);

    Some(AskQuestionItem {
        question: question.to_string(),
        options,
        is_multi_select,
    })
}

fn parse_question_option(opt: &Value) -> Option<String> {
    let raw = match opt {
        Value::String(s) => Some(s.as_str()),
        Value::Object(obj) => obj
            .get("text")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                obj.get("label")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
            }),
        _ => None,
    }?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn strip_prefix_case_insensitive<'a>(input: &'a str, lower_prefix: &str) -> Option<&'a str> {
    let mut input_chars = input.char_indices();
    let mut prefix_chars = lower_prefix.chars();

    loop {
        match prefix_chars.next() {
            None => {
                let byte_end = input_chars.next().map_or(input.len(), |(idx, _)| idx);
                return Some(&input[byte_end..]);
            }
            Some(p_ch) => {
                let (_, i_ch) = input_chars.next()?;
                let mut lower_iter = i_ch.to_lowercase();
                if lower_iter.next() != Some(p_ch) {
                    return None;
                }
                for extra in lower_iter {
                    if prefix_chars.next() != Some(extra) {
                        return None;
                    }
                }
            }
        }
    }
}

fn format_answer_value(ans: &AskQuestionAnswer) -> Option<String> {
    let opts: Vec<&str> = ans
        .selected_options
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let custom = ans.custom_text.trim();

    if !opts.is_empty() && !custom.is_empty() {
        Some(format!("{} ({custom})", opts.join(", ")))
    } else if !opts.is_empty() {
        Some(opts.join(", "))
    } else if !custom.is_empty() {
        Some(custom.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ask_question_item_and_answer_serde_camel_case_and_aliases() {
        let item: AskQuestionItem = serde_json::from_str(
            r#"{"question":"Pick stack?","options":["Rust","Go"],"is_multi_select":true}"#,
        )
        .unwrap();
        assert_eq!(item.question, "Pick stack?");
        assert_eq!(item.options, vec!["Rust", "Go"]);
        assert!(item.is_multi_select);

        let serialized_item = serde_json::to_value(&item).unwrap();
        assert_eq!(
            serialized_item,
            json!({
                "question": "Pick stack?",
                "options": ["Rust", "Go"],
                "isMultiSelect": true
            })
        );

        let ans: AskQuestionAnswer = serde_json::from_str(
            r#"{"question":"Pick stack?","selectedOptions":["Rust"],"customText":"v2","skipped":false}"#,
        )
        .unwrap();
        assert_eq!(ans.selected_options, vec!["Rust"]);
        assert_eq!(ans.custom_text, "v2");
        assert!(!ans.skipped);

        let min_ans: AskQuestionAnswer =
            serde_json::from_str(r#"{"question":"Pick stack?"}"#).unwrap();
        assert!(min_ans.selected_options.is_empty());
        assert_eq!(min_ans.custom_text, "");
        assert!(!min_ans.skipped);
    }

    #[test]
    fn is_ask_tool_matches_ask_and_user_question_case_insensitively() {
        assert!(is_ask_tool("ask_question"));
        assert!(is_ask_tool("  ASK_QUESTION "));
        assert!(is_ask_tool("user_question"));
        assert!(is_ask_tool("User_Question"));

        assert!(!is_ask_tool("run_command"));
        assert!(!is_ask_tool("ask"));
        assert!(!is_ask_tool(""));
    }

    #[test]
    fn parse_ask_question_items_supports_object_array_string_double_encoded_and_option_objects() {
        let obj_val = json!({
            "questions": [
                {
                    "question": "  Target runtime? ",
                    "options": [
                        "  (Recommended) Rust  ",
                        { "text": "Go" },
                        { "label": "TypeScript" },
                        { "text": "   ", "label": "Fallback Label" },
                        { "text": "   " },
                        ""
                    ],
                    "isMultiSelect": true
                },
                {
                    "question": "   ",
                    "options": ["Ignored"]
                },
                {
                    "question": "Scope?",
                    "options": ["Core"],
                    "is_multi_select": true
                }
            ]
        });
        let items = parse_ask_question_items(&obj_val);
        assert_eq!(
            items,
            vec![
                AskQuestionItem {
                    question: "Target runtime?".to_string(),
                    options: vec![
                        "(Recommended) Rust".to_string(),
                        "Go".to_string(),
                        "TypeScript".to_string(),
                        "Fallback Label".to_string(),
                    ],
                    is_multi_select: true,
                },
                AskQuestionItem {
                    question: "Scope?".to_string(),
                    options: vec!["Core".to_string()],
                    is_multi_select: true,
                }
            ]
        );

        let direct_array = json!([{ "question": "Direct?", "options": ["Yes", "No"] }]);
        assert_eq!(parse_ask_question_items(&direct_array).len(), 1);

        let single_encoded = json!({
            "questions": r#"[{"question":"Encoded once?","options":[{"label":"Opt 1"}]}]"#
        });
        assert_eq!(
            parse_ask_question_items(&single_encoded),
            vec![AskQuestionItem {
                question: "Encoded once?".to_string(),
                options: vec!["Opt 1".to_string()],
                is_multi_select: false,
            }]
        );

        let inner_json = r#"[{"question":"Double encoded?","options":["A","B"]}]"#;
        let double_encoded_str = serde_json::to_string(inner_json).unwrap();
        let double_encoded_obj = json!({ "questions": double_encoded_str });
        assert_eq!(
            parse_ask_question_items(&double_encoded_obj),
            vec![AskQuestionItem {
                question: "Double encoded?".to_string(),
                options: vec!["A".to_string(), "B".to_string()],
                is_multi_select: false,
            }]
        );

        let double_encoded_root = Value::String(double_encoded_str);
        assert_eq!(parse_ask_question_items(&double_encoded_root).len(), 1);

        let wrapped_obj_str =
            Value::String(serde_json::json!({ "questions": inner_json }).to_string());
        assert_eq!(parse_ask_question_items(&wrapped_obj_str).len(), 1);

        // Triple-encoded strings exceed the 2-layer unwrap cap and should not decode further.
        let triple_encoded =
            serde_json::to_string(&serde_json::to_string(inner_json).unwrap()).unwrap();
        assert!(parse_ask_question_items(&Value::String(triple_encoded)).is_empty());
    }

    #[test]
    fn parse_ask_question_items_from_json_handles_valid_double_encoded_and_invalid_json() {
        let items = parse_ask_question_items_from_json(
            r#"{"questions":[{"question":"Pick DB?","options":["SQLite","Postgres"]}]}"#,
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].question, "Pick DB?");
        assert_eq!(items[0].options, vec!["SQLite", "Postgres"]);

        let double_root =
            serde_json::to_string(r#"[{"question":"From raw str?","options":["Ok"]}]"#).unwrap();
        assert_eq!(parse_ask_question_items_from_json(&double_root).len(), 1);

        assert!(parse_ask_question_items_from_json("").is_empty());
        assert!(parse_ask_question_items_from_json("{not json").is_empty());
    }

    #[test]
    fn is_recommended_option_and_split_recommended_option_handle_multilingual_and_utf8_safety() {
        assert!(is_recommended_option("(Recommended) SQLite"));
        assert!(is_recommended_option("SQLite (recommended)"));
        assert!(is_recommended_option("(KHUYÊN DÙNG) Dùng WAL"));
        assert!(is_recommended_option("(ĐỀ XUẤT) Giữ nguyên"));
        assert!(!is_recommended_option("PostgreSQL"));
        assert!(!is_recommended_option("   "));

        assert_eq!(
            split_recommended_option("  (Recommended)   SQLite WAL  "),
            (true, "SQLite WAL".to_string())
        );
        assert_eq!(
            split_recommended_option("(rEcOmMeNdEd)  PostgreSQL "),
            (true, "PostgreSQL".to_string())
        );
        assert_eq!(
            split_recommended_option("(Khuyên dùng) Tiếng Việt UTF-8 — chuẩn"),
            (true, "Tiếng Việt UTF-8 — chuẩn".to_string())
        );
        assert_eq!(
            split_recommended_option("(Đề xuất) Tạo file mới"),
            (true, "Tạo file mới".to_string())
        );
        assert_eq!(
            split_recommended_option("SQLite (Recommended)"),
            (true, "SQLite (Recommended)".to_string())
        );
        assert_eq!(
            split_recommended_option("  (Recommended)  "),
            (true, "(Recommended)".to_string())
        );
        assert_eq!(
            split_recommended_option("  (ĐỀ XUẤT) "),
            (true, "(ĐỀ XUẤT)".to_string())
        );
        assert_eq!(
            split_recommended_option("  Plain Option  "),
            (false, "Plain Option".to_string())
        );
        assert_eq!(split_recommended_option("   "), (false, String::new()));
    }

    #[test]
    fn format_ask_question_answers_summary_formats_single_multi_custom_and_skipped() {
        let single_opts_and_custom = vec![AskQuestionAnswer {
            question: "DB?".to_string(),
            selected_options: vec!["SQLite".to_string(), "WAL".to_string()],
            custom_text: "with busy_timeout".to_string(),
            skipped: false,
        }];
        assert_eq!(
            format_ask_question_answers_summary(&single_opts_and_custom),
            "SQLite, WAL (with busy_timeout)"
        );

        let single_custom = vec![AskQuestionAnswer {
            question: "Notes?".to_string(),
            selected_options: Vec::new(),
            custom_text: "  Keep compatibility  ".to_string(),
            skipped: false,
        }];
        assert_eq!(
            format_ask_question_answers_summary(&single_custom),
            "Keep compatibility"
        );

        let multi = vec![
            AskQuestionAnswer {
                question: "Scope?".to_string(),
                selected_options: vec!["Core".to_string()],
                custom_text: String::new(),
                skipped: false,
            },
            AskQuestionAnswer {
                question: "Extra?".to_string(),
                selected_options: Vec::new(),
                custom_text: String::new(),
                skipped: true,
            },
            AskQuestionAnswer {
                question: "Notes?".to_string(),
                selected_options: Vec::new(),
                custom_text: "Add tests".to_string(),
                skipped: false,
            },
        ];
        assert_eq!(
            format_ask_question_answers_summary(&multi),
            "Scope?: Core | Notes?: Add tests"
        );

        let all_skipped = vec![AskQuestionAnswer {
            question: "Q1?".to_string(),
            selected_options: Vec::new(),
            custom_text: String::new(),
            skipped: true,
        }];
        assert_eq!(format_ask_question_answers_summary(&all_skipped), "");
    }

    #[test]
    fn format_ask_question_hook_reason_formats_skip_answers_and_fallbacks() {
        assert_eq!(
            format_ask_question_hook_reason(false, Some("ignored"), None),
            "User skipped the question via Agent Desk."
        );

        let answers = vec![
            AskQuestionAnswer {
                question: "DB?".to_string(),
                selected_options: vec!["SQLite".to_string()],
                custom_text: "WAL".to_string(),
                skipped: false,
            },
            AskQuestionAnswer {
                question: "Skip me?".to_string(),
                selected_options: Vec::new(),
                custom_text: String::new(),
                skipped: true,
            },
            AskQuestionAnswer {
                question: String::new(),
                selected_options: Vec::new(),
                custom_text: "Freeform".to_string(),
                skipped: false,
            },
        ];
        assert_eq!(
            format_ask_question_hook_reason(true, Some("fallback"), Some(&answers)),
            "User answered via Agent Desk (do not ask again):\n- DB?: SQLite (WAL)\n- Skip me?: (skipped)\n- Freeform"
        );

        assert_eq!(
            format_ask_question_hook_reason(
                true,
                Some("  Auto-approved (recommended)  "),
                Some(&[])
            ),
            "Auto-approved (recommended)"
        );

        assert_eq!(
            format_ask_question_hook_reason(true, Some("   "), None),
            "User answered via Agent Desk (do not ask again)."
        );
    }

    #[test]
    fn extract_questions_from_message_reads_tool_args_and_json_array_content_for_assistant_only() {
        let mut base = crate::models::ChatMessage {
            id: "m1".to_string(),
            session_id: "s1".to_string(),
            step_index: 1,
            role: "assistant".to_string(),
            content: String::new(),
            attachments: Vec::new(),
            thinking: String::new(),
            tool_name: "ask_question".to_string(),
            tool_args: r#"{"questions":[{"question":"Pick DB?","options":["(Recommended) SQLite","Postgres"],"isMultiSelect":false}]}"#.to_string(),
            agent_type: None,
            model: String::new(),
            backend_session_id: String::new(),
            source_step_index: None,
            is_branch_context: false,
            spawned_subagents: Vec::new(),
            created_at_ms: 0,
        };
        let from_tool = extract_questions_from_message(&base);
        assert_eq!(from_tool.len(), 1);
        assert_eq!(from_tool[0].question, "Pick DB?");
        assert_eq!(
            from_tool[0].options,
            vec!["(Recommended) SQLite".to_string(), "Postgres".to_string()]
        );

        // Falls back to JSON array in content when tool_args is absent.
        base.tool_name.clear();
        base.tool_args.clear();
        base.content =
            r#"[{"question":"Features?","options":["A","B"],"is_multi_select":true}]"#.to_string();
        let from_content = extract_questions_from_message(&base);
        assert_eq!(from_content.len(), 1);
        assert_eq!(from_content[0].question, "Features?");
        assert!(from_content[0].is_multi_select);

        // Non-assistant roles are ignored even with JSON content.
        base.role = "user".to_string();
        assert!(extract_questions_from_message(&base).is_empty());

        // Plain assistant markdown returns empty.
        base.role = "assistant".to_string();
        base.content = "Regular markdown response".to_string();
        assert!(extract_questions_from_message(&base).is_empty());
    }
}
