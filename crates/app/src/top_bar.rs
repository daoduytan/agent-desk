//! Pure model and GPUI rendering for the full-width top bar and Tools dropdown.

use crate::icons::IconName;
use crate::state::ChatViewMode;

/// Identifiers for the three tools exposed in the top-bar dropdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolMenuId {
    Workflows,
    PullRequests,
    Extensions,
}

impl ToolMenuId {
    pub fn view_mode(self) -> ChatViewMode {
        match self {
            Self::Workflows => ChatViewMode::Workflows,
            Self::PullRequests => ChatViewMode::PullRequests,
            Self::Extensions => ChatViewMode::Extensions,
        }
    }
}

/// Visual tone for the status dot on a tool item or the dropdown trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolDotKind {
    None,
    Muted,
    Positive,
    Amber,
}

/// One row inside the top-bar Tools dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolMenuItem {
    pub id: ToolMenuId,
    pub label: &'static str,
    pub icon: IconName,
    pub active: bool,
    pub dot: ToolDotKind,
    pub count_label: Option<String>,
}

/// Pure inputs needed to compute the top-bar Tools trigger and menu rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopBarToolsInput {
    pub chat_view_mode: ChatViewMode,
    pub workflows_offline: bool,
    pub active_workflow_runs: usize,
    pub has_waiting_checkpoint: bool,
    pub open_pr_count: usize,
}

/// Computed state for the top-bar Tools trigger and dropdown menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopBarToolsModel {
    pub trigger_label: &'static str,
    pub trigger_icon: IconName,
    pub trigger_active: bool,
    pub aggregate_dot: ToolDotKind,
    pub items: [ToolMenuItem; 3],
}

/// Formats open PR/MR count for compact badges; hides `0` and caps above `99`.
pub fn format_pr_badge(count: usize) -> Option<String> {
    if count == 0 {
        None
    } else if count > 99 {
        Some("99+".to_string())
    } else {
        Some(count.to_string())
    }
}

/// Builds the top-bar Tools dropdown model from current workspace flags.
pub fn build_top_bar_tools_model(input: TopBarToolsInput) -> TopBarToolsModel {
    let wf_dot = if input.has_waiting_checkpoint {
        ToolDotKind::Amber
    } else if input.workflows_offline {
        ToolDotKind::Muted
    } else if input.active_workflow_runs > 0 {
        ToolDotKind::Positive
    } else {
        ToolDotKind::None
    };

    let wf_active = input.chat_view_mode == ChatViewMode::Workflows;
    let pr_active = input.chat_view_mode == ChatViewMode::PullRequests;
    let ext_active = input.chat_view_mode == ChatViewMode::Extensions;

    let (trigger_label, trigger_icon, trigger_active) = if wf_active {
        ("Workflows", IconName::Workflow, true)
    } else if pr_active {
        ("PR / MR", IconName::GitPullRequest, true)
    } else if ext_active {
        ("Extensions", IconName::Blocks, true)
    } else {
        ("Tools", IconName::Layers, false)
    };

    TopBarToolsModel {
        trigger_label,
        trigger_icon,
        trigger_active,
        aggregate_dot: wf_dot,
        items: [
            ToolMenuItem {
                id: ToolMenuId::Workflows,
                label: "Workflows",
                icon: IconName::Workflow,
                active: wf_active,
                dot: wf_dot,
                count_label: (input.active_workflow_runs > 0)
                    .then(|| input.active_workflow_runs.to_string()),
            },
            ToolMenuItem {
                id: ToolMenuId::PullRequests,
                label: "PR / MR",
                icon: IconName::GitPullRequest,
                active: pr_active,
                dot: ToolDotKind::None,
                count_label: format_pr_badge(input.open_pr_count),
            },
            ToolMenuItem {
                id: ToolMenuId::Extensions,
                label: "Extensions",
                icon: IconName::Blocks,
                active: ext_active,
                dot: ToolDotKind::None,
                count_label: None,
            },
        ],
    }
}

/// Computes the destination view mode when clicking a dropdown item.
/// Clicking the currently active tool toggles back to `ChatViewMode::Chat`.
pub fn resolve_tool_click(current: ChatViewMode, target: ToolMenuId) -> ChatViewMode {
    let dest = target.view_mode();
    if current == dest {
        ChatViewMode::Chat
    } else {
        dest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_pr_badge_hides_zero_and_caps_at_99_plus() {
        assert_eq!(format_pr_badge(0), None);
        assert_eq!(format_pr_badge(1), Some("1".to_string()));
        assert_eq!(format_pr_badge(99), Some("99".to_string()));
        assert_eq!(format_pr_badge(100), Some("99+".to_string()));
    }

    #[test]
    fn build_model_defaults_to_idle_tools_trigger_and_three_items() {
        let model = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::Chat,
            workflows_offline: false,
            active_workflow_runs: 0,
            has_waiting_checkpoint: false,
            open_pr_count: 0,
        });
        assert_eq!(model.trigger_label, "Tools");
        assert_eq!(model.trigger_icon, IconName::Layers);
        assert!(!model.trigger_active);
        assert_eq!(model.aggregate_dot, ToolDotKind::None);
        assert_eq!(model.items.len(), 3);
        assert_eq!(model.items[0].id, ToolMenuId::Workflows);
        assert_eq!(model.items[1].id, ToolMenuId::PullRequests);
        assert_eq!(model.items[2].id, ToolMenuId::Extensions);
        assert!(model.items.iter().all(|item| !item.active));
        assert!(model.items.iter().all(|item| item.count_label.is_none()));
    }

    #[test]
    fn build_model_prioritizes_waiting_checkpoint_over_offline_and_active() {
        let waiting = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::Workflows,
            workflows_offline: true,
            active_workflow_runs: 2,
            has_waiting_checkpoint: true,
            open_pr_count: 150,
        });
        assert_eq!(waiting.trigger_label, "Workflows");
        assert_eq!(waiting.trigger_icon, IconName::Workflow);
        assert!(waiting.trigger_active);
        assert_eq!(waiting.aggregate_dot, ToolDotKind::Amber);
        assert_eq!(waiting.items[0].dot, ToolDotKind::Amber);
        assert_eq!(waiting.items[0].count_label.as_deref(), Some("2"));
        assert!(waiting.items[0].active);
        assert_eq!(waiting.items[1].count_label.as_deref(), Some("99+"));

        let offline = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::Chat,
            workflows_offline: true,
            active_workflow_runs: 0,
            has_waiting_checkpoint: false,
            open_pr_count: 0,
        });
        assert_eq!(offline.aggregate_dot, ToolDotKind::Muted);
        assert_eq!(offline.items[0].dot, ToolDotKind::Muted);

        let running = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::PullRequests,
            workflows_offline: false,
            active_workflow_runs: 3,
            has_waiting_checkpoint: false,
            open_pr_count: 4,
        });
        assert_eq!(running.trigger_label, "PR / MR");
        assert_eq!(running.trigger_icon, IconName::GitPullRequest);
        assert!(running.trigger_active);
        assert_eq!(running.aggregate_dot, ToolDotKind::Positive);
        assert_eq!(running.items[0].dot, ToolDotKind::Positive);
        assert_eq!(running.items[1].count_label.as_deref(), Some("4"));
        assert!(running.items[1].active);
    }

    #[test]
    fn resolve_tool_click_toggles_active_tool_back_to_chat() {
        assert_eq!(
            resolve_tool_click(ChatViewMode::Chat, ToolMenuId::Workflows),
            ChatViewMode::Workflows
        );
        assert_eq!(
            resolve_tool_click(ChatViewMode::Workflows, ToolMenuId::Workflows),
            ChatViewMode::Chat
        );
        assert_eq!(
            resolve_tool_click(ChatViewMode::Workflows, ToolMenuId::Extensions),
            ChatViewMode::Extensions
        );
        assert_eq!(
            resolve_tool_click(ChatViewMode::Extensions, ToolMenuId::Extensions),
            ChatViewMode::Chat
        );
        assert_eq!(
            resolve_tool_click(ChatViewMode::PullRequests, ToolMenuId::PullRequests),
            ChatViewMode::Chat
        );
    }
}
