use std::collections::HashMap;

use agent_desk_core::acp::PendingPermissionInfo;
use agent_desk_core::questions::{AskQuestionItem, parse_ask_question_items_from_json};
use agent_desk_core::voice::commands::{VoiceCommandResult, parse_voice_command};
use agent_desk_core::voice::sanitizer::{VoiceConfirmationKind, build_command_confirmation};
use agent_desk_core::voice::settings::VoiceSettings;

use crate::state::QuestionWizardDraft;

/// English hint shown when multiple requests are waiting for approval or answers.
#[cfg_attr(not(test), allow(dead_code))]
pub const MULTI_PERMISSION_VOICE_HINT: &str =
    "Multiple requests are waiting — please click directly to avoid approving the wrong one.";

/// English hint shown when voice commands are disabled and dictation is unavailable.
#[cfg_attr(not(test), allow(dead_code))]
pub const VOICE_COMMANDS_DISABLED_HINT: &str =
    "Enable Voice Commands in Voice Settings to approve by voice.";

/// English hint shown when trying to submit an unanswered question step by voice.
#[cfg_attr(not(test), allow(dead_code))]
pub const QUESTION_UNANSWERED_HINT: &str =
    "Please select an option or speak an answer before submitting.";

/// English hint shown when dictation is unavailable (e.g., Subagent view without composer).
#[cfg_attr(not(test), allow(dead_code))]
pub const SUBAGENT_NO_DICTATION_HINT: &str =
    "Say approve, skip, or click a button directly on screen.";

/// Appends a finalized speech transcript onto an existing prompt draft using natural spacing.
#[cfg_attr(not(test), allow(dead_code))]
pub fn append_transcript_to_prompt(current: &str, transcript: &str) -> String {
    let spoken = transcript.trim();
    if spoken.is_empty() {
        return current.to_string();
    }
    if current.trim().is_empty() {
        return spoken.to_string();
    }
    if current.ends_with(char::is_whitespace) {
        format!("{current}{spoken}")
    } else {
        format!("{current} {spoken}")
    }
}

/// Pure planned actions produced from a finalized desktop voice transcript.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopVoiceAction {
    StopSpeaking,
    Replay,
    SetStatusHint(String),
    DecidePermission {
        permission_id: String,
        allow: bool,
        confirmation: String,
    },
    ToggleQuestionOption {
        permission_id: String,
        option: String,
        confirmation: String,
        auto_listen_after: bool,
    },
    AdvanceQuestionWithOption {
        permission_id: String,
        option: String,
        already_selected: bool,
        confirmation: String,
    },
    SubmitQuestionWithOption {
        permission_id: String,
        option: String,
        already_selected: bool,
        confirmation: String,
    },
    SetQuestionCustomText {
        permission_id: String,
        text: String,
        confirmation: String,
        auto_listen_after: bool,
    },
    AdvanceQuestionWithCustomText {
        permission_id: String,
        text: String,
        confirmation: String,
    },
    SubmitQuestionWithCustomText {
        permission_id: String,
        text: String,
        confirmation: String,
    },
    SubmitQuestion {
        permission_id: String,
        confirmation: String,
    },
    AdvanceQuestion {
        permission_id: String,
    },
    DictatePrompt {
        text: String,
        auto_send: bool,
    },
}

/// Contextual inputs required to plan how a finalized transcript should be dispatched.
#[cfg_attr(not(test), allow(dead_code))]
pub struct VoiceDispatchContext<'a> {
    pub settings: &'a VoiceSettings,
    pub inline_permissions: &'a [PendingPermissionInfo],
    pub question_drafts: &'a HashMap<String, QuestionWizardDraft>,
    pub allow_dictation: bool,
    pub is_new_session: bool,
}

fn extract_questions_from_permission(perm: &PendingPermissionInfo) -> Vec<AskQuestionItem> {
    if !perm.questions.is_empty() {
        perm.questions.clone()
    } else {
        parse_ask_question_items_from_json(&perm.args_json)
    }
}

fn is_step_answered(draft: Option<&QuestionWizardDraft>, step_index: usize) -> bool {
    let Some(draft) = draft else {
        return false;
    };
    let has_selected = draft
        .selected_options
        .get(&step_index)
        .is_some_and(|opts| opts.iter().any(|opt| !opt.trim().is_empty()));
    let has_custom = draft
        .custom_texts
        .get(&step_index)
        .is_some_and(|text| !text.trim().is_empty());
    has_selected || has_custom
}

/// Plans desktop voice actions for a finalized transcript (1-to-1 with `web/src/lib/voiceDispatch.ts`).
///
/// Safety guarantees:
/// - When `ctx.is_new_session` is `true`, strictly returns dictation only with `auto_send: false`.
/// - When multiple permissions are pending, short commands emit `MULTI_PERMISSION_VOICE_HINT`.
/// - When `voice_commands` is `false`, commands are ignored and transcript is dictated (or hinted).
#[cfg_attr(not(test), allow(dead_code))]
pub fn plan_voice_transcript_dispatch(
    transcript: &str,
    ctx: &VoiceDispatchContext<'_>,
) -> Vec<DesktopVoiceAction> {
    let cleaned = transcript.trim();
    if cleaned.is_empty() {
        return Vec::new();
    }

    if ctx.is_new_session {
        return vec![DesktopVoiceAction::DictatePrompt {
            text: cleaned.to_string(),
            auto_send: false,
        }];
    }

    if !ctx.settings.voice_commands {
        return if ctx.allow_dictation {
            vec![DesktopVoiceAction::DictatePrompt {
                text: cleaned.to_string(),
                auto_send: ctx.settings.auto_send,
            }]
        } else {
            vec![DesktopVoiceAction::SetStatusHint(
                VOICE_COMMANDS_DISABLED_HINT.to_string(),
            )]
        };
    }

    let question_step_index = if let [sole_perm] = ctx.inline_permissions {
        ctx.question_drafts
            .get(&sole_perm.id)
            .map_or(0, |draft| draft.step_index)
    } else {
        0
    };

    let lang = ctx.settings.lang;
    let cmd = parse_voice_command(cleaned, ctx.inline_permissions, question_step_index);

    match cmd {
        VoiceCommandResult::StopSpeaking => vec![DesktopVoiceAction::StopSpeaking],
        VoiceCommandResult::Replay => vec![DesktopVoiceAction::Replay],
        VoiceCommandResult::AmbiguousPermission { .. } => {
            vec![DesktopVoiceAction::SetStatusHint(
                MULTI_PERMISSION_VOICE_HINT.to_string(),
            )]
        }
        VoiceCommandResult::ApprovePermission { permission_id } => {
            let confirmation =
                build_command_confirmation(VoiceConfirmationKind::Approved, lang, None, false);
            vec![DesktopVoiceAction::DecidePermission {
                permission_id,
                allow: true,
                confirmation,
            }]
        }
        VoiceCommandResult::DenyPermission { permission_id } => {
            let confirmation =
                build_command_confirmation(VoiceConfirmationKind::Denied, lang, None, false);
            vec![DesktopVoiceAction::DecidePermission {
                permission_id,
                allow: false,
                confirmation,
            }]
        }
        VoiceCommandResult::SelectOption {
            permission_id,
            option_index,
        } => {
            let Some(perm) = ctx
                .inline_permissions
                .iter()
                .find(|p| p.id == permission_id)
            else {
                return Vec::new();
            };
            let questions = extract_questions_from_permission(perm);
            let Some(first_question) = questions.first() else {
                return Vec::new();
            };
            let total = questions.len();
            let draft = ctx.question_drafts.get(&perm.id);
            let step_index = draft
                .map_or(0, |d| d.step_index)
                .min(total.saturating_sub(1));
            let current_q = questions.get(step_index).unwrap_or(first_question);
            let Some(opt) = current_q.options.get(option_index) else {
                return Vec::new();
            };

            let is_last = step_index >= total.saturating_sub(1);
            let already_selected = draft
                .and_then(|d| d.selected_options.get(&step_index))
                .is_some_and(|opts| opts.contains(opt));
            let option_number = Some(option_index.saturating_add(1));

            if !current_q.is_multi_select && ctx.settings.auto_send {
                if is_last {
                    let confirmation = build_command_confirmation(
                        VoiceConfirmationKind::Submitted,
                        lang,
                        option_number,
                        false,
                    );
                    vec![DesktopVoiceAction::SubmitQuestionWithOption {
                        permission_id,
                        option: opt.clone(),
                        already_selected,
                        confirmation,
                    }]
                } else {
                    let confirmation = build_command_confirmation(
                        VoiceConfirmationKind::SelectedOption,
                        lang,
                        option_number,
                        false,
                    );
                    vec![DesktopVoiceAction::AdvanceQuestionWithOption {
                        permission_id,
                        option: opt.clone(),
                        already_selected,
                        confirmation,
                    }]
                }
            } else {
                let confirmation = build_command_confirmation(
                    VoiceConfirmationKind::SelectedOption,
                    lang,
                    option_number,
                    true,
                );
                vec![DesktopVoiceAction::ToggleQuestionOption {
                    permission_id,
                    option: opt.clone(),
                    confirmation,
                    auto_listen_after: true,
                }]
            }
        }
        VoiceCommandResult::CustomAnswer {
            permission_id,
            text,
        } => {
            let Some(perm) = ctx
                .inline_permissions
                .iter()
                .find(|p| p.id == permission_id)
            else {
                return Vec::new();
            };
            let questions = extract_questions_from_permission(perm);
            let total = questions.len().max(1);
            let draft = ctx.question_drafts.get(&perm.id);
            let step_index = draft
                .map_or(0, |d| d.step_index)
                .min(total.saturating_sub(1));
            let is_last = step_index >= total.saturating_sub(1);

            if ctx.settings.auto_send {
                if is_last {
                    let confirmation = build_command_confirmation(
                        VoiceConfirmationKind::Submitted,
                        lang,
                        None,
                        false,
                    );
                    vec![DesktopVoiceAction::SubmitQuestionWithCustomText {
                        permission_id,
                        text,
                        confirmation,
                    }]
                } else {
                    let confirmation = build_command_confirmation(
                        VoiceConfirmationKind::CustomAnswer,
                        lang,
                        None,
                        false,
                    );
                    vec![DesktopVoiceAction::AdvanceQuestionWithCustomText {
                        permission_id,
                        text,
                        confirmation,
                    }]
                }
            } else {
                let confirmation = build_command_confirmation(
                    VoiceConfirmationKind::CustomAnswer,
                    lang,
                    None,
                    true,
                );
                vec![DesktopVoiceAction::SetQuestionCustomText {
                    permission_id,
                    text,
                    confirmation,
                    auto_listen_after: true,
                }]
            }
        }
        VoiceCommandResult::SubmitQuestion { permission_id } => {
            let Some(perm) = ctx
                .inline_permissions
                .iter()
                .find(|p| p.id == permission_id)
            else {
                return Vec::new();
            };
            let questions = extract_questions_from_permission(perm);
            let total = questions.len().max(1);
            let draft = ctx.question_drafts.get(&perm.id);
            let step_index = draft
                .map_or(0, |d| d.step_index)
                .min(total.saturating_sub(1));

            if !is_step_answered(draft, step_index) {
                return vec![DesktopVoiceAction::SetStatusHint(
                    QUESTION_UNANSWERED_HINT.to_string(),
                )];
            }

            if step_index >= total.saturating_sub(1) {
                let confirmation =
                    build_command_confirmation(VoiceConfirmationKind::Submitted, lang, None, false);
                vec![DesktopVoiceAction::SubmitQuestion {
                    permission_id,
                    confirmation,
                }]
            } else {
                vec![DesktopVoiceAction::AdvanceQuestion { permission_id }]
            }
        }
        VoiceCommandResult::DictatePrompt { text } => {
            if ctx.allow_dictation {
                vec![DesktopVoiceAction::DictatePrompt {
                    text,
                    auto_send: ctx.settings.auto_send,
                }]
            } else {
                vec![DesktopVoiceAction::SetStatusHint(
                    SUBAGENT_NO_DICTATION_HINT.to_string(),
                )]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::questions::AskQuestionItem;
    use agent_desk_core::voice::settings::VoiceLang;

    fn settings_en(auto_send: bool, voice_commands: bool) -> VoiceSettings {
        VoiceSettings {
            enabled: true,
            auto_send,
            voice_commands,
            lang: VoiceLang::EnUs,
            ..VoiceSettings::default()
        }
    }

    fn tool_perm(id: &str) -> PendingPermissionInfo {
        PendingPermissionInfo {
            id: id.to_string(),
            session_id: "s1".to_string(),
            tool_name: "run_command".to_string(),
            summary: "Run cargo test".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 0,
            questions: vec![],
            parent_session_id: None,
            subagent_name: None,
        }
    }

    fn question_perm(id: &str, steps: Vec<AskQuestionItem>) -> PendingPermissionInfo {
        PendingPermissionInfo {
            id: id.to_string(),
            session_id: "s1".to_string(),
            tool_name: "ask_question".to_string(),
            summary: "Question".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 0,
            questions: steps,
            parent_session_id: None,
            subagent_name: None,
        }
    }

    #[test]
    fn voice_append_transcript_handles_whitespace_and_empty_inputs() {
        assert_eq!(
            append_transcript_to_prompt("", "  hello world  "),
            "hello world"
        );
        assert_eq!(append_transcript_to_prompt("   ", "hello"), "hello");
        assert_eq!(append_transcript_to_prompt("fix", "the bug"), "fix the bug");
        assert_eq!(
            append_transcript_to_prompt("fix ", "the bug"),
            "fix the bug"
        );
        assert_eq!(
            append_transcript_to_prompt("line 1\n", "line 2"),
            "line 1\nline 2"
        );
        assert_eq!(append_transcript_to_prompt("keep me", "   "), "keep me");
    }

    #[test]
    fn voice_dispatch_blank_transcript_returns_empty() {
        let settings = settings_en(true, true);
        let drafts = HashMap::new();
        let ctx = VoiceDispatchContext {
            settings: &settings,
            inline_permissions: &[],
            question_drafts: &drafts,
            allow_dictation: true,
            is_new_session: false,
        };
        assert!(plan_voice_transcript_dispatch("   ", &ctx).is_empty());
    }

    #[test]
    fn voice_dispatch_new_session_always_dictates_without_auto_send_or_commands() {
        let settings = settings_en(true, true);
        let perms = vec![tool_perm("p1")];
        let drafts = HashMap::new();
        let ctx = VoiceDispatchContext {
            settings: &settings,
            inline_permissions: &perms,
            question_drafts: &drafts,
            allow_dictation: false,
            is_new_session: true,
        };

        for phrase in ["approve", "skip", "stop speaking", "repeat", "build a CLI"] {
            assert_eq!(
                plan_voice_transcript_dispatch(phrase, &ctx),
                vec![DesktopVoiceAction::DictatePrompt {
                    text: phrase.to_string(),
                    auto_send: false,
                }],
                "new session must strictly dictate '{phrase}' without auto_send"
            );
        }

        assert!(plan_voice_transcript_dispatch("   ", &ctx).is_empty());
    }

    #[test]
    fn voice_dispatch_commands_disabled_dictates_or_hints() {
        let settings = settings_en(true, false);
        let perms = vec![tool_perm("p1")];
        let drafts = HashMap::new();

        let dictate_ctx = VoiceDispatchContext {
            settings: &settings,
            inline_permissions: &perms,
            question_drafts: &drafts,
            allow_dictation: true,
            is_new_session: false,
        };
        assert_eq!(
            plan_voice_transcript_dispatch("approve", &dictate_ctx),
            vec![DesktopVoiceAction::DictatePrompt {
                text: "approve".to_string(),
                auto_send: true,
            }]
        );

        let no_dictate_ctx = VoiceDispatchContext {
            settings: &settings,
            inline_permissions: &perms,
            question_drafts: &drafts,
            allow_dictation: false,
            is_new_session: false,
        };
        assert_eq!(
            plan_voice_transcript_dispatch("approve", &no_dictate_ctx),
            vec![DesktopVoiceAction::SetStatusHint(
                VOICE_COMMANDS_DISABLED_HINT.to_string()
            )]
        );
    }

    #[test]
    fn voice_dispatch_global_playback_and_multi_permission_guard() {
        let settings = settings_en(false, true);
        let drafts = HashMap::new();

        let empty_ctx = VoiceDispatchContext {
            settings: &settings,
            inline_permissions: &[],
            question_drafts: &drafts,
            allow_dictation: true,
            is_new_session: false,
        };
        assert_eq!(
            plan_voice_transcript_dispatch("stop speaking", &empty_ctx),
            vec![DesktopVoiceAction::StopSpeaking]
        );
        assert_eq!(
            plan_voice_transcript_dispatch("repeat", &empty_ctx),
            vec![DesktopVoiceAction::Replay]
        );

        let multi_perms = vec![tool_perm("p1"), tool_perm("p2")];
        let multi_ctx = VoiceDispatchContext {
            settings: &settings,
            inline_permissions: &multi_perms,
            question_drafts: &drafts,
            allow_dictation: true,
            is_new_session: false,
        };
        assert_eq!(
            plan_voice_transcript_dispatch("approve", &multi_ctx),
            vec![DesktopVoiceAction::SetStatusHint(
                MULTI_PERMISSION_VOICE_HINT.to_string()
            )]
        );
        assert_eq!(
            plan_voice_transcript_dispatch("skip", &multi_ctx),
            vec![DesktopVoiceAction::SetStatusHint(
                MULTI_PERMISSION_VOICE_HINT.to_string()
            )]
        );
        assert_eq!(
            plan_voice_transcript_dispatch("please refactor this helper function", &multi_ctx),
            vec![DesktopVoiceAction::DictatePrompt {
                text: "please refactor this helper function".to_string(),
                auto_send: false,
            }]
        );
    }

    #[test]
    fn voice_dispatch_single_tool_approve_deny_and_dictate() {
        let settings = settings_en(true, true);
        let perms = vec![tool_perm("p1")];
        let drafts = HashMap::new();
        let ctx = VoiceDispatchContext {
            settings: &settings,
            inline_permissions: &perms,
            question_drafts: &drafts,
            allow_dictation: true,
            is_new_session: false,
        };

        assert_eq!(
            plan_voice_transcript_dispatch("approve", &ctx),
            vec![DesktopVoiceAction::DecidePermission {
                permission_id: "p1".to_string(),
                allow: true,
                confirmation: "Approved.".to_string(),
            }]
        );
        assert_eq!(
            plan_voice_transcript_dispatch("skip", &ctx),
            vec![DesktopVoiceAction::DecidePermission {
                permission_id: "p1".to_string(),
                allow: false,
                confirmation: "Skipped.".to_string(),
            }]
        );
        assert_eq!(
            plan_voice_transcript_dispatch("ok wait please check the diff first", &ctx),
            vec![DesktopVoiceAction::DictatePrompt {
                text: "ok wait please check the diff first".to_string(),
                auto_send: true,
            }]
        );

        let subagent_ctx = VoiceDispatchContext {
            allow_dictation: false,
            ..ctx
        };
        assert_eq!(
            plan_voice_transcript_dispatch("ok wait please check the diff first", &subagent_ctx),
            vec![DesktopVoiceAction::SetStatusHint(
                SUBAGENT_NO_DICTATION_HINT.to_string()
            )]
        );
    }

    #[test]
    fn voice_dispatch_question_select_option_single_auto_send_multi_and_manual() {
        let two_step = vec![
            AskQuestionItem {
                question: "Step 1?".to_string(),
                options: vec!["Alpha".to_string(), "(Recommended) Beta".to_string()],
                is_multi_select: false,
            },
            AskQuestionItem {
                question: "Step 2?".to_string(),
                options: vec!["Gamma".to_string(), "Delta".to_string()],
                is_multi_select: false,
            },
        ];
        let perms = vec![question_perm("q1", two_step)];
        let auto_settings = settings_en(true, true);
        let manual_settings = settings_en(false, true);

        // Step 0 with auto_send -> AdvanceQuestionWithOption
        let drafts = HashMap::new();
        let ctx_step0 = VoiceDispatchContext {
            settings: &auto_settings,
            inline_permissions: &perms,
            question_drafts: &drafts,
            allow_dictation: true,
            is_new_session: false,
        };
        assert_eq!(
            plan_voice_transcript_dispatch("recommended", &ctx_step0),
            vec![DesktopVoiceAction::AdvanceQuestionWithOption {
                permission_id: "q1".to_string(),
                option: "(Recommended) Beta".to_string(),
                already_selected: false,
                confirmation: "Selected option 2.".to_string(),
            }]
        );

        // Step 1 (last step) with auto_send and already selected -> SubmitQuestionWithOption
        let mut drafts_step1 = HashMap::new();
        let mut selected = HashMap::new();
        selected.insert(1, vec!["Gamma".to_string()]);
        drafts_step1.insert(
            "q1".to_string(),
            QuestionWizardDraft {
                step_index: 1,
                selected_options: selected,
                custom_texts: HashMap::new(),
            },
        );
        let ctx_step1 = VoiceDispatchContext {
            settings: &auto_settings,
            inline_permissions: &perms,
            question_drafts: &drafts_step1,
            allow_dictation: true,
            is_new_session: false,
        };
        assert_eq!(
            plan_voice_transcript_dispatch("choose 1", &ctx_step1),
            vec![DesktopVoiceAction::SubmitQuestionWithOption {
                permission_id: "q1".to_string(),
                option: "Gamma".to_string(),
                already_selected: true,
                confirmation: "Submitted.".to_string(),
            }]
        );

        // Manual mode (!auto_send) -> ToggleQuestionOption with auto_listen_after = true
        let ctx_manual = VoiceDispatchContext {
            settings: &manual_settings,
            inline_permissions: &perms,
            question_drafts: &drafts,
            allow_dictation: true,
            is_new_session: false,
        };
        assert_eq!(
            plan_voice_transcript_dispatch("choose 1", &ctx_manual),
            vec![DesktopVoiceAction::ToggleQuestionOption {
                permission_id: "q1".to_string(),
                option: "Alpha".to_string(),
                confirmation: "Selected option 1. Say submit to confirm.".to_string(),
                auto_listen_after: true,
            }]
        );

        // Multi-select even with auto_send = true -> ToggleQuestionOption with auto_listen_after = true
        let multi_perm = vec![question_perm(
            "q-multi",
            vec![AskQuestionItem {
                question: "Pick any?".to_string(),
                options: vec!["One".to_string(), "Two".to_string()],
                is_multi_select: true,
            }],
        )];
        let ctx_multi = VoiceDispatchContext {
            settings: &auto_settings,
            inline_permissions: &multi_perm,
            question_drafts: &drafts,
            allow_dictation: true,
            is_new_session: false,
        };
        assert_eq!(
            plan_voice_transcript_dispatch("option 2", &ctx_multi),
            vec![DesktopVoiceAction::ToggleQuestionOption {
                permission_id: "q-multi".to_string(),
                option: "Two".to_string(),
                confirmation: "Selected option 2. Say submit to confirm.".to_string(),
                auto_listen_after: true,
            }]
        );
    }

    #[test]
    fn voice_dispatch_question_custom_answer_and_submit_branches() {
        let two_step = vec![
            AskQuestionItem {
                question: "Step 1?".to_string(),
                options: vec!["A".to_string()],
                is_multi_select: false,
            },
            AskQuestionItem {
                question: "Step 2?".to_string(),
                options: vec!["B".to_string()],
                is_multi_select: false,
            },
        ];
        let perms = vec![question_perm("q1", two_step)];
        let auto_settings = settings_en(true, true);
        let manual_settings = settings_en(false, true);
        let empty_drafts = HashMap::new();

        // Custom answer step 0 + auto_send -> AdvanceQuestionWithCustomText
        let ctx_auto_0 = VoiceDispatchContext {
            settings: &auto_settings,
            inline_permissions: &perms,
            question_drafts: &empty_drafts,
            allow_dictation: true,
            is_new_session: false,
        };
        assert_eq!(
            plan_voice_transcript_dispatch("use sqlite wal mode", &ctx_auto_0),
            vec![DesktopVoiceAction::AdvanceQuestionWithCustomText {
                permission_id: "q1".to_string(),
                text: "use sqlite wal mode".to_string(),
                confirmation: "Filled custom answer.".to_string(),
            }]
        );

        // Custom answer manual mode -> SetQuestionCustomText + auto_listen_after = true
        let ctx_manual = VoiceDispatchContext {
            settings: &manual_settings,
            inline_permissions: &perms,
            question_drafts: &empty_drafts,
            allow_dictation: true,
            is_new_session: false,
        };
        assert_eq!(
            plan_voice_transcript_dispatch("use sqlite wal mode", &ctx_manual),
            vec![DesktopVoiceAction::SetQuestionCustomText {
                permission_id: "q1".to_string(),
                text: "use sqlite wal mode".to_string(),
                confirmation: "Filled custom answer. Say submit to confirm.".to_string(),
                auto_listen_after: true,
            }]
        );

        // Submit unanswered step -> SetStatusHint
        assert_eq!(
            plan_voice_transcript_dispatch("submit", &ctx_manual),
            vec![DesktopVoiceAction::SetStatusHint(
                QUESTION_UNANSWERED_HINT.to_string()
            )]
        );

        // Submit answered step 0 -> AdvanceQuestion
        let mut drafts_0 = HashMap::new();
        let mut custom = HashMap::new();
        custom.insert(0, "my answer".to_string());
        drafts_0.insert(
            "q1".to_string(),
            QuestionWizardDraft {
                step_index: 0,
                selected_options: HashMap::new(),
                custom_texts: custom,
            },
        );
        let ctx_answered_0 = VoiceDispatchContext {
            settings: &manual_settings,
            inline_permissions: &perms,
            question_drafts: &drafts_0,
            allow_dictation: true,
            is_new_session: false,
        };
        assert_eq!(
            plan_voice_transcript_dispatch("next", &ctx_answered_0),
            vec![DesktopVoiceAction::AdvanceQuestion {
                permission_id: "q1".to_string(),
            }]
        );

        // Submit answered last step -> SubmitQuestion; custom answer last step + auto_send -> SubmitQuestionWithCustomText
        let mut drafts_1 = HashMap::new();
        let mut opts_1 = HashMap::new();
        opts_1.insert(1, vec!["B".to_string()]);
        drafts_1.insert(
            "q1".to_string(),
            QuestionWizardDraft {
                step_index: 1,
                selected_options: opts_1,
                custom_texts: HashMap::new(),
            },
        );
        let ctx_answered_1 = VoiceDispatchContext {
            settings: &auto_settings,
            inline_permissions: &perms,
            question_drafts: &drafts_1,
            allow_dictation: true,
            is_new_session: false,
        };
        assert_eq!(
            plan_voice_transcript_dispatch("submit", &ctx_answered_1),
            vec![DesktopVoiceAction::SubmitQuestion {
                permission_id: "q1".to_string(),
                confirmation: "Submitted.".to_string(),
            }]
        );
        assert_eq!(
            plan_voice_transcript_dispatch("custom final reply", &ctx_answered_1),
            vec![DesktopVoiceAction::SubmitQuestionWithCustomText {
                permission_id: "q1".to_string(),
                text: "custom final reply".to_string(),
                confirmation: "Submitted.".to_string(),
            }]
        );
    }

    #[test]
    fn voice_dispatch_vietnamese_confirmation_uses_settings_lang() {
        let settings = VoiceSettings {
            enabled: true,
            auto_send: false,
            voice_commands: true,
            lang: VoiceLang::ViVn,
            ..VoiceSettings::default()
        };
        let perms = vec![tool_perm("p1")];
        let drafts = HashMap::new();
        let ctx = VoiceDispatchContext {
            settings: &settings,
            inline_permissions: &perms,
            question_drafts: &drafts,
            allow_dictation: true,
            is_new_session: false,
        };
        assert_eq!(
            plan_voice_transcript_dispatch("duyệt", &ctx),
            vec![DesktopVoiceAction::DecidePermission {
                permission_id: "p1".to_string(),
                allow: true,
                confirmation: "Đã duyệt.".to_string(),
            }]
        );
    }
}
