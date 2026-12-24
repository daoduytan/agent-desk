use crate::workflow::{
    MAX_STEP_TITLE_CHARS, MAX_WORKFLOW_NAME_CHARS, StartRunInput, WorkflowSessionMode,
    WorkflowStepKind, WorkflowStepSpec, truncate_chars,
};

use super::FeatureError;
use super::models::{Feature, FeatureAdvanceMode, FeatureTask, FeatureTaskStatus};

const MAX_DONE_SUMMARY_LINES: usize = 2;
const MAX_DONE_SUMMARY_CHARS: usize = 240;

/// Builds the execution prompt sent to an agent for a single [`FeatureTask`].
pub fn build_task_prompt(
    feature: &Feature,
    task: &FeatureTask,
    include_prev_output: bool,
) -> String {
    let mut prompt = String::new();
    let feat_title = feature.title.trim();
    let feat_req = feature.requirement.trim();

    prompt.push_str("You are implementing one task of a larger feature in this workspace.\n");

    if !feat_title.is_empty() {
        prompt.push_str("\nFeature:\n");
        prompt.push_str(feat_title);
        prompt.push('\n');
    }

    if !feat_req.is_empty() {
        prompt.push_str("\nFeature Requirement:\n");
        prompt.push_str(feat_req);
        prompt.push('\n');
    }

    let mut done_tasks: Vec<&FeatureTask> = feature
        .tasks
        .iter()
        .filter(|t| t.status == FeatureTaskStatus::Done && t.id != task.id)
        .collect();
    done_tasks.sort_by_key(|t| t.order);

    if !done_tasks.is_empty() {
        prompt.push_str("\nAlready Completed Tasks:\n");
        for done in done_tasks {
            prompt.push_str("- ");
            prompt.push_str(done.title.trim());
            let summary = compact_summary(&done.output_summary);
            if !summary.is_empty() {
                prompt.push_str(": ");
                prompt.push_str(&summary);
            }
            prompt.push('\n');
        }
    }

    prompt.push_str("\nCurrent Task:\n");
    prompt.push_str(task.title.trim());
    prompt.push('\n');

    let description = task.description.trim();
    if !description.is_empty() {
        prompt.push_str("\nDetails:\n");
        prompt.push_str(description);
        prompt.push('\n');
    }

    let criteria: Vec<&str> = task
        .acceptance_criteria
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if !criteria.is_empty() {
        prompt.push_str("\nAcceptance Criteria:\n");
        for item in criteria {
            prompt.push_str("- ");
            prompt.push_str(item);
            prompt.push('\n');
        }
    }

    if include_prev_output {
        prompt.push_str("\nPrevious Task Output:\n{{prev_output}}\n");
    }

    prompt.push_str(
        "\nWhen finished, provide a brief summary of the files you modified and the verification checks you ran.\n",
    );

    prompt
}

/// Builds a concise follow-up prompt when retrying or re-running a [`FeatureTask`] inside its
/// existing session after an error or task edit.
pub fn build_task_retry_prompt(
    feature: &Feature,
    task: &FeatureTask,
    include_prev_output: bool,
) -> String {
    let mut prompt = String::new();
    let feat_title = feature.title.trim();

    prompt.push_str(
        "You are retrying this task in the same session. Review the updated task details below",
    );
    if !feat_title.is_empty() {
        prompt.push_str(" for feature \"");
        prompt.push_str(feat_title);
        prompt.push('"');
    }
    prompt.push_str(", address any issue from the previous attempt, and complete the task.\n");

    let last_error = task.last_error.trim();
    if !last_error.is_empty() {
        prompt.push_str("\nPrevious Error:\n");
        prompt.push_str(last_error);
        prompt.push('\n');
    }

    prompt.push_str("\nUpdated Task:\n");
    prompt.push_str(task.title.trim());
    prompt.push('\n');

    let description = task.description.trim();
    if !description.is_empty() {
        prompt.push_str("\nDetails:\n");
        prompt.push_str(description);
        prompt.push('\n');
    }

    let criteria: Vec<&str> = task
        .acceptance_criteria
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if !criteria.is_empty() {
        prompt.push_str("\nAcceptance Criteria:\n");
        for item in criteria {
            prompt.push_str("- ");
            prompt.push_str(item);
            prompt.push('\n');
        }
    }

    if include_prev_output {
        prompt.push_str("\nPrevious Task Output:\n{{prev_output}}\n");
    }

    prompt.push_str(
        "\nWhen finished, provide a brief summary of the files you modified and the verification checks you ran.\n",
    );

    prompt
}

/// Compiles all pending (`Todo`, `Reopen`, `Failed`) tasks of a confirmed [`Feature`]
/// into a sequential [`StartRunInput`] for [`crate::workflow::WorkflowEngine`].
///
/// Tasks already marked `Done` are skipped. Rejects the compile when any task in the feature
/// is still in `Review` so unreviewed work is not bypassed.
pub fn compile_feature_run(
    feature: &Feature,
    advance_mode: FeatureAdvanceMode,
    start_from_task_id: Option<&str>,
) -> Result<StartRunInput, FeatureError> {
    ensure_confirmed(feature)?;

    let mut indexed: Vec<(usize, &FeatureTask)> = feature.tasks.iter().enumerate().collect();
    indexed.sort_by_key(|(idx, task)| (task.order, *idx));
    let sorted: Vec<&FeatureTask> = indexed.into_iter().map(|(_, task)| task).collect();

    if sorted
        .iter()
        .any(|task| task.status == FeatureTaskStatus::Review)
    {
        return Err(FeatureError::Conflict {
            code: "task_in_review",
            message: "Review or close the task currently waiting for confirmation before running the feature".to_string(),
        });
    }

    let slice = match start_from_task_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(start_id) => {
            let pos = sorted
                .iter()
                .position(|task| task.id.trim() == start_id)
                .ok_or_else(|| FeatureError::NotFound {
                    code: "task_not_found",
                    message: format!("Task '{start_id}' not found in feature '{}'", feature.id),
                })?;
            &sorted[pos..]
        }
        None => sorted.as_slice(),
    };

    let runnable: Vec<&FeatureTask> = slice
        .iter()
        .copied()
        .filter(|task| {
            matches!(
                task.status,
                FeatureTaskStatus::Todo | FeatureTaskStatus::Reopen | FeatureTaskStatus::Failed
            )
        })
        .collect();

    if runnable.is_empty() {
        return Err(FeatureError::Conflict {
            code: "no_runnable_tasks",
            message: "No pending tasks available to run".to_string(),
        });
    }

    let mut steps = Vec::new();
    for (pos, task) in runnable.iter().enumerate() {
        append_task_steps(&mut steps, feature, task, advance_mode, pos > 0);
    }

    let run_name = if feature.title.trim().is_empty() {
        "Feature run".to_string()
    } else {
        truncate_chars(feature.title.trim(), MAX_WORKFLOW_NAME_CHARS)
            .trim_end()
            .to_string()
    };

    Ok(StartRunInput {
        name: run_name,
        workspace_path: feature.workspace_path.clone(),
        project_name: feature.project_name.clone(),
        feature_id: feature.id.clone(),
        is_feature_planning: false,
        group_id: feature.group_id.clone(),
        default_agent: Some(feature.default_agent.clone()),
        auto_approve: Some(feature.auto_approve),
        input_title: feature.title.clone(),
        input_description: feature.requirement.clone(),
        steps,
        ..Default::default()
    })
}

/// Compiles a single task (`Todo`, `Reopen`, `Failed`, or `Review`) of a confirmed [`Feature`]
/// into a [`StartRunInput`] for [`crate::workflow::WorkflowEngine`].
pub fn compile_single_task_run(
    feature: &Feature,
    task_id: &str,
    advance_mode: FeatureAdvanceMode,
) -> Result<StartRunInput, FeatureError> {
    ensure_confirmed(feature)?;

    let tid = task_id.trim();
    let task = feature
        .tasks
        .iter()
        .find(|t| t.id.trim() == tid)
        .ok_or_else(|| FeatureError::NotFound {
            code: "task_not_found",
            message: format!("Task '{tid}' not found in feature '{}'", feature.id),
        })?;

    if !matches!(
        task.status,
        FeatureTaskStatus::Todo
            | FeatureTaskStatus::Reopen
            | FeatureTaskStatus::Failed
            | FeatureTaskStatus::Review
    ) {
        return Err(FeatureError::InvalidTransition {
            code: "invalid_task_status",
            message: format!("Cannot run task in status '{}'", task.status.as_str()),
        });
    }

    let mut steps = Vec::new();
    append_task_steps(&mut steps, feature, task, advance_mode, false);

    let raw_name = if feature.title.trim().is_empty() {
        task.title.trim().to_string()
    } else {
        format!("{} — {}", feature.title.trim(), task.title.trim())
    };
    let run_name = truncate_chars(&raw_name, MAX_WORKFLOW_NAME_CHARS)
        .trim_end()
        .to_string();

    Ok(StartRunInput {
        name: run_name,
        workspace_path: feature.workspace_path.clone(),
        project_name: feature.project_name.clone(),
        task_id: task.id.clone(),
        feature_id: feature.id.clone(),
        is_feature_planning: false,
        group_id: feature.group_id.clone(),
        default_agent: Some(feature.default_agent.clone()),
        auto_approve: Some(feature.auto_approve),
        input_title: task.title.clone(),
        input_description: task.description.clone(),
        steps,
        ..Default::default()
    })
}

fn ensure_confirmed(feature: &Feature) -> Result<(), FeatureError> {
    if !feature.confirmed {
        return Err(FeatureError::InvalidTransition {
            code: "feature_not_confirmed",
            message: "Confirm the feature plan before running tasks".to_string(),
        });
    }
    Ok(())
}

fn append_task_steps(
    steps: &mut Vec<WorkflowStepSpec>,
    feature: &Feature,
    task: &FeatureTask,
    advance_mode: FeatureAdvanceMode,
    include_prev_output: bool,
) {
    let model = {
        let task_model = task.model.trim();
        if task_model.is_empty() {
            feature.default_model.trim().to_string()
        } else {
            task_model.to_string()
        }
    };
    let agent_type = task
        .agent_type
        .clone()
        .unwrap_or_else(|| feature.default_agent.clone());

    let existing_session_id = task.latest_session_id.trim();
    let (session_mode, target_session_id, prompt) = if !existing_session_id.is_empty() {
        (
            WorkflowSessionMode::Existing,
            existing_session_id.to_string(),
            build_task_retry_prompt(feature, task, include_prev_output),
        )
    } else {
        (
            WorkflowSessionMode::New,
            String::new(),
            build_task_prompt(feature, task, include_prev_output),
        )
    };

    steps.push(status_step(task, "doing"));
    steps.push(WorkflowStepSpec {
        title: truncate_step_title(task.title.trim()),
        kind: WorkflowStepKind::AgentPrompt,
        prompt,
        session_mode: Some(session_mode),
        target_session_id,
        agent_type: Some(agent_type),
        model,
        task_id: task.id.clone(),
        ..Default::default()
    });

    match advance_mode {
        FeatureAdvanceMode::Auto => {
            steps.push(status_step(task, "done"));
        }
        FeatureAdvanceMode::Confirm => {
            steps.push(status_step(task, "review"));
            steps.push(WorkflowStepSpec {
                title: truncate_step_title(&format!("Confirm task: {}", task.title.trim())),
                kind: WorkflowStepKind::Checkpoint,
                task_id: task.id.clone(),
                ..Default::default()
            });
            steps.push(status_step(task, "done"));
        }
    }
}

fn status_step(task: &FeatureTask, target_status: &'static str) -> WorkflowStepSpec {
    WorkflowStepSpec {
        title: truncate_step_title(&format!("Mark task {}: {target_status}", task.title.trim())),
        kind: WorkflowStepKind::UpdateTaskStatus,
        target_status: target_status.to_string(),
        task_id: task.id.clone(),
        ..Default::default()
    }
}

fn truncate_step_title(raw: &str) -> String {
    truncate_chars(raw.trim(), MAX_STEP_TITLE_CHARS)
        .trim_end()
        .to_string()
}

fn compact_summary(raw: &str) -> String {
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(MAX_DONE_SUMMARY_LINES)
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    let joined = lines.join(" ");
    truncate_chars(&joined, MAX_DONE_SUMMARY_CHARS)
        .trim_end()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feature::models::{
        FeatureAdvanceMode, FeatureTaskStatus, MAX_FEATURE_TITLE_CHARS, MAX_TASK_TITLE_CHARS,
    };
    use crate::models::AgentType;
    use crate::workflow::{
        MAX_STEP_TITLE_CHARS, MAX_WORKFLOW_NAME_CHARS, WorkflowSessionMode, WorkflowStepKind,
    };

    fn make_task(id: &str, title: &str, status: FeatureTaskStatus, order: usize) -> FeatureTask {
        FeatureTask {
            id: id.to_string(),
            title: title.to_string(),
            description: format!("Implement {title}"),
            acceptance_criteria: vec![format!("{title} passes tests")],
            status,
            order,
            ..Default::default()
        }
    }

    fn make_feature(tasks: Vec<FeatureTask>) -> Feature {
        Feature {
            id: "feat-1".to_string(),
            project_name: "agent-desk".to_string(),
            workspace_path: "/ws/agent-desk".to_string(),
            title: "Feature Flow".to_string(),
            requirement: "Add Feature to Tasks orchestration".to_string(),
            confirmed: true,
            advance_mode: FeatureAdvanceMode::Confirm,
            default_agent: AgentType::Codex,
            default_model: "gpt-5".to_string(),
            auto_approve: true,
            group_id: "grp-1".to_string(),
            tasks,
            ..Default::default()
        }
    }

    #[test]
    fn compile_feature_auto_mode() {
        let mut done = make_task("t0", "Setup", FeatureTaskStatus::Done, 0);
        done.output_summary = "Created module skeleton".to_string();
        let mut t1 = make_task("t1", "Models", FeatureTaskStatus::Todo, 1);
        t1.agent_type = Some(AgentType::OpenCode);
        t1.model = "claude-sonnet".to_string();
        let t2 = make_task("t2", "Compiler", FeatureTaskStatus::Reopen, 2);

        let feature = make_feature(vec![done, t1, t2]);
        let run = compile_feature_run(&feature, FeatureAdvanceMode::Auto, None).unwrap();

        assert_eq!(run.feature_id, "feat-1");
        assert!(!run.is_feature_planning);
        assert_eq!(run.group_id, "grp-1");
        assert_eq!(run.default_agent, Some(AgentType::Codex));
        assert_eq!(run.auto_approve, Some(true));
        assert_eq!(run.steps.len(), 6);

        // No checkpoints in Auto mode.
        assert!(
            run.steps
                .iter()
                .all(|s| s.kind != WorkflowStepKind::Checkpoint)
        );

        // Task 1: doing -> prompt -> done.
        assert_eq!(run.steps[0].kind, WorkflowStepKind::UpdateTaskStatus);
        assert_eq!(run.steps[0].target_status, "doing");
        assert_eq!(run.steps[0].task_id, "t1");
        assert_eq!(run.steps[1].kind, WorkflowStepKind::AgentPrompt);
        assert_eq!(run.steps[1].task_id, "t1");
        assert_eq!(run.steps[1].session_mode, Some(WorkflowSessionMode::New));
        assert_eq!(run.steps[1].agent_type, Some(AgentType::OpenCode));
        assert_eq!(run.steps[1].model, "claude-sonnet");
        assert!(run.steps[1].prompt.contains("Setup"));
        assert!(run.steps[1].prompt.contains("Created module skeleton"));
        assert!(!run.steps[1].prompt.contains("{{prev_output}}"));
        assert_eq!(run.steps[2].kind, WorkflowStepKind::UpdateTaskStatus);
        assert_eq!(run.steps[2].target_status, "done");
        assert_eq!(run.steps[2].task_id, "t1");

        // Task 2: doing -> prompt (inherits default agent/model + prev_output) -> done.
        assert_eq!(run.steps[3].kind, WorkflowStepKind::UpdateTaskStatus);
        assert_eq!(run.steps[3].target_status, "doing");
        assert_eq!(run.steps[3].task_id, "t2");
        assert_eq!(run.steps[4].kind, WorkflowStepKind::AgentPrompt);
        assert_eq!(run.steps[4].task_id, "t2");
        assert_eq!(run.steps[4].agent_type, Some(AgentType::Codex));
        assert_eq!(run.steps[4].model, "gpt-5");
        assert!(run.steps[4].prompt.contains("{{prev_output}}"));
        assert_eq!(run.steps[5].kind, WorkflowStepKind::UpdateTaskStatus);
        assert_eq!(run.steps[5].target_status, "done");
        assert_eq!(run.steps[5].task_id, "t2");
    }

    #[test]
    fn compile_feature_confirm_mode() {
        let t1 = make_task("t1", "Models", FeatureTaskStatus::Todo, 0);
        let t2 = make_task("t2", "Manager", FeatureTaskStatus::Failed, 1);
        let feature = make_feature(vec![t1, t2]);
        let run = compile_feature_run(&feature, FeatureAdvanceMode::Confirm, None).unwrap();

        assert_eq!(run.steps.len(), 10);
        for (offset, tid) in [(0usize, "t1"), (5usize, "t2")] {
            assert_eq!(run.steps[offset].kind, WorkflowStepKind::UpdateTaskStatus);
            assert_eq!(run.steps[offset].target_status, "doing");
            assert_eq!(run.steps[offset].task_id, tid);

            assert_eq!(run.steps[offset + 1].kind, WorkflowStepKind::AgentPrompt);
            assert_eq!(run.steps[offset + 1].task_id, tid);

            assert_eq!(
                run.steps[offset + 2].kind,
                WorkflowStepKind::UpdateTaskStatus
            );
            assert_eq!(run.steps[offset + 2].target_status, "review");
            assert_eq!(run.steps[offset + 2].task_id, tid);

            assert_eq!(run.steps[offset + 3].kind, WorkflowStepKind::Checkpoint);
            assert_eq!(run.steps[offset + 3].task_id, tid);

            assert_eq!(
                run.steps[offset + 4].kind,
                WorkflowStepKind::UpdateTaskStatus
            );
            assert_eq!(run.steps[offset + 4].target_status, "done");
            assert_eq!(run.steps[offset + 4].task_id, tid);
        }
    }

    #[test]
    fn compile_single_task_respects_advance_mode() {
        let t1 = make_task("t1", "Task 1", FeatureTaskStatus::Todo, 0);
        let t2 = make_task("t2", "Task 2", FeatureTaskStatus::Review, 1);
        let t3 = make_task("t3", "Task 3", FeatureTaskStatus::Done, 2);
        let feature = make_feature(vec![t1, t2, t3]);

        let auto_run = compile_single_task_run(&feature, "t1", FeatureAdvanceMode::Auto).unwrap();
        assert_eq!(auto_run.task_id, "t1");
        assert_eq!(auto_run.feature_id, "feat-1");
        assert!(!auto_run.is_feature_planning);
        assert_eq!(auto_run.steps.len(), 3);
        assert_eq!(auto_run.steps[2].target_status, "done");

        let confirm_run =
            compile_single_task_run(&feature, "t2", FeatureAdvanceMode::Confirm).unwrap();
        assert_eq!(confirm_run.task_id, "t2");
        assert_eq!(confirm_run.steps.len(), 5);
        assert_eq!(confirm_run.steps[2].target_status, "review");
        assert_eq!(confirm_run.steps[3].kind, WorkflowStepKind::Checkpoint);
        assert_eq!(confirm_run.steps[4].target_status, "done");

        assert!(matches!(
            compile_single_task_run(&feature, "t3", FeatureAdvanceMode::Auto),
            Err(FeatureError::InvalidTransition { .. })
        ));
    }

    #[test]
    fn compile_feature_rejects_unreviewed_review_task_and_respects_start_from() {
        let t1 = make_task("t1", "Reviewed?", FeatureTaskStatus::Review, 0);
        let t2 = make_task("t2", "Next", FeatureTaskStatus::Todo, 1);
        let feature = make_feature(vec![t1, t2]);

        let err = compile_feature_run(&feature, FeatureAdvanceMode::Auto, None).unwrap_err();
        assert!(matches!(
            err,
            FeatureError::Conflict {
                code: "task_in_review",
                ..
            }
        ));
        let err_skip =
            compile_feature_run(&feature, FeatureAdvanceMode::Auto, Some("t2")).unwrap_err();
        assert!(matches!(
            err_skip,
            FeatureError::Conflict {
                code: "task_in_review",
                ..
            }
        ));

        let t_a = make_task("ta", "First", FeatureTaskStatus::Todo, 0);
        let t_b = make_task("tb", "Second", FeatureTaskStatus::Todo, 1);
        let feat2 = make_feature(vec![t_a, t_b]);
        let run = compile_feature_run(&feat2, FeatureAdvanceMode::Auto, Some("tb")).unwrap();
        assert_eq!(run.steps.len(), 3);
        assert_eq!(run.steps[0].task_id, "tb");
    }

    #[test]
    fn compile_truncates_long_titles_to_workflow_limits() {
        let mut feature = make_feature(vec![make_task(
            "t1",
            &"Đ".repeat(MAX_TASK_TITLE_CHARS),
            FeatureTaskStatus::Todo,
            0,
        )]);
        feature.title = "🚀".repeat(MAX_FEATURE_TITLE_CHARS);

        let run = compile_feature_run(&feature, FeatureAdvanceMode::Confirm, None).unwrap();
        assert!(run.name.chars().count() <= MAX_WORKFLOW_NAME_CHARS);
        for step in &run.steps {
            assert!(step.title.chars().count() <= MAX_STEP_TITLE_CHARS);
        }
    }

    #[test]
    fn build_task_prompt_includes_context_and_prev_output_toggle() {
        let mut done = make_task("t0", "Done step", FeatureTaskStatus::Done, 0);
        done.output_summary = "Line 1\nLine 2\nLine 3".to_string();
        let current = make_task("t1", "Current step", FeatureTaskStatus::Todo, 1);
        let feature = make_feature(vec![done, current.clone()]);

        let first_prompt = build_task_prompt(&feature, &current, false);
        assert!(first_prompt.contains("Feature Flow"));
        assert!(first_prompt.contains("Add Feature to Tasks orchestration"));
        assert!(first_prompt.contains("Done step"));
        assert!(first_prompt.contains("Current step"));
        assert!(first_prompt.contains("Current step passes tests"));
        assert!(!first_prompt.contains("{{prev_output}}"));

        let chained_prompt = build_task_prompt(&feature, &current, true);
        assert!(chained_prompt.contains("{{prev_output}}"));
    }

    #[test]
    fn compile_reuses_existing_session_for_previously_run_tasks() {
        let mut failed = make_task("t1", "Fix parser", FeatureTaskStatus::Failed, 0);
        failed.latest_session_id = "sess-old-1".to_string();
        failed.last_error = "Unit test failed on line 42".to_string();
        failed.description = "Updated description after edit".to_string();

        let fresh = make_task("t2", "Add docs", FeatureTaskStatus::Todo, 1);
        let feature = make_feature(vec![failed, fresh]);

        // Single task rerun reuses existing session and includes updated details + error.
        let single = compile_single_task_run(&feature, "t1", FeatureAdvanceMode::Auto).unwrap();
        assert_eq!(
            single.steps[1].session_mode,
            Some(WorkflowSessionMode::Existing)
        );
        assert_eq!(single.steps[1].target_session_id, "sess-old-1");
        assert!(single.steps[1].prompt.contains("same session"));
        assert!(
            single.steps[1]
                .prompt
                .contains("Unit test failed on line 42")
        );
        assert!(
            single.steps[1]
                .prompt
                .contains("Updated description after edit")
        );

        // Feature rerun reuses existing session for t1 and starts a new session for fresh t2.
        let batch = compile_feature_run(&feature, FeatureAdvanceMode::Auto, None).unwrap();
        assert_eq!(
            batch.steps[1].session_mode,
            Some(WorkflowSessionMode::Existing)
        );
        assert_eq!(batch.steps[1].target_session_id, "sess-old-1");
        assert_eq!(batch.steps[4].session_mode, Some(WorkflowSessionMode::New));
        assert!(batch.steps[4].target_session_id.is_empty());
    }
}
