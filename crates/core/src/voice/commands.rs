use crate::acp::PendingPermissionInfo;
use crate::questions::{is_ask_tool, parse_ask_question_items_from_json, split_recommended_option};
use crate::spotlight::normalize_search_text;

const MAX_COMMAND_WORDS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceCommandResult {
    StopSpeaking,
    Replay,
    ApprovePermission {
        permission_id: String,
    },
    DenyPermission {
        permission_id: String,
    },
    SelectOption {
        permission_id: String,
        option_index: usize,
    },
    SubmitQuestion {
        permission_id: String,
    },
    CustomAnswer {
        permission_id: String,
        text: String,
    },
    AmbiguousPermission {
        text: String,
    },
    DictatePrompt {
        text: String,
    },
}

fn normalize_command_text(text: &str) -> String {
    let folded = normalize_search_text(text);
    let spaced: String = folded
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || ch.is_whitespace() {
                ch
            } else {
                ' '
            }
        })
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_stop_speaking_phrase(normalized: &str) -> bool {
    matches!(
        normalized,
        "dung doc" | "tat tieng" | "im lang" | "stop speaking"
    )
}

fn is_replay_phrase(normalized: &str) -> bool {
    matches!(normalized, "doc lai" | "nhac lai" | "repeat")
}

fn is_tool_approve_phrase(normalized: &str) -> bool {
    matches!(
        normalized,
        "duyet"
            | "duyet ngay"
            | "dong y"
            | "chap nhan"
            | "cho phep"
            | "xac nhan"
            | "ok"
            | "okay"
            | "approve"
            | "allow"
            | "yes"
    )
}

fn is_tool_deny_phrase(normalized: &str) -> bool {
    matches!(
        normalized,
        "bo qua" | "tu choi" | "khong duyet" | "huy" | "skip" | "deny" | "reject" | "no"
    )
}

fn is_question_deny_phrase(normalized: &str) -> bool {
    matches!(normalized, "bo qua" | "huy" | "skip")
}

fn is_question_submit_phrase(normalized: &str) -> bool {
    matches!(
        normalized,
        "gui" | "tiep theo" | "xac nhan" | "xong" | "next" | "submit"
    )
}

fn is_recommended_phrase(normalized: &str) -> bool {
    matches!(
        normalized,
        "chon de xuat" | "de xuat" | "recommended" | "choose recommended" | "select recommended"
    )
}

fn is_option_prefix(prefix: &str) -> bool {
    matches!(
        prefix,
        "chon"
            | "phuong an"
            | "so"
            | "lua chon"
            | "chon phuong an"
            | "chon so"
            | "chon lua chon"
            | "option"
            | "choose"
            | "select"
            | "choose option"
            | "select option"
    )
}

fn parse_option_number_word(word: &str) -> Option<usize> {
    match word {
        "1" | "mot" | "one" => Some(1),
        "2" | "hai" | "two" => Some(2),
        "3" | "ba" | "three" => Some(3),
        "4" | "bon" | "tu" | "four" => Some(4),
        "5" | "nam" | "five" => Some(5),
        "6" => Some(6),
        "7" => Some(7),
        "8" => Some(8),
        "9" => Some(9),
        _ => None,
    }
}

fn parse_option_number(normalized: &str) -> Option<usize> {
    if normalized.is_empty() {
        return None;
    }
    if let Some(num) = parse_option_number_word(normalized) {
        return Some(num);
    }
    let parts: Vec<&str> = normalized.split(' ').collect();
    if parts.len() < 2 {
        return None;
    }
    let last = *parts.last()?;
    let num = parse_option_number_word(last)?;
    let prefix = parts[..parts.len().saturating_sub(1)].join(" ");
    is_option_prefix(&prefix).then_some(num)
}

fn is_any_permission_command(normalized: &str) -> bool {
    is_tool_approve_phrase(normalized)
        || is_tool_deny_phrase(normalized)
        || is_question_submit_phrase(normalized)
        || is_recommended_phrase(normalized)
        || parse_option_number(normalized).is_some()
}

fn is_question_permission(perm: &PendingPermissionInfo) -> bool {
    if !is_ask_tool(&perm.tool_name) && perm.questions.is_empty() {
        return false;
    }
    if !perm.questions.is_empty() {
        return true;
    }
    !parse_ask_question_items_from_json(&perm.args_json).is_empty()
}

/// Parses a speech transcript into a safe, context-aware voice command or prompt dictation.
pub fn parse_voice_command(
    transcript: &str,
    inline_permissions: &[PendingPermissionInfo],
    question_step_index: usize,
) -> VoiceCommandResult {
    let raw_text = transcript.trim();
    if raw_text.is_empty() {
        return VoiceCommandResult::DictatePrompt {
            text: String::new(),
        };
    }

    let normalized = normalize_command_text(raw_text);
    let word_count = normalized.split_whitespace().count();
    let is_short = word_count > 0 && word_count <= MAX_COMMAND_WORDS;

    if is_short {
        if is_stop_speaking_phrase(&normalized) {
            return VoiceCommandResult::StopSpeaking;
        }
        if is_replay_phrase(&normalized) {
            return VoiceCommandResult::Replay;
        }
    }

    if inline_permissions.len() > 1 {
        if is_short && is_any_permission_command(&normalized) {
            return VoiceCommandResult::AmbiguousPermission {
                text: raw_text.to_string(),
            };
        }
        return VoiceCommandResult::DictatePrompt {
            text: raw_text.to_string(),
        };
    }

    if let [target] = inline_permissions {
        if is_question_permission(target) {
            if is_short {
                if is_question_deny_phrase(&normalized) {
                    return VoiceCommandResult::DenyPermission {
                        permission_id: target.id.clone(),
                    };
                }
                if is_question_submit_phrase(&normalized) {
                    return VoiceCommandResult::SubmitQuestion {
                        permission_id: target.id.clone(),
                    };
                }
                let questions = if !target.questions.is_empty() {
                    target.questions.clone()
                } else {
                    parse_ask_question_items_from_json(&target.args_json)
                };
                if !questions.is_empty() {
                    let step = question_step_index.min(questions.len().saturating_sub(1));
                    let options = &questions[step].options;
                    if is_recommended_phrase(&normalized)
                        && let Some(rec_idx) = options
                            .iter()
                            .position(|opt| split_recommended_option(opt).0)
                    {
                        return VoiceCommandResult::SelectOption {
                            permission_id: target.id.clone(),
                            option_index: rec_idx,
                        };
                    }
                    if let Some(one_based) = parse_option_number(&normalized)
                        && one_based >= 1
                        && one_based <= options.len()
                    {
                        return VoiceCommandResult::SelectOption {
                            permission_id: target.id.clone(),
                            option_index: one_based.saturating_sub(1),
                        };
                    }
                }
            }
            return VoiceCommandResult::CustomAnswer {
                permission_id: target.id.clone(),
                text: raw_text.to_string(),
            };
        }

        if is_short {
            if is_tool_approve_phrase(&normalized) {
                return VoiceCommandResult::ApprovePermission {
                    permission_id: target.id.clone(),
                };
            }
            if is_tool_deny_phrase(&normalized) {
                return VoiceCommandResult::DenyPermission {
                    permission_id: target.id.clone(),
                };
            }
            match parse_option_number(&normalized) {
                Some(1) => {
                    return VoiceCommandResult::ApprovePermission {
                        permission_id: target.id.clone(),
                    };
                }
                Some(2) => {
                    return VoiceCommandResult::DenyPermission {
                        permission_id: target.id.clone(),
                    };
                }
                _ => {}
            }
        }
    }

    VoiceCommandResult::DictatePrompt {
        text: raw_text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::PendingPermissionInfo;
    use crate::questions::AskQuestionItem;

    fn tool_perm(id: &str) -> PendingPermissionInfo {
        PendingPermissionInfo {
            id: id.to_string(),
            session_id: "s1".to_string(),
            tool_name: "run_command".to_string(),
            summary: "Run command".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 0,
            questions: vec![],
            parent_session_id: None,
            subagent_name: None,
        }
    }

    fn question_perm(id: &str) -> PendingPermissionInfo {
        PendingPermissionInfo {
            id: id.to_string(),
            session_id: "s1".to_string(),
            tool_name: "ask_question".to_string(),
            summary: "Question".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 0,
            questions: vec![AskQuestionItem {
                question: "Chọn cách?".to_string(),
                options: vec![
                    "Cách 1".to_string(),
                    "(Recommended) Cách 2".to_string(),
                    "Cách 3".to_string(),
                ],
                is_multi_select: false,
            }],
            parent_session_id: None,
            subagent_name: None,
        }
    }

    #[test]
    fn global_playback_commands_work_with_and_without_diacritics() {
        assert_eq!(
            parse_voice_command("dừng đọc", &[], 0),
            VoiceCommandResult::StopSpeaking
        );
        assert_eq!(
            parse_voice_command("tat tieng!", &[], 0),
            VoiceCommandResult::StopSpeaking
        );
        assert_eq!(
            parse_voice_command("stop speaking", &[], 0),
            VoiceCommandResult::StopSpeaking
        );
        assert_eq!(
            parse_voice_command("đọc lại", &[], 0),
            VoiceCommandResult::Replay
        );
        assert_eq!(
            parse_voice_command("repeat", &[], 0),
            VoiceCommandResult::Replay
        );
    }

    #[test]
    fn single_tool_approval_and_casual_sentence_guard() {
        let perms = vec![tool_perm("p1")];
        assert_eq!(
            parse_voice_command("duyệt", &perms, 0),
            VoiceCommandResult::ApprovePermission {
                permission_id: "p1".to_string()
            }
        );
        assert_eq!(
            parse_voice_command("duyet ngay", &perms, 0),
            VoiceCommandResult::ApprovePermission {
                permission_id: "p1".to_string()
            }
        );
        assert_eq!(
            parse_voice_command("1", &perms, 0),
            VoiceCommandResult::ApprovePermission {
                permission_id: "p1".to_string()
            }
        );
        assert_eq!(
            parse_voice_command("bỏ qua", &perms, 0),
            VoiceCommandResult::DenyPermission {
                permission_id: "p1".to_string()
            }
        );
        assert_eq!(
            parse_voice_command("2", &perms, 0),
            VoiceCommandResult::DenyPermission {
                permission_id: "p1".to_string()
            }
        );
        assert_eq!(
            parse_voice_command("ok nhưng để tôi sửa thêm file này trước nhé", &perms, 0),
            VoiceCommandResult::DictatePrompt {
                text: "ok nhưng để tôi sửa thêm file này trước nhé".to_string()
            }
        );
    }

    #[test]
    fn multiple_permissions_block_approval_commands() {
        let perms = vec![tool_perm("p1"), tool_perm("p2")];
        assert_eq!(
            parse_voice_command("duyệt", &perms, 0),
            VoiceCommandResult::AmbiguousPermission {
                text: "duyệt".to_string()
            }
        );
        assert_eq!(
            parse_voice_command("1", &perms, 0),
            VoiceCommandResult::AmbiguousPermission {
                text: "1".to_string()
            }
        );
        assert_eq!(
            parse_voice_command("hãy kiểm tra lại hàm parse ở đây", &perms, 0),
            VoiceCommandResult::DictatePrompt {
                text: "hãy kiểm tra lại hàm parse ở đây".to_string()
            }
        );
    }

    #[test]
    fn question_wizard_options_recommended_submit_deny_and_custom() {
        let perms = vec![question_perm("q1")];
        assert_eq!(
            parse_voice_command("chọn 2", &perms, 0),
            VoiceCommandResult::SelectOption {
                permission_id: "q1".to_string(),
                option_index: 1
            }
        );
        assert_eq!(
            parse_voice_command("hai", &perms, 0),
            VoiceCommandResult::SelectOption {
                permission_id: "q1".to_string(),
                option_index: 1
            }
        );
        assert_eq!(
            parse_voice_command("chọn đề xuất", &perms, 0),
            VoiceCommandResult::SelectOption {
                permission_id: "q1".to_string(),
                option_index: 1
            }
        );
        assert_eq!(
            parse_voice_command("gửi", &perms, 0),
            VoiceCommandResult::SubmitQuestion {
                permission_id: "q1".to_string()
            }
        );
        assert_eq!(
            parse_voice_command("bỏ qua", &perms, 0),
            VoiceCommandResult::DenyPermission {
                permission_id: "q1".to_string()
            }
        );
        assert_eq!(
            parse_voice_command("tự viết phương án riêng", &perms, 0),
            VoiceCommandResult::CustomAnswer {
                permission_id: "q1".to_string(),
                text: "tự viết phương án riêng".to_string()
            }
        );
    }
}
