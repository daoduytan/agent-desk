use std::collections::{HashMap, HashSet, VecDeque};

use super::{WorkflowError, WorkflowStepRun, WorkflowStepSpec, WorkflowStepStatus};

/// Returns `true` when all steps omit `depends_on`, preserving legacy sequential execution.
pub fn is_legacy_sequential(steps: &[WorkflowStepSpec]) -> bool {
    steps.iter().all(|step| step.depends_on.is_empty())
}

/// Validates step IDs and DAG dependencies, rejecting empty/duplicate IDs, self-loops, missing
/// parents, and dependency cycles.
pub fn validate_dag(steps: &[WorkflowStepSpec]) -> Result<(), WorkflowError> {
    compute_waves(steps).map(|_| ())
}

/// Groups step indices into topological execution waves via Kahn's algorithm.
///
/// Legacy sequential workflows (where all steps have empty `depends_on`) return singleton waves
/// `[[0], [1], ...]`.
pub fn compute_waves(steps: &[WorkflowStepSpec]) -> Result<Vec<Vec<usize>>, WorkflowError> {
    let (dependents, mut in_degree) = build_graph(steps)?;
    if is_legacy_sequential(steps) {
        return Ok((0..steps.len()).map(|idx| vec![idx]).collect());
    }

    let mut current_wave: Vec<usize> = in_degree
        .iter()
        .enumerate()
        .filter_map(|(idx, &deg)| (deg == 0).then_some(idx))
        .collect();

    let mut waves: Vec<Vec<usize>> = Vec::new();
    let mut visited_count: usize = 0;

    while !current_wave.is_empty() {
        visited_count = visited_count.saturating_add(current_wave.len());
        let mut next_wave: Vec<usize> = Vec::new();
        for &node in &current_wave {
            for &child in &dependents[node] {
                in_degree[child] = in_degree[child].saturating_sub(1);
                if in_degree[child] == 0 {
                    next_wave.push(child);
                }
            }
        }
        next_wave.sort_unstable();
        waves.push(current_wave);
        current_wave = next_wave;
    }

    if visited_count != steps.len() {
        let cycle_nodes: Vec<&str> = in_degree
            .iter()
            .enumerate()
            .filter_map(|(idx, &deg)| (deg > 0).then_some(steps[idx].id.trim()))
            .collect();
        return Err(WorkflowError::InvalidInput {
            code: "dag_cycle",
            message: format!(
                "Workflow DAG contains a dependency cycle involving: {}",
                cycle_nodes.join(", ")
            ),
        });
    }

    Ok(waves)
}

/// Returns indices of `Pending` steps whose preconditions are satisfied.
///
/// In `legacy_sequential` mode, only the first `Pending` step is returned, and only when every
/// preceding step is in a terminal `Completed` or `Skipped` state. In DAG mode, any `Pending`
/// step whose parents are all `Completed` (and `merged_into_feature == true` when
/// `worktree_isolated` is set on that parent) is returned.
pub fn ready_step_indices(steps: &[WorkflowStepRun], legacy_sequential: bool) -> Vec<usize> {
    if legacy_sequential {
        for (idx, step) in steps.iter().enumerate() {
            match step.status {
                WorkflowStepStatus::Pending => return vec![idx],
                WorkflowStepStatus::Completed | WorkflowStepStatus::Skipped => continue,
                WorkflowStepStatus::Running
                | WorkflowStepStatus::Waiting
                | WorkflowStepStatus::Failed => return Vec::new(),
            }
        }
        return Vec::new();
    }

    let by_id: HashMap<&str, &WorkflowStepRun> = steps
        .iter()
        .map(|step| (step.spec.id.trim(), step))
        .collect();

    steps
        .iter()
        .enumerate()
        .filter_map(|(idx, step)| {
            if step.status != WorkflowStepStatus::Pending {
                return None;
            }
            let all_parents_ready = step.spec.depends_on.iter().all(|raw_dep| {
                let dep_id = raw_dep.trim();
                if dep_id.is_empty() {
                    return false;
                }
                let Some(parent) = by_id.get(dep_id) else {
                    return false;
                };
                parent.status == WorkflowStepStatus::Completed
                    && (!parent.spec.worktree_isolated || parent.merged_into_feature)
            });
            all_parents_ready.then_some(idx)
        })
        .collect()
}

/// Returns the indices of all steps that directly or transitively depend on `root_id`.
pub fn transitive_dependents(steps: &[WorkflowStepSpec], root_id: &str) -> Vec<usize> {
    let target = root_id.trim();
    if target.is_empty() || steps.is_empty() {
        return Vec::new();
    }

    let mut id_to_index: HashMap<&str, usize> = HashMap::with_capacity(steps.len());
    for (idx, step) in steps.iter().enumerate() {
        let id = step.id.trim();
        if !id.is_empty() {
            id_to_index.entry(id).or_insert(idx);
        }
    }

    let Some(&root_idx) = id_to_index.get(target) else {
        return Vec::new();
    };

    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); steps.len()];
    for (child_idx, step) in steps.iter().enumerate() {
        for raw_dep in &step.depends_on {
            if let Some(&parent_idx) = id_to_index.get(raw_dep.trim())
                && parent_idx != child_idx
            {
                dependents[parent_idx].push(child_idx);
            }
        }
    }

    let mut visited = vec![false; steps.len()];
    visited[root_idx] = true;
    let mut queue = VecDeque::from([root_idx]);
    let mut result = Vec::new();

    while let Some(node) = queue.pop_front() {
        for &child in &dependents[node] {
            if !visited[child] {
                visited[child] = true;
                queue.push_back(child);
                result.push(child);
            }
        }
    }

    result.sort_unstable();
    result
}

fn build_graph(steps: &[WorkflowStepSpec]) -> Result<(Vec<Vec<usize>>, Vec<usize>), WorkflowError> {
    let mut id_to_index: HashMap<&str, usize> = HashMap::with_capacity(steps.len());
    for (idx, step) in steps.iter().enumerate() {
        let id = step.id.trim();
        if id.is_empty() {
            return Err(WorkflowError::InvalidInput {
                code: "empty_step_id",
                message: format!("Step {} has an empty id", idx.saturating_add(1)),
            });
        }
        if id_to_index.insert(id, idx).is_some() {
            return Err(WorkflowError::InvalidInput {
                code: "duplicate_step_id",
                message: format!("Duplicate step id '{id}'"),
            });
        }
    }

    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); steps.len()];
    let mut in_degree: Vec<usize> = vec![0; steps.len()];

    for (child_idx, step) in steps.iter().enumerate() {
        let child_id = step.id.trim();
        let mut seen_parents: HashSet<usize> = HashSet::new();
        for raw_dep in &step.depends_on {
            let dep_id = raw_dep.trim();
            if dep_id == child_id {
                return Err(WorkflowError::InvalidInput {
                    code: "self_loop",
                    message: format!("Step '{child_id}' cannot depend on itself"),
                });
            }
            let parent_idx =
                id_to_index
                    .get(dep_id)
                    .copied()
                    .ok_or_else(|| WorkflowError::InvalidInput {
                        code: "missing_dependency",
                        message: format!("Step '{child_id}' depends on unknown step '{dep_id}'"),
                    })?;
            if seen_parents.insert(parent_idx) {
                dependents[parent_idx].push(child_idx);
                in_degree[child_idx] = in_degree[child_idx].saturating_add(1);
            }
        }
    }

    Ok((dependents, in_degree))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::WorkflowStepKind;

    fn make_spec(id: &str, depends_on: &[&str], worktree_isolated: bool) -> WorkflowStepSpec {
        WorkflowStepSpec {
            id: id.to_string(),
            title: id.to_string(),
            kind: WorkflowStepKind::AgentPrompt,
            depends_on: depends_on.iter().map(|dep| (*dep).to_string()).collect(),
            worktree_isolated,
            ..Default::default()
        }
    }

    fn make_run(
        id: &str,
        depends_on: &[&str],
        worktree_isolated: bool,
        status: WorkflowStepStatus,
        merged_into_feature: bool,
    ) -> WorkflowStepRun {
        WorkflowStepRun {
            spec: make_spec(id, depends_on, worktree_isolated),
            status,
            merged_into_feature,
            ..Default::default()
        }
    }

    #[test]
    fn test_validate_dag_rejects_self_loop() {
        let steps = vec![make_spec("a", &["a"], false)];
        let err = validate_dag(&steps).expect_err("self-loop must fail validation");
        assert!(matches!(
            err,
            WorkflowError::InvalidInput {
                code: "self_loop",
                ..
            }
        ));
    }

    #[test]
    fn test_validate_dag_rejects_missing_dependency() {
        let steps = vec![make_spec("a", &["missing"], false)];
        let err = validate_dag(&steps).expect_err("missing dependency must fail validation");
        assert!(matches!(
            err,
            WorkflowError::InvalidInput {
                code: "missing_dependency",
                ..
            }
        ));
    }

    #[test]
    fn test_validate_dag_rejects_cycle() {
        let steps = vec![
            make_spec("a", &["c"], false),
            make_spec("b", &["a"], false),
            make_spec("c", &["b"], false),
        ];
        let err = validate_dag(&steps).expect_err("cycle A -> B -> C -> A must fail validation");
        assert!(matches!(
            err,
            WorkflowError::InvalidInput {
                code: "dag_cycle",
                ..
            }
        ));
    }

    #[test]
    fn test_validate_dag_rejects_duplicate_step_id() {
        let steps = vec![make_spec("dup", &[], false), make_spec("dup", &[], false)];
        let err = validate_dag(&steps).expect_err("duplicate step id must fail validation");
        assert!(matches!(
            err,
            WorkflowError::InvalidInput {
                code: "duplicate_step_id",
                ..
            }
        ));
    }

    #[test]
    fn test_validate_dag_rejects_empty_step_id() {
        let steps = vec![make_spec("  ", &[], false)];
        let err = validate_dag(&steps).expect_err("empty step id must fail validation");
        assert!(matches!(
            err,
            WorkflowError::InvalidInput {
                code: "empty_step_id",
                ..
            }
        ));
    }

    #[test]
    fn test_validate_dag_handles_duplicate_depends_on_edge_without_false_cycle() {
        let steps = vec![
            make_spec("a", &[], false),
            make_spec("b", &["a", "a"], false),
        ];
        validate_dag(&steps).expect("duplicate edge to same parent must not trigger false cycle");
        let waves = compute_waves(&steps).expect("waves must compute cleanly");
        assert_eq!(waves, vec![vec![0], vec![1]]);
    }

    #[test]
    fn test_compute_waves_groups_parallel_branches_and_join() {
        let steps = vec![
            make_spec("a", &[], true),
            make_spec("b", &[], true),
            make_spec("c", &["a", "b"], true),
            WorkflowStepSpec {
                kind: WorkflowStepKind::EvaluateResult,
                ..make_spec("eval", &["c"], false)
            },
        ];
        let waves = compute_waves(&steps).expect("valid DAG should produce waves");
        assert_eq!(waves, vec![vec![0, 1], vec![2], vec![3]]);
    }

    #[test]
    fn test_compute_waves_legacy_sequential_returns_singleton_waves() {
        let steps = vec![
            make_spec("step-1", &[], false),
            make_spec("step-2", &[], false),
            make_spec("step-3", &[], false),
        ];
        assert!(is_legacy_sequential(&steps));
        let waves = compute_waves(&steps).expect("legacy sequential waves should succeed");
        assert_eq!(waves, vec![vec![0], vec![1], vec![2]]);
    }

    #[test]
    fn test_is_legacy_sequential_detects_depends_on() {
        let steps = vec![make_spec("a", &[], false), make_spec("b", &["a"], false)];
        assert!(!is_legacy_sequential(&steps));
    }

    #[test]
    fn test_ready_step_indices_requires_merge_for_isolated_parent() {
        let mut runs = vec![
            make_run("a", &[], true, WorkflowStepStatus::Completed, false),
            make_run("b", &["a"], true, WorkflowStepStatus::Pending, false),
        ];
        assert!(
            ready_step_indices(&runs, false).is_empty(),
            "child must stay blocked until isolated parent is merged_into_feature"
        );

        runs[0].merged_into_feature = true;
        assert_eq!(ready_step_indices(&runs, false), vec![1]);
    }

    #[test]
    fn test_ready_step_indices_non_isolated_parent_does_not_require_merge() {
        let runs = vec![
            make_run("a", &[], false, WorkflowStepStatus::Completed, false),
            make_run("b", &["a"], false, WorkflowStepStatus::Pending, false),
        ];
        assert_eq!(ready_step_indices(&runs, false), vec![1]);
    }

    #[test]
    fn test_ready_step_indices_legacy_sequential_only_returns_next_step() {
        let runs = vec![
            make_run("s1", &[], false, WorkflowStepStatus::Completed, false),
            make_run("s2", &[], false, WorkflowStepStatus::Skipped, false),
            make_run("s3", &[], false, WorkflowStepStatus::Pending, false),
            make_run("s4", &[], false, WorkflowStepStatus::Pending, false),
        ];
        assert_eq!(ready_step_indices(&runs, true), vec![2]);

        let blocked_runs = vec![
            make_run("s1", &[], false, WorkflowStepStatus::Completed, false),
            make_run("s2", &[], false, WorkflowStepStatus::Running, false),
            make_run("s3", &[], false, WorkflowStepStatus::Pending, false),
        ];
        assert!(ready_step_indices(&blocked_runs, true).is_empty());

        let failed_runs = vec![
            make_run("s1", &[], false, WorkflowStepStatus::Failed, false),
            make_run("s2", &[], false, WorkflowStepStatus::Pending, false),
        ];
        assert!(ready_step_indices(&failed_runs, true).is_empty());
    }

    #[test]
    fn test_transitive_dependents_finds_downstream_chain() {
        let steps = vec![
            make_spec("a", &[], true),
            make_spec("b", &["a"], true),
            make_spec("c", &["b"], true),
            make_spec("independent", &[], true),
            make_spec("eval", &["c", "independent"], false),
        ];
        assert_eq!(transitive_dependents(&steps, "a"), vec![1, 2, 4]);
        assert!(transitive_dependents(&steps, "missing").is_empty());
    }
}
