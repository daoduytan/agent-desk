//! Core system metrics models, pure process-tree/CPU helpers, and display formatters.

use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};

/// CPU and memory usage for a single process.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessMetric {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub cpu_percent: Option<f64>,
    pub memory_bytes: u64,
    pub is_self: bool,
}

/// Aggregated metrics snapshot for the app process and its descendant tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemMetricsSnapshot {
    pub sampled_at_ms: i64,
    pub total_cpu_percent: Option<f64>,
    pub total_memory_bytes: u64,
    pub self_metric: ProcessMetric,
    pub children: Vec<ProcessMetric>,
}

/// Raw OS process sample before tree filtering and CPU delta calculation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawProcessSample {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub cpu_user_ns: u64,
    pub cpu_system_ns: u64,
    pub memory_bytes: u64,
}

impl RawProcessSample {
    /// Returns the combined user + system CPU time in nanoseconds.
    pub fn total_cpu_ns(&self) -> u64 {
        self.cpu_user_ns.saturating_add(self.cpu_system_ns)
    }

    /// Converts this raw sample into a [`CpuSamplePoint`] at `sampled_at_ns`.
    pub fn cpu_sample_point(&self, sampled_at_ns: u64) -> CpuSamplePoint {
        CpuSamplePoint {
            total_user_ns: self.cpu_user_ns,
            total_system_ns: self.cpu_system_ns,
            sampled_at_ns,
        }
    }
}

/// Cumulative CPU time counter captured at a monotonic timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuSamplePoint {
    pub total_user_ns: u64,
    pub total_system_ns: u64,
    pub sampled_at_ns: u64,
}

impl CpuSamplePoint {
    /// Returns the combined user + system CPU time in nanoseconds.
    pub fn total_cpu_ns(self) -> u64 {
        self.total_user_ns.saturating_add(self.total_system_ns)
    }
}

/// Collects all descendant processes of `root_pid` using BFS over `ppid` links.
///
/// The root process itself is excluded. Missing parents and `ppid` cycles are
/// handled safely without looping infinitely.
pub fn collect_descendants(root_pid: u32, samples: &[RawProcessSample]) -> Vec<&RawProcessSample> {
    let mut children_by_ppid: HashMap<u32, Vec<&RawProcessSample>> = HashMap::new();
    for sample in samples {
        children_by_ppid
            .entry(sample.ppid)
            .or_default()
            .push(sample);
    }

    let mut visited: HashSet<u32> = HashSet::new();
    visited.insert(root_pid);

    let mut queue: VecDeque<u32> = VecDeque::new();
    queue.push_back(root_pid);

    let mut descendants = Vec::new();
    while let Some(parent_pid) = queue.pop_front() {
        let Some(children) = children_by_ppid.get(&parent_pid) else {
            continue;
        };
        for child in children {
            if visited.insert(child.pid) {
                descendants.push(*child);
                queue.push_back(child.pid);
            }
        }
    }

    descendants
}

/// Computes CPU usage percentage from two cumulative [`CpuSamplePoint`] readings.
///
/// Returns `None` when there is no previous sample, when `dt == 0`, when the
/// timestamp moves backwards, or when the cumulative CPU counter resets/decreases.
/// Values may exceed `100.0` on multi-core systems.
pub fn compute_cpu_percent(prev: Option<CpuSamplePoint>, curr: CpuSamplePoint) -> Option<f64> {
    let prev = prev?;
    let dt_ns = curr.sampled_at_ns.checked_sub(prev.sampled_at_ns)?;
    if dt_ns == 0 {
        return None;
    }

    let dcpu_ns = curr.total_cpu_ns().checked_sub(prev.total_cpu_ns())?;
    let pct = (dcpu_ns as f64 / dt_ns as f64) * 100.0;
    if pct.is_finite() && pct >= 0.0 {
        Some(pct)
    } else {
        None
    }
}

/// Formats an optional CPU percentage for compact UI display (e.g., `4%`, `—`).
pub fn format_cpu_percent(cpu_percent: Option<f64>) -> String {
    match cpu_percent {
        Some(v) if v.is_finite() && v >= 0.0 => format!("{:.0}%", v.round()),
        _ => "—".to_string(),
    }
}

/// Formats a byte count into a human-readable string (e.g., `680 MB`, `1.5 GB`).
pub fn format_memory_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;

    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < MIB {
        format!("{} KB", bytes / KIB)
    } else if bytes < GIB {
        format!("{:.0} MB", bytes as f64 / MIB as f64)
    } else {
        format!("{:.1} GB", bytes as f64 / GIB as f64)
    }
}

/// Formats a compact status badge combining CPU and memory (e.g., `CPU 4% · 680 MB`).
pub fn format_metrics_badge(cpu_percent: Option<f64>, memory_bytes: u64) -> String {
    format!(
        "CPU {} · {}",
        format_cpu_percent(cpu_percent),
        format_memory_bytes(memory_bytes)
    )
}

/// Samples a single process by PID using native OS APIs.
///
/// On macOS this queries `libproc` (`PROC_PIDTBSDINFO`, `PROC_PIDTASKINFO`, and
/// `proc_pid_rusage` for physical footprint with fallback to `pti_resident_size`).
/// Returns `None` if the process exited, is unreadable due to permissions, or on
/// non-macOS targets.
pub fn sample_process(pid: u32) -> Option<RawProcessSample> {
    platform::sample_process(pid)
}

/// Samples all currently visible processes on the host.
///
/// Processes that exit mid-scan or return permission errors are silently skipped
/// so the rest of the snapshot remains usable. Returns an empty vector on
/// non-macOS targets.
pub fn sample_all_processes() -> Vec<RawProcessSample> {
    platform::sample_all_processes()
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::CStr;
    use std::mem;
    use std::ptr;
    use std::sync::OnceLock;

    use super::RawProcessSample;

    /// Returns the cached Mach absolute timebase ratio `(numer, denom)` used to
    /// convert `proc_taskinfo` CPU ticks (`pti_total_user`, `pti_total_system`)
    /// into nanoseconds on both Apple Silicon and Intel Macs.
    ///
    /// Falls back to `(1, 1)` if `mach_timebase_info` fails or reports `denom == 0`.
    #[allow(deprecated)]
    fn mach_timebase_ratio() -> (u64, u64) {
        static RATIO: OnceLock<(u64, u64)> = OnceLock::new();
        *RATIO.get_or_init(|| {
            let mut info = libc::mach_timebase_info { numer: 0, denom: 0 };
            // SAFETY: `info` is a valid, properly aligned mutable `mach_timebase_info`.
            let kr = unsafe { libc::mach_timebase_info(&mut info) };
            if kr == 0 && info.numer > 0 && info.denom > 0 {
                (u64::from(info.numer), u64::from(info.denom))
            } else {
                (1, 1)
            }
        })
    }

    /// Converts Mach absolute time ticks to nanoseconds without intermediate overflow.
    fn ticks_to_ns(ticks: u64, numer: u64, denom: u64) -> u64 {
        if denom == 0 {
            return ticks;
        }
        let ns = (u128::from(ticks) * u128::from(numer)) / u128::from(denom);
        u64::try_from(ns).unwrap_or(u64::MAX)
    }

    /// Queries the kernel for all currently running PIDs via `proc_listallpids`.
    ///
    /// Allocates extra headroom over the initial probe count to reduce the chance
    /// of truncating newly spawned processes between the two syscalls.
    fn list_all_pids() -> Vec<u32> {
        // SAFETY: Passing a null buffer and size 0 asks `proc_listallpids` for the
        // approximate number of active PIDs without writing any memory.
        let estimated = unsafe { libc::proc_listallpids(ptr::null_mut(), 0) };
        if estimated <= 0 {
            return Vec::new();
        }

        let capacity = (estimated as usize).saturating_add(64);
        let Some(buffer_bytes) = capacity
            .checked_mul(mem::size_of::<libc::pid_t>())
            .and_then(|n| libc::c_int::try_from(n).ok())
        else {
            return Vec::new();
        };

        let mut pids: Vec<libc::pid_t> = vec![0; capacity];
        // SAFETY: `pids` is uniquely owned and `buffer_bytes` equals its exact byte length.
        let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), buffer_bytes) };
        if count <= 0 {
            return Vec::new();
        }

        let filled = (count as usize).min(pids.len());
        pids.into_iter()
            .take(filled)
            .filter_map(|pid| u32::try_from(pid).ok().filter(|&p| p > 0))
            .collect()
    }

    /// Reads BSD process metadata (`ppid`, `pbi_name`, `pbi_comm`) via `PROC_PIDTBSDINFO`.
    ///
    /// Returns `None` if the process exited, is unreadable, or returned a short read.
    fn read_proc_bsdinfo(pid: u32) -> Option<libc::proc_bsdinfo> {
        let raw_pid = libc::c_int::try_from(pid).ok()?;
        let expected = libc::c_int::try_from(mem::size_of::<libc::proc_bsdinfo>()).ok()?;
        let mut info: libc::proc_bsdinfo = unsafe { mem::zeroed() };
        // SAFETY: `info` is a zero-initialized `proc_bsdinfo` and `expected` is its exact size.
        let ret = unsafe {
            libc::proc_pidinfo(
                raw_pid,
                libc::PROC_PIDTBSDINFO,
                0,
                (&raw mut info).cast(),
                expected,
            )
        };
        if ret == expected { Some(info) } else { None }
    }

    /// Reads Mach task counters (`pti_resident_size`, `pti_total_user`, `pti_total_system`)
    /// via `PROC_PIDTASKINFO`.
    ///
    /// Returns `None` if the process exited, is unreadable, or returned a short read.
    fn read_proc_taskinfo(pid: u32) -> Option<libc::proc_taskinfo> {
        let raw_pid = libc::c_int::try_from(pid).ok()?;
        let expected = libc::c_int::try_from(mem::size_of::<libc::proc_taskinfo>()).ok()?;
        let mut info: libc::proc_taskinfo = unsafe { mem::zeroed() };
        // SAFETY: `info` is a zero-initialized `proc_taskinfo` and `expected` is its exact size.
        let ret = unsafe {
            libc::proc_pidinfo(
                raw_pid,
                libc::PROC_PIDTASKINFO,
                0,
                (&raw mut info).cast(),
                expected,
            )
        };
        if ret == expected { Some(info) } else { None }
    }

    /// Reads `ri_phys_footprint` via `proc_pid_rusage(RUSAGE_INFO_V0)`.
    ///
    /// On macOS, `ri_phys_footprint` closely matches Activity Monitor's "Memory"
    /// column (dirty + compressed memory), whereas `pti_resident_size` (RSS) also
    /// includes shared clean pages. Callers prefer `ri_phys_footprint` when
    /// available and fall back to `pti_resident_size` when `proc_pid_rusage` fails
    /// (for example due to `EPERM` on processes owned by other users).
    fn read_phys_footprint(pid: u32) -> Option<u64> {
        let raw_pid = libc::c_int::try_from(pid).ok()?;
        let mut info: libc::rusage_info_v0 = unsafe { mem::zeroed() };
        // SAFETY: `info` is a valid zero-initialized `rusage_info_v0` matching `RUSAGE_INFO_V0`.
        let ret = unsafe {
            libc::proc_pid_rusage(
                raw_pid,
                libc::RUSAGE_INFO_V0,
                (&raw mut info).cast::<libc::rusage_info_t>(),
            )
        };
        if ret == 0 && info.ri_phys_footprint > 0 {
            Some(info.ri_phys_footprint)
        } else {
            None
        }
    }

    /// Converts a fixed-size C character buffer (possibly without a trailing NUL)
    /// into a trimmed Rust `String`.
    fn c_char_buf_to_string(buf: &[libc::c_char]) -> String {
        let bytes: Vec<u8> = buf
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();
        if bytes.is_empty() {
            return String::new();
        }
        // Safe because we stopped at the first NUL byte.
        let mut with_nul = bytes;
        with_nul.push(0);
        match CStr::from_bytes_with_nul(&with_nul) {
            Ok(cstr) => cstr.to_string_lossy().trim().to_string(),
            Err(_) => String::new(),
        }
    }

    pub(super) fn sample_process(pid: u32) -> Option<RawProcessSample> {
        let bsd = read_proc_bsdinfo(pid)?;
        let task = read_proc_taskinfo(pid)?;

        let name = {
            let full = c_char_buf_to_string(&bsd.pbi_name);
            if full.is_empty() {
                c_char_buf_to_string(&bsd.pbi_comm)
            } else {
                full
            }
        };

        let (numer, denom) = mach_timebase_ratio();
        let cpu_user_ns = ticks_to_ns(task.pti_total_user, numer, denom);
        let cpu_system_ns = ticks_to_ns(task.pti_total_system, numer, denom);

        // Prefer Activity Monitor-aligned physical footprint; fall back to RSS.
        let memory_bytes = read_phys_footprint(pid).unwrap_or(task.pti_resident_size);

        Some(RawProcessSample {
            pid: bsd.pbi_pid,
            ppid: bsd.pbi_ppid,
            name,
            cpu_user_ns,
            cpu_system_ns,
            memory_bytes,
        })
    }

    pub(super) fn sample_all_processes() -> Vec<RawProcessSample> {
        list_all_pids()
            .into_iter()
            .filter_map(sample_process)
            .collect()
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::RawProcessSample;

    pub(super) fn sample_process(_pid: u32) -> Option<RawProcessSample> {
        None
    }

    pub(super) fn sample_all_processes() -> Vec<RawProcessSample> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(pid: u32, ppid: u32, name: &str) -> RawProcessSample {
        RawProcessSample {
            pid,
            ppid,
            name: name.to_string(),
            cpu_user_ns: 0,
            cpu_system_ns: 0,
            memory_bytes: 0,
        }
    }

    fn cpu_point(user_ms: u64, system_ms: u64, at_ms: u64) -> CpuSamplePoint {
        CpuSamplePoint {
            total_user_ns: user_ms * 1_000_000,
            total_system_ns: system_ms * 1_000_000,
            sampled_at_ns: at_ms * 1_000_000,
        }
    }

    #[test]
    fn collect_descendants_finds_multilevel_tree_and_excludes_root_and_unrelated() {
        let samples = vec![
            sample(1, 0, "launchd"),
            sample(100, 1, "agent-desk"),
            sample(101, 100, "git"),
            sample(102, 100, "node"),
            sample(201, 102, "esbuild"),
            sample(301, 201, "worker"),
            sample(999, 1, "other-app"),
            sample(1000, 999, "other-child"),
        ];

        let pids: Vec<u32> = collect_descendants(100, &samples)
            .into_iter()
            .map(|s| s.pid)
            .collect();
        assert_eq!(pids, vec![101, 102, 201, 301]);
    }

    #[test]
    fn collect_descendants_handles_cycles_and_missing_parents() {
        let samples = vec![
            // Self-loop on root
            sample(10, 10, "root"),
            // Child pointing to root and forming a 2-cycle back through root
            sample(20, 10, "child-a"),
            sample(30, 20, "child-b"),
            // Cycle among descendants
            sample(40, 30, "cycle-x"),
            sample(50, 40, "cycle-y"),
            // Inject another edge 50 -> 30 via duplicate pid entry
            sample(30, 50, "child-b-dup"),
            // Orphan whose parent does not exist
            sample(77, 9999, "orphan"),
            sample(78, 77, "orphan-child"),
        ];

        let pids: Vec<u32> = collect_descendants(10, &samples)
            .into_iter()
            .map(|s| s.pid)
            .collect();
        assert_eq!(pids, vec![20, 30, 40, 50]);
    }

    #[test]
    fn collect_descendants_returns_empty_when_root_missing() {
        let samples = vec![sample(20, 10, "child"), sample(30, 20, "grandchild")];
        assert!(collect_descendants(999, &samples).is_empty());
    }

    #[test]
    fn compute_cpu_percent_first_sample_is_none() {
        let curr = cpu_point(100, 50, 1_000);
        assert_eq!(compute_cpu_percent(None, curr), None);
    }

    #[test]
    fn compute_cpu_percent_normal_and_multicore_deltas() {
        let prev = cpu_point(100, 50, 1_000);
        // +30ms user + 10ms system over 1000ms = 4%
        let curr = cpu_point(130, 60, 2_000);
        let pct = compute_cpu_percent(Some(prev), curr).expect("valid delta");
        assert!((pct - 4.0).abs() < 1e-9, "got {pct}");

        // Multi-core: +2500ms total over 1000ms = 250%
        let multi = cpu_point(2_100, 550, 2_000);
        let multi_pct = compute_cpu_percent(Some(prev), multi).expect("valid multicore delta");
        assert!((multi_pct - 250.0).abs() < 1e-9, "got {multi_pct}");
    }

    #[test]
    fn compute_cpu_percent_guards_dt_zero_backwards_time_and_counter_reset() {
        let prev = cpu_point(500, 200, 2_000);
        // dt == 0
        assert_eq!(
            compute_cpu_percent(Some(prev), cpu_point(550, 200, 2_000)),
            None
        );
        // timestamp went backwards
        assert_eq!(
            compute_cpu_percent(Some(prev), cpu_point(550, 200, 1_500)),
            None
        );
        // total CPU counter decreased / reset
        assert_eq!(
            compute_cpu_percent(Some(prev), cpu_point(100, 50, 3_000)),
            None
        );
    }

    #[test]
    fn compute_cpu_percent_guards_overflow_without_panic() {
        let prev = CpuSamplePoint {
            total_user_ns: u64::MAX,
            total_system_ns: 100,
            sampled_at_ns: 1_000,
        };
        let curr = CpuSamplePoint {
            total_user_ns: u64::MAX,
            total_system_ns: 100,
            sampled_at_ns: 2_000,
        };
        let pct = compute_cpu_percent(Some(prev), curr).expect("saturated zero delta");
        assert_eq!(pct, 0.0);
        assert!(pct.is_finite());
    }

    #[test]
    fn format_cpu_percent_handles_none_normal_and_invalid_floats() {
        assert_eq!(format_cpu_percent(None), "—");
        assert_eq!(format_cpu_percent(Some(0.0)), "0%");
        assert_eq!(format_cpu_percent(Some(0.4)), "0%");
        assert_eq!(format_cpu_percent(Some(4.2)), "4%");
        assert_eq!(format_cpu_percent(Some(4.6)), "5%");
        assert_eq!(format_cpu_percent(Some(142.3)), "142%");
        assert_eq!(format_cpu_percent(Some(f64::NAN)), "—");
        assert_eq!(format_cpu_percent(Some(f64::INFINITY)), "—");
        assert_eq!(format_cpu_percent(Some(-1.0)), "—");
    }

    #[test]
    fn format_memory_bytes_formats_b_kb_mb_gb() {
        const KIB: u64 = 1024;
        const MIB: u64 = 1024 * KIB;
        const GIB: u64 = 1024 * MIB;

        assert_eq!(format_memory_bytes(0), "0 B");
        assert_eq!(format_memory_bytes(512), "512 B");
        assert_eq!(format_memory_bytes(4 * KIB), "4 KB");
        assert_eq!(format_memory_bytes(680 * MIB), "680 MB");
        assert_eq!(format_memory_bytes(1_536 * MIB), "1.5 GB");
        assert_eq!(format_memory_bytes(2 * GIB), "2.0 GB");
    }

    #[test]
    fn format_metrics_badge_matches_expected_format() {
        const MIB: u64 = 1024 * 1024;
        const GIB: u64 = 1024 * MIB;

        assert_eq!(
            format_metrics_badge(Some(4.0), 680 * MIB),
            "CPU 4% · 680 MB"
        );
        assert_eq!(format_metrics_badge(None, 680 * MIB), "CPU — · 680 MB");
        assert_eq!(
            format_metrics_badge(Some(12.4), 2 * GIB),
            "CPU 12% · 2.0 GB"
        );
    }

    #[test]
    fn snapshot_serializes_as_camel_case() {
        let snapshot = SystemMetricsSnapshot {
            sampled_at_ms: 1_700_000_000_000,
            total_cpu_percent: Some(4.0),
            total_memory_bytes: 680 * 1024 * 1024,
            self_metric: ProcessMetric {
                pid: 100,
                ppid: 1,
                name: "agent-desk".to_string(),
                cpu_percent: Some(4.0),
                memory_bytes: 680 * 1024 * 1024,
                is_self: true,
            },
            children: Vec::new(),
        };

        let json = serde_json::to_value(&snapshot).expect("serialize snapshot");
        assert_eq!(json["sampledAtMs"], 1_700_000_000_000_i64);
        assert_eq!(json["totalCpuPercent"], 4.0);
        assert_eq!(json["totalMemoryBytes"], 680 * 1024 * 1024_u64);
        assert_eq!(json["selfMetric"]["isSelf"], true);
        assert_eq!(json["children"].as_array().expect("array").len(), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_sample_self_returns_valid_invariants() {
        let my_pid = std::process::id();

        let direct = sample_process(my_pid).expect("sample current process");
        assert_eq!(direct.pid, my_pid);
        assert!(direct.memory_bytes > 0);
        assert!(!direct.name.is_empty());

        let all = sample_all_processes();
        let raw_self = all
            .into_iter()
            .find(|s| s.pid == my_pid)
            .expect("current process present in sample_all_processes()");

        let self_metric = ProcessMetric {
            pid: raw_self.pid,
            ppid: raw_self.ppid,
            name: raw_self.name,
            cpu_percent: None,
            memory_bytes: raw_self.memory_bytes,
            is_self: raw_self.pid == my_pid,
        };

        assert_eq!(self_metric.pid, my_pid);
        assert!(self_metric.is_self);
        assert!(self_metric.memory_bytes > 0);
        assert!(!self_metric.name.is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_sample_invalid_pid_returns_none() {
        assert!(sample_process(0).is_none());
        assert!(sample_process(u32::MAX).is_none());
    }
}
