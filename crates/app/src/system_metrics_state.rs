//! Pure, GPU-free state and view-model builders for app CPU/RAM system metrics.

use std::collections::HashMap;
use std::time::Duration;

use agent_desk_core::acp::AgentProcessInfo;
use agent_desk_core::system_metrics::{
    CpuSamplePoint, ProcessMetric, RawProcessSample, SystemMetricsSnapshot, collect_descendants,
    compute_cpu_percent, format_metrics_badge,
};

/// Action affordance for a descendant subprocess row in the System Metrics popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildProcessActionState {
    None,
    Idle { agent_type: String },
    Busy { agent_type: String },
}

/// Resolves whether a subprocess PID belongs to a managed coding agent and can be stopped safely.
pub fn resolve_child_action(
    pid: u32,
    agent_processes: &[AgentProcessInfo],
) -> ChildProcessActionState {
    let Some(info) = agent_processes.iter().find(|p| p.pid == pid) else {
        return ChildProcessActionState::None;
    };
    if info.is_idle {
        ChildProcessActionState::Idle {
            agent_type: info.agent_type.clone(),
        }
    } else {
        ChildProcessActionState::Busy {
            agent_type: info.agent_type.clone(),
        }
    }
}

/// Default polling interval for sampling process CPU and memory metrics (2.5 seconds).
pub const SYSTEM_METRICS_POLL_INTERVAL_MS: u64 = 2_500;

/// Default polling interval as a [`Duration`].
pub const SYSTEM_METRICS_POLL_INTERVAL: Duration =
    Duration::from_millis(SYSTEM_METRICS_POLL_INTERVAL_MS);

/// Aggregated CPU, RAM, and count summary for all descendant subprocesses.
#[derive(Debug, Clone, PartialEq)]
pub struct SubprocessAggregate {
    pub count: usize,
    pub total_cpu_percent: Option<f64>,
    pub total_memory_bytes: u64,
}

/// Pure breakdown view model for the system metrics detail popover.
#[derive(Debug, Clone, PartialEq)]
pub struct SystemMetricsBreakdown {
    pub sampled_at_ms: i64,
    pub total_cpu_percent: Option<f64>,
    pub total_memory_bytes: u64,
    pub main_process: ProcessMetric,
    pub subprocesses: SubprocessAggregate,
    pub children: Vec<ProcessMetric>,
}

/// Pure desktop system metrics state separated from GPUI rendering.
#[derive(Debug, Clone, Default)]
pub struct SystemMetricsState {
    pub snapshot: Option<SystemMetricsSnapshot>,
    pub popover_open: bool,
    pub prev_samples: HashMap<u32, CpuSamplePoint>,
    pub prev_sampled_at_ms: Option<i64>,
}

impl SystemMetricsState {
    /// Creates an empty metrics state with the popover closed and no prior samples.
    pub fn new() -> Self {
        Self::default()
    }

    /// Toggles whether the system metrics breakdown popover is open.
    pub fn toggle_popover(&mut self) {
        self.popover_open = !self.popover_open;
    }

    /// Opens the system metrics breakdown popover.
    #[cfg(test)]
    pub fn open_popover(&mut self) {
        self.popover_open = true;
    }

    /// Closes the system metrics breakdown popover.
    pub fn close_popover(&mut self) {
        self.popover_open = false;
    }

    /// Applies a new raw process table sample for `root_pid` at `sampled_at_ms`.
    ///
    /// Computes per-process CPU deltas against `prev_samples`. On the first sample
    /// (or for newly spawned subprocesses, backwards timestamps, or counter resets),
    /// `cpu_percent` is `None` to avoid artificial spikes or divide-by-zero errors.
    ///
    /// Returns `None` if `root_pid` is not present in `raw_samples`, leaving the
    /// previous state intact.
    pub fn apply_sample(
        &mut self,
        root_pid: u32,
        raw_samples: &[RawProcessSample],
        sampled_at_ms: i64,
    ) -> Option<&SystemMetricsSnapshot> {
        let root_sample = raw_samples.iter().find(|sample| sample.pid == root_pid)?;
        let sampled_at_ns = u64::try_from(sampled_at_ms)
            .ok()
            .and_then(|ms| ms.checked_mul(1_000_000));

        let mut next_prev_samples = HashMap::new();

        let self_metric = build_process_metric(
            root_sample,
            true,
            sampled_at_ns,
            &self.prev_samples,
            &mut next_prev_samples,
        );

        let descendants = collect_descendants(root_pid, raw_samples);
        let mut children: Vec<ProcessMetric> = descendants
            .into_iter()
            .map(|sample| {
                build_process_metric(
                    sample,
                    false,
                    sampled_at_ns,
                    &self.prev_samples,
                    &mut next_prev_samples,
                )
            })
            .collect();

        sort_children_by_memory_desc(&mut children);

        let total_cpu_percent = sum_optional_cpu(
            std::iter::once(self_metric.cpu_percent)
                .chain(children.iter().map(|child| child.cpu_percent)),
        );
        let total_memory_bytes = children
            .iter()
            .fold(self_metric.memory_bytes, |acc, child| {
                acc.saturating_add(child.memory_bytes)
            });

        self.prev_samples = next_prev_samples;
        self.prev_sampled_at_ms = Some(sampled_at_ms);
        self.snapshot = Some(SystemMetricsSnapshot {
            sampled_at_ms,
            total_cpu_percent,
            total_memory_bytes,
            self_metric,
            children,
        });

        self.snapshot.as_ref()
    }

    /// Formats the compact bottom-bar badge label (e.g., `CPU 4% · 680 MB`).
    pub fn badge_label(&self) -> String {
        match self.snapshot.as_ref() {
            Some(snapshot) => {
                format_metrics_badge(snapshot.total_cpu_percent, snapshot.total_memory_bytes)
            }
            None => "CPU — · —".to_string(),
        }
    }

    /// Builds a breakdown view model separating the main `agent-desk` row,
    /// subprocess aggregate totals/count, and `children` sorted by RAM descending.
    pub fn breakdown(&self) -> Option<SystemMetricsBreakdown> {
        let snapshot = self.snapshot.as_ref()?;
        let mut children = snapshot.children.clone();
        sort_children_by_memory_desc(&mut children);

        let subprocess_cpu = sum_optional_cpu(children.iter().map(|child| child.cpu_percent));
        let subprocess_memory = children
            .iter()
            .fold(0u64, |acc, child| acc.saturating_add(child.memory_bytes));

        Some(SystemMetricsBreakdown {
            sampled_at_ms: snapshot.sampled_at_ms,
            total_cpu_percent: snapshot.total_cpu_percent,
            total_memory_bytes: snapshot.total_memory_bytes,
            main_process: snapshot.self_metric.clone(),
            subprocesses: SubprocessAggregate {
                count: children.len(),
                total_cpu_percent: subprocess_cpu,
                total_memory_bytes: subprocess_memory,
            },
            children,
        })
    }
}

fn build_process_metric(
    sample: &RawProcessSample,
    is_self: bool,
    sampled_at_ns: Option<u64>,
    prev_samples: &HashMap<u32, CpuSamplePoint>,
    next_prev_samples: &mut HashMap<u32, CpuSamplePoint>,
) -> ProcessMetric {
    let cpu_percent = match sampled_at_ns {
        Some(at_ns) => {
            let curr_point = sample.cpu_sample_point(at_ns);
            next_prev_samples.insert(sample.pid, curr_point);
            let prev_point = prev_samples.get(&sample.pid).copied();
            compute_cpu_percent(prev_point, curr_point)
        }
        None => None,
    };

    ProcessMetric {
        pid: sample.pid,
        ppid: sample.ppid,
        name: sample.name.clone(),
        cpu_percent,
        memory_bytes: sample.memory_bytes,
        is_self,
    }
}

fn sort_children_by_memory_desc(children: &mut [ProcessMetric]) {
    children.sort_by(|a, b| {
        b.memory_bytes
            .cmp(&a.memory_bytes)
            .then_with(|| a.pid.cmp(&b.pid))
    });
}

fn sum_optional_cpu(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let mut sum = 0.0;
    let mut has_value = false;
    for value in values.flatten() {
        if value.is_finite() && value >= 0.0 {
            sum += value;
            has_value = true;
        }
    }
    has_value.then_some(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    fn raw(
        pid: u32,
        ppid: u32,
        name: &str,
        user_ms: u64,
        system_ms: u64,
        memory_mb: u64,
    ) -> RawProcessSample {
        RawProcessSample {
            pid,
            ppid,
            name: name.to_string(),
            cpu_user_ns: user_ms * 1_000_000,
            cpu_system_ns: system_ms * 1_000_000,
            memory_bytes: memory_mb * MIB,
        }
    }

    #[test]
    fn initial_state_is_empty_closed_and_safe_to_display() {
        let state = SystemMetricsState::new();
        assert!(state.snapshot.is_none());
        assert!(!state.popover_open);
        assert!(state.prev_samples.is_empty());
        assert!(state.prev_sampled_at_ms.is_none());
        assert_eq!(state.badge_label(), "CPU — · —");
        assert!(state.breakdown().is_none());
        assert!((2_500..=3_000).contains(&SYSTEM_METRICS_POLL_INTERVAL_MS));
        assert_eq!(
            SYSTEM_METRICS_POLL_INTERVAL,
            Duration::from_millis(SYSTEM_METRICS_POLL_INTERVAL_MS)
        );
    }

    #[test]
    fn popover_state_transitions_work_as_expected() {
        let mut state = SystemMetricsState::new();
        assert!(!state.popover_open);

        state.toggle_popover();
        assert!(state.popover_open);

        state.open_popover();
        assert!(state.popover_open);

        state.toggle_popover();
        assert!(!state.popover_open);

        state.close_popover();
        assert!(!state.popover_open);

        state.open_popover();
        assert!(state.popover_open);

        state.close_popover();
        assert!(!state.popover_open);
    }

    #[test]
    fn first_sample_has_no_cpu_spike_and_safe_badge_label() {
        let mut state = SystemMetricsState::new();
        let samples = vec![
            raw(100, 1, "agent-desk", 50_000, 20_000, 300),
            raw(101, 100, "git", 10_000, 5_000, 120),
            raw(999, 1, "unrelated", 99_000, 99_000, 900),
        ];

        let snapshot = state
            .apply_sample(100, &samples, 10_000)
            .expect("root sample present");
        assert_eq!(snapshot.sampled_at_ms, 10_000);
        assert_eq!(snapshot.total_cpu_percent, None);
        assert_eq!(snapshot.self_metric.cpu_percent, None);
        assert_eq!(snapshot.self_metric.memory_bytes, 300 * MIB);
        assert_eq!(snapshot.total_memory_bytes, 420 * MIB);
        assert_eq!(snapshot.children.len(), 1);
        assert_eq!(snapshot.children[0].cpu_percent, None);
        assert_eq!(state.prev_sampled_at_ms, Some(10_000));
        assert_eq!(state.prev_samples.len(), 2);
        assert_eq!(state.badge_label(), "CPU — · 420 MB");

        let breakdown = state.breakdown().expect("breakdown available");
        assert_eq!(breakdown.subprocesses.count, 1);
        assert_eq!(breakdown.subprocesses.total_cpu_percent, None);
        assert_eq!(breakdown.subprocesses.total_memory_bytes, 120 * MIB);
    }

    #[test]
    fn second_sample_computes_accurate_cpu_deltas_and_prunes_exited_pids() {
        let mut state = SystemMetricsState::new();
        let first = vec![
            raw(100, 1, "agent-desk", 1_000, 500, 250),
            raw(101, 100, "node", 2_000, 1_000, 400),
            raw(102, 100, "exiting", 500, 100, 50),
        ];
        state.apply_sample(100, &first, 1_000).expect("first tick");

        // 2000ms elapsed:
        // agent-desk: +60ms user + 20ms sys = 80ms / 2000ms = 4%
        // node: +160ms user + 40ms sys = 200ms / 2000ms = 10%
        // worker (new): no previous sample => None
        // exiting (pid 102): gone => pruned from prev_samples
        let second = vec![
            raw(100, 1, "agent-desk", 1_060, 520, 260),
            raw(101, 100, "node", 2_160, 1_040, 420),
            raw(103, 100, "worker", 10, 5, 80),
        ];
        let snapshot = state
            .apply_sample(100, &second, 3_000)
            .expect("second tick");

        let self_cpu = snapshot.self_metric.cpu_percent.expect("self cpu delta");
        assert!((self_cpu - 4.0).abs() < 1e-9, "got {self_cpu}");

        let total_cpu = snapshot.total_cpu_percent.expect("total cpu delta");
        assert!((total_cpu - 14.0).abs() < 1e-9, "got {total_cpu}");
        assert_eq!(snapshot.total_memory_bytes, 760 * MIB);

        // New worker must have None CPU on its first appearance
        let worker = snapshot
            .children
            .iter()
            .find(|c| c.pid == 103)
            .expect("worker present");
        assert_eq!(worker.cpu_percent, None);

        assert_eq!(state.badge_label(), "CPU 14% · 760 MB");

        // Verify exited PID pruned and new PID recorded
        assert!(!state.prev_samples.contains_key(&102));
        assert!(state.prev_samples.contains_key(&103));
        assert_eq!(state.prev_samples.len(), 3);

        let breakdown = state.breakdown().expect("breakdown");
        assert_eq!(breakdown.subprocesses.count, 2);
        let sub_cpu = breakdown
            .subprocesses
            .total_cpu_percent
            .expect("subprocess cpu");
        assert!((sub_cpu - 10.0).abs() < 1e-9, "got {sub_cpu}");
        assert_eq!(breakdown.subprocesses.total_memory_bytes, 500 * MIB);
    }

    #[test]
    fn breakdown_sorts_children_by_memory_bytes_descending_with_pid_tie_breaker() {
        let mut state = SystemMetricsState::new();
        let samples = vec![
            raw(100, 1, "agent-desk", 100, 50, 200),
            raw(202, 100, "small", 10, 0, 50),
            raw(205, 100, "tie-high-pid", 10, 0, 300),
            raw(201, 100, "tie-low-pid", 10, 0, 300),
            raw(203, 100, "largest", 10, 0, 600),
        ];
        state.apply_sample(100, &samples, 1_000).expect("sample");

        let breakdown = state.breakdown().expect("breakdown");
        let ordered: Vec<(u32, u64)> = breakdown
            .children
            .iter()
            .map(|c| (c.pid, c.memory_bytes))
            .collect();
        assert_eq!(
            ordered,
            vec![
                (203, 600 * MIB),
                (201, 300 * MIB),
                (205, 300 * MIB),
                (202, 50 * MIB),
            ]
        );
        assert_eq!(breakdown.main_process.pid, 100);
        assert!(breakdown.main_process.is_self);
        assert_eq!(breakdown.subprocesses.count, 4);
        assert_eq!(breakdown.subprocesses.total_memory_bytes, 1_250 * MIB);
        assert_eq!(breakdown.total_memory_bytes, 1_450 * MIB);
    }

    #[test]
    fn apply_sample_with_missing_root_preserves_previous_state() {
        let mut state = SystemMetricsState::new();
        let initial = vec![raw(100, 1, "agent-desk", 100, 50, 200)];
        state.apply_sample(100, &initial, 1_000).expect("initial");

        let missing_root = vec![raw(999, 1, "other", 100, 50, 500)];
        assert!(state.apply_sample(100, &missing_root, 2_000).is_none());
        assert_eq!(state.prev_sampled_at_ms, Some(1_000));
        assert_eq!(
            state
                .snapshot
                .as_ref()
                .expect("kept snapshot")
                .total_memory_bytes,
            200 * MIB
        );
    }

    #[test]
    fn breakdown_sorts_even_when_snapshot_was_set_directly() {
        let mut state = SystemMetricsState::new();
        state.snapshot = Some(SystemMetricsSnapshot {
            sampled_at_ms: 5_000,
            total_cpu_percent: Some(9.0),
            total_memory_bytes: 550 * MIB,
            self_metric: ProcessMetric {
                pid: 100,
                ppid: 1,
                name: "agent-desk".to_string(),
                cpu_percent: Some(3.0),
                memory_bytes: 200 * MIB,
                is_self: true,
            },
            children: vec![
                ProcessMetric {
                    pid: 102,
                    ppid: 100,
                    name: "small".to_string(),
                    cpu_percent: Some(1.0),
                    memory_bytes: 50 * MIB,
                    is_self: false,
                },
                ProcessMetric {
                    pid: 101,
                    ppid: 100,
                    name: "big".to_string(),
                    cpu_percent: Some(5.0),
                    memory_bytes: 300 * MIB,
                    is_self: false,
                },
            ],
        });

        let breakdown = state.breakdown().expect("breakdown");
        let pids: Vec<u32> = breakdown.children.iter().map(|c| c.pid).collect();
        assert_eq!(pids, vec![101, 102]);
        assert_eq!(breakdown.subprocesses.count, 2);
        assert_eq!(breakdown.subprocesses.total_cpu_percent, Some(6.0));
        assert_eq!(breakdown.subprocesses.total_memory_bytes, 350 * MIB);
    }

    #[test]
    fn backwards_or_same_timestamp_produces_none_cpu_without_panic() {
        let mut state = SystemMetricsState::new();
        let first = vec![raw(100, 1, "agent-desk", 1_000, 500, 200)];
        state.apply_sample(100, &first, 5_000).expect("first");

        let same_time = vec![raw(100, 1, "agent-desk", 1_200, 600, 210)];
        let snap_same = state
            .apply_sample(100, &same_time, 5_000)
            .expect("same time");
        assert_eq!(snap_same.total_cpu_percent, None);

        let backwards = vec![raw(100, 1, "agent-desk", 1_300, 650, 220)];
        let snap_back = state
            .apply_sample(100, &backwards, 4_000)
            .expect("backwards");
        assert_eq!(snap_back.total_cpu_percent, None);
    }

    #[test]
    fn resolve_child_action_matches_exact_pid_and_idle_state() {
        let procs = vec![
            AgentProcessInfo {
                agent_type: "opencode".to_string(),
                pid: 4200,
                is_idle: true,
            },
            AgentProcessInfo {
                agent_type: "codex".to_string(),
                pid: 4300,
                is_idle: false,
            },
        ];

        assert_eq!(
            resolve_child_action(9999, &procs),
            ChildProcessActionState::None
        );
        assert_eq!(
            resolve_child_action(4200, &procs),
            ChildProcessActionState::Idle {
                agent_type: "opencode".to_string(),
            }
        );
        assert_eq!(
            resolve_child_action(4300, &procs),
            ChildProcessActionState::Busy {
                agent_type: "codex".to_string(),
            }
        );
    }
}
