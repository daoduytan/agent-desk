use crate::models::AgentType;
use crate::worktree::ConflictSummary;

use super::{AutonomyLevel, ExecutionPolicy, SupervisorEventKind};

/// Categorized failure condition evaluated by the workflow supervisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailureReason {
    Transient,
    QuotaOrRepeatedFailure,
    VerificationFailed,
    MergeConflict(ConflictSummary),
    ScopeViolation,
}

/// Snapshot of failure context for a single step evaluated by [`decide_supervisor_action`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureContext {
    pub step_id: String,
    pub reason: FailureReason,
    pub attempts_used: usize,
    pub fix_steps_used: usize,
    pub current_agent: Option<AgentType>,
    pub tried_agents: Vec<AgentType>,
    pub step_fallbacks: Vec<AgentType>,
}

/// Deterministic recovery action chosen by the workflow supervisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorDecision {
    Retry,
    FallbackAgent(AgentType),
    InjectFixStep { reason: String },
    AutoResolveConflict { files: Vec<String> },
    PauseForUser { reason: String },
}

impl SupervisorDecision {
    /// Maps this decision to the corresponding persisted [`SupervisorEventKind`].
    pub fn event_kind(&self) -> SupervisorEventKind {
        match self {
            Self::Retry => SupervisorEventKind::Retry,
            Self::FallbackAgent(_) => SupervisorEventKind::FallbackAgent,
            Self::InjectFixStep { .. } => SupervisorEventKind::InjectFixStep,
            Self::AutoResolveConflict { .. } => SupervisorEventKind::AutoResolveConflict,
            Self::PauseForUser { .. } => SupervisorEventKind::PauseForUser,
        }
    }
}

/// Selects the next untried fallback agent, checking `step_fallbacks` before `policy_fallbacks`.
pub fn next_fallback_agent(
    step_fallbacks: &[AgentType],
    policy_fallbacks: &[AgentType],
    current: Option<AgentType>,
    tried: &[AgentType],
) -> Option<AgentType> {
    step_fallbacks
        .iter()
        .chain(policy_fallbacks.iter())
        .find(|candidate| {
            current.as_ref() != Some(*candidate) && !tried.iter().any(|seen| seen == *candidate)
        })
        .cloned()
}

/// Computes the deterministic supervisor action for a failed or conflicted workflow step.
pub fn decide_supervisor_action(
    policy: &ExecutionPolicy,
    ctx: &FailureContext,
) -> SupervisorDecision {
    let (max_retries, max_fix_steps) = effective_caps(policy);

    match &ctx.reason {
        FailureReason::ScopeViolation => SupervisorDecision::PauseForUser {
            reason: format!(
                "Step '{}' encountered a scope violation and requires user review",
                ctx.step_id
            ),
        },
        FailureReason::Transient => {
            if ctx.attempts_used < max_retries {
                return SupervisorDecision::Retry;
            }
            if policy.autonomy_level == AutonomyLevel::Conservative {
                return SupervisorDecision::PauseForUser {
                    reason: format!(
                        "Step '{}' exceeded max retries ({max_retries}) under conservative autonomy",
                        ctx.step_id
                    ),
                };
            }
            fallback_or_pause(
                policy,
                ctx,
                format!(
                    "Step '{}' exceeded max retries ({max_retries}) with no remaining fallback agents",
                    ctx.step_id
                ),
            )
        }
        FailureReason::QuotaOrRepeatedFailure => {
            if policy.autonomy_level == AutonomyLevel::Conservative {
                return SupervisorDecision::PauseForUser {
                    reason: format!(
                        "Step '{}' hit quota or repeated failure under conservative autonomy",
                        ctx.step_id
                    ),
                };
            }
            fallback_or_pause(
                policy,
                ctx,
                format!(
                    "Step '{}' exhausted all fallback agents after quota or repeated failure",
                    ctx.step_id
                ),
            )
        }
        FailureReason::VerificationFailed => {
            if policy.autonomy_level == AutonomyLevel::Conservative {
                return SupervisorDecision::PauseForUser {
                    reason: format!(
                        "Step '{}' failed verification under conservative autonomy",
                        ctx.step_id
                    ),
                };
            }
            if ctx.fix_steps_used < max_fix_steps {
                SupervisorDecision::InjectFixStep {
                    reason: format!(
                        "Step '{}' failed verification; injecting local fix step ({}/{max_fix_steps})",
                        ctx.step_id,
                        ctx.fix_steps_used.saturating_add(1)
                    ),
                }
            } else {
                SupervisorDecision::PauseForUser {
                    reason: format!(
                        "Step '{}' reached max fix steps ({max_fix_steps})",
                        ctx.step_id
                    ),
                }
            }
        }
        FailureReason::MergeConflict(summary) => {
            if can_auto_resolve_conflict(policy, summary) {
                SupervisorDecision::AutoResolveConflict {
                    files: summary.files.clone(),
                }
            } else {
                SupervisorDecision::PauseForUser {
                    reason: format!(
                        "Step '{}' hit a merge conflict requiring manual resolution",
                        ctx.step_id
                    ),
                }
            }
        }
    }
}

fn effective_caps(policy: &ExecutionPolicy) -> (usize, usize) {
    match policy.autonomy_level {
        AutonomyLevel::Conservative | AutonomyLevel::Bounded => {
            (policy.max_retries_per_step, policy.max_fix_steps)
        }
        AutonomyLevel::High => (
            policy.max_retries_per_step.saturating_mul(2),
            policy.max_fix_steps.saturating_mul(2),
        ),
    }
}

fn can_auto_resolve_conflict(policy: &ExecutionPolicy, summary: &ConflictSummary) -> bool {
    if !policy.allow_auto_resolve_minor_conflicts {
        return false;
    }
    match policy.autonomy_level {
        AutonomyLevel::Conservative => false,
        AutonomyLevel::Bounded => summary.is_minor(),
        AutonomyLevel::High => {
            !summary.files.is_empty() && !summary.has_binary && !summary.has_delete_modify
        }
    }
}

fn fallback_or_pause(
    policy: &ExecutionPolicy,
    ctx: &FailureContext,
    pause_reason: String,
) -> SupervisorDecision {
    match next_fallback_agent(
        &ctx.step_fallbacks,
        &policy.fallback_agents,
        ctx.current_agent.clone(),
        &ctx.tried_agents,
    ) {
        Some(agent) => SupervisorDecision::FallbackAgent(agent),
        None => SupervisorDecision::PauseForUser {
            reason: pause_reason,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_context(reason: FailureReason) -> FailureContext {
        FailureContext {
            step_id: "step-1".to_string(),
            reason,
            attempts_used: 0,
            fix_steps_used: 0,
            current_agent: Some(AgentType::Antigravity),
            tried_agents: Vec::new(),
            step_fallbacks: Vec::new(),
        }
    }

    #[test]
    fn test_conservative_retries_transient_only_and_pauses_otherwise() {
        let policy = ExecutionPolicy {
            autonomy_level: AutonomyLevel::Conservative,
            max_retries_per_step: 2,
            max_fix_steps: 2,
            fallback_agents: vec![AgentType::Codex],
            allow_auto_resolve_minor_conflicts: true,
            ..ExecutionPolicy::default()
        };

        let retry_decision =
            decide_supervisor_action(&policy, &base_context(FailureReason::Transient));
        assert_eq!(retry_decision, SupervisorDecision::Retry);
        assert_eq!(retry_decision.event_kind(), SupervisorEventKind::Retry);

        let exhausted = FailureContext {
            attempts_used: 2,
            step_fallbacks: vec![AgentType::OpenCode],
            ..base_context(FailureReason::Transient)
        };
        let paused = decide_supervisor_action(&policy, &exhausted);
        assert!(matches!(paused, SupervisorDecision::PauseForUser { .. }));
        assert_eq!(paused.event_kind(), SupervisorEventKind::PauseForUser);

        let quota = decide_supervisor_action(
            &policy,
            &FailureContext {
                step_fallbacks: vec![AgentType::OpenCode],
                ..base_context(FailureReason::QuotaOrRepeatedFailure)
            },
        );
        assert!(matches!(quota, SupervisorDecision::PauseForUser { .. }));

        let verify =
            decide_supervisor_action(&policy, &base_context(FailureReason::VerificationFailed));
        assert!(matches!(verify, SupervisorDecision::PauseForUser { .. }));

        let conflict = decide_supervisor_action(
            &policy,
            &base_context(FailureReason::MergeConflict(ConflictSummary {
                files: vec!["src/lib.rs".to_string()],
                has_binary: false,
                has_delete_modify: false,
            })),
        );
        assert!(matches!(conflict, SupervisorDecision::PauseForUser { .. }));

        let scope = decide_supervisor_action(&policy, &base_context(FailureReason::ScopeViolation));
        assert!(matches!(scope, SupervisorDecision::PauseForUser { .. }));
    }

    #[test]
    fn test_bounded_retries_then_falls_back_in_step_then_policy_order() {
        let policy = ExecutionPolicy {
            autonomy_level: AutonomyLevel::Bounded,
            max_retries_per_step: 2,
            fallback_agents: vec![AgentType::Cline, AgentType::Cursor],
            ..ExecutionPolicy::default()
        };

        let mut ctx = FailureContext {
            step_fallbacks: vec![AgentType::OpenCode, AgentType::Codex],
            ..base_context(FailureReason::Transient)
        };
        assert_eq!(
            decide_supervisor_action(&policy, &ctx),
            SupervisorDecision::Retry
        );

        ctx.attempts_used = 1;
        assert_eq!(
            decide_supervisor_action(&policy, &ctx),
            SupervisorDecision::Retry
        );

        ctx.attempts_used = 2;
        let first_fb = decide_supervisor_action(&policy, &ctx);
        assert_eq!(
            first_fb,
            SupervisorDecision::FallbackAgent(AgentType::OpenCode)
        );
        assert_eq!(first_fb.event_kind(), SupervisorEventKind::FallbackAgent);

        ctx.tried_agents.push(AgentType::Antigravity);
        ctx.current_agent = Some(AgentType::OpenCode);
        assert_eq!(
            decide_supervisor_action(&policy, &ctx),
            SupervisorDecision::FallbackAgent(AgentType::Codex)
        );

        ctx.tried_agents.push(AgentType::OpenCode);
        ctx.current_agent = Some(AgentType::Codex);
        assert_eq!(
            decide_supervisor_action(&policy, &ctx),
            SupervisorDecision::FallbackAgent(AgentType::Cline)
        );

        ctx.tried_agents.push(AgentType::Codex);
        ctx.current_agent = Some(AgentType::Cline);
        assert_eq!(
            decide_supervisor_action(&policy, &ctx),
            SupervisorDecision::FallbackAgent(AgentType::Cursor)
        );

        ctx.tried_agents.push(AgentType::Cline);
        ctx.current_agent = Some(AgentType::Cursor);
        assert!(matches!(
            decide_supervisor_action(&policy, &ctx),
            SupervisorDecision::PauseForUser { .. }
        ));

        let quota_ctx = FailureContext {
            step_fallbacks: vec![AgentType::OpenCode],
            ..base_context(FailureReason::QuotaOrRepeatedFailure)
        };
        assert_eq!(
            decide_supervisor_action(&policy, &quota_ctx),
            SupervisorDecision::FallbackAgent(AgentType::OpenCode)
        );
    }

    #[test]
    fn test_bounded_injects_fix_step_until_cap_then_pauses() {
        let policy = ExecutionPolicy {
            autonomy_level: AutonomyLevel::Bounded,
            max_fix_steps: 2,
            ..ExecutionPolicy::default()
        };

        let first = decide_supervisor_action(
            &policy,
            &FailureContext {
                fix_steps_used: 0,
                ..base_context(FailureReason::VerificationFailed)
            },
        );
        assert!(matches!(first, SupervisorDecision::InjectFixStep { .. }));
        assert_eq!(first.event_kind(), SupervisorEventKind::InjectFixStep);

        let second = decide_supervisor_action(
            &policy,
            &FailureContext {
                fix_steps_used: 1,
                ..base_context(FailureReason::VerificationFailed)
            },
        );
        assert!(matches!(second, SupervisorDecision::InjectFixStep { .. }));

        let capped = decide_supervisor_action(
            &policy,
            &FailureContext {
                fix_steps_used: 2,
                ..base_context(FailureReason::VerificationFailed)
            },
        );
        assert!(matches!(capped, SupervisorDecision::PauseForUser { .. }));
    }

    #[test]
    fn test_bounded_auto_resolves_minor_conflict_only_when_allowed() {
        let minor = ConflictSummary {
            files: vec!["src/a.rs".to_string(), "src/b.rs".to_string()],
            has_binary: false,
            has_delete_modify: false,
        };

        let allowed_policy = ExecutionPolicy {
            autonomy_level: AutonomyLevel::Bounded,
            allow_auto_resolve_minor_conflicts: true,
            ..ExecutionPolicy::default()
        };
        let decision = decide_supervisor_action(
            &allowed_policy,
            &base_context(FailureReason::MergeConflict(minor.clone())),
        );
        assert_eq!(
            decision,
            SupervisorDecision::AutoResolveConflict {
                files: vec!["src/a.rs".to_string(), "src/b.rs".to_string()],
            }
        );
        assert_eq!(
            decision.event_kind(),
            SupervisorEventKind::AutoResolveConflict
        );

        let disallowed_policy = ExecutionPolicy {
            autonomy_level: AutonomyLevel::Bounded,
            allow_auto_resolve_minor_conflicts: false,
            ..ExecutionPolicy::default()
        };
        assert!(matches!(
            decide_supervisor_action(
                &disallowed_policy,
                &base_context(FailureReason::MergeConflict(minor)),
            ),
            SupervisorDecision::PauseForUser { .. }
        ));
    }

    #[test]
    fn test_bounded_pauses_on_binary_or_large_conflict() {
        let policy = ExecutionPolicy {
            autonomy_level: AutonomyLevel::Bounded,
            allow_auto_resolve_minor_conflicts: true,
            ..ExecutionPolicy::default()
        };

        let binary = ConflictSummary {
            files: vec!["assets/logo.png".to_string()],
            has_binary: true,
            has_delete_modify: false,
        };
        assert!(matches!(
            decide_supervisor_action(&policy, &base_context(FailureReason::MergeConflict(binary))),
            SupervisorDecision::PauseForUser { .. }
        ));

        let delete_modify = ConflictSummary {
            files: vec!["src/old.rs".to_string()],
            has_binary: false,
            has_delete_modify: true,
        };
        assert!(matches!(
            decide_supervisor_action(
                &policy,
                &base_context(FailureReason::MergeConflict(delete_modify)),
            ),
            SupervisorDecision::PauseForUser { .. }
        ));

        let large = ConflictSummary {
            files: vec![
                "src/1.rs".to_string(),
                "src/2.rs".to_string(),
                "src/3.rs".to_string(),
                "src/4.rs".to_string(),
            ],
            has_binary: false,
            has_delete_modify: false,
        };
        assert!(matches!(
            decide_supervisor_action(&policy, &base_context(FailureReason::MergeConflict(large))),
            SupervisorDecision::PauseForUser { .. }
        ));
    }

    #[test]
    fn test_scope_violation_always_pauses_even_in_high_autonomy() {
        for level in [
            AutonomyLevel::Conservative,
            AutonomyLevel::Bounded,
            AutonomyLevel::High,
        ] {
            let policy = ExecutionPolicy {
                autonomy_level: level,
                max_retries_per_step: 5,
                max_fix_steps: 5,
                fallback_agents: vec![AgentType::Codex],
                allow_auto_resolve_minor_conflicts: true,
                ..ExecutionPolicy::default()
            };
            let ctx = FailureContext {
                step_fallbacks: vec![AgentType::OpenCode],
                ..base_context(FailureReason::ScopeViolation)
            };
            let decision = decide_supervisor_action(&policy, &ctx);
            assert!(
                matches!(decision, SupervisorDecision::PauseForUser { .. }),
                "expected PauseForUser for {level:?}"
            );
        }
    }

    #[test]
    fn test_high_autonomy_doubles_retry_and_fix_caps() {
        let policy = ExecutionPolicy {
            autonomy_level: AutonomyLevel::High,
            max_retries_per_step: 2,
            max_fix_steps: 2,
            allow_auto_resolve_minor_conflicts: true,
            ..ExecutionPolicy::default()
        };

        // Effective retry cap = 2 * 2 = 4
        assert_eq!(
            decide_supervisor_action(
                &policy,
                &FailureContext {
                    attempts_used: 3,
                    ..base_context(FailureReason::Transient)
                },
            ),
            SupervisorDecision::Retry
        );
        assert!(matches!(
            decide_supervisor_action(
                &policy,
                &FailureContext {
                    attempts_used: 4,
                    ..base_context(FailureReason::Transient)
                },
            ),
            SupervisorDecision::PauseForUser { .. }
        ));

        // Effective fix cap = 2 * 2 = 4
        assert!(matches!(
            decide_supervisor_action(
                &policy,
                &FailureContext {
                    fix_steps_used: 3,
                    ..base_context(FailureReason::VerificationFailed)
                },
            ),
            SupervisorDecision::InjectFixStep { .. }
        ));
        assert!(matches!(
            decide_supervisor_action(
                &policy,
                &FailureContext {
                    fix_steps_used: 4,
                    ..base_context(FailureReason::VerificationFailed)
                },
            ),
            SupervisorDecision::PauseForUser { .. }
        ));

        // Saturating arithmetic does not overflow on usize::MAX
        let max_policy = ExecutionPolicy {
            autonomy_level: AutonomyLevel::High,
            max_retries_per_step: usize::MAX,
            max_fix_steps: usize::MAX,
            ..ExecutionPolicy::default()
        };
        assert_eq!(
            decide_supervisor_action(&max_policy, &base_context(FailureReason::Transient)),
            SupervisorDecision::Retry
        );

        // High autonomy allows wider text-only conflicts while still blocking binary/delete-modify
        let wide_text_conflict = ConflictSummary {
            files: vec![
                "a.rs".to_string(),
                "b.rs".to_string(),
                "c.rs".to_string(),
                "d.rs".to_string(),
            ],
            has_binary: false,
            has_delete_modify: false,
        };
        assert_eq!(
            decide_supervisor_action(
                &policy,
                &base_context(FailureReason::MergeConflict(wide_text_conflict)),
            ),
            SupervisorDecision::AutoResolveConflict {
                files: vec![
                    "a.rs".to_string(),
                    "b.rs".to_string(),
                    "c.rs".to_string(),
                    "d.rs".to_string(),
                ],
            }
        );

        let binary_conflict = ConflictSummary {
            files: vec!["bin.dat".to_string()],
            has_binary: true,
            has_delete_modify: false,
        };
        assert!(matches!(
            decide_supervisor_action(
                &policy,
                &base_context(FailureReason::MergeConflict(binary_conflict)),
            ),
            SupervisorDecision::PauseForUser { .. }
        ));
    }
}
