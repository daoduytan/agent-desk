use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Default periodic interval for background quota refreshes (5 minutes).
pub const DEFAULT_QUOTA_POLL_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// Default minimum cooldown between event-driven quota refreshes (30 seconds).
pub const DEFAULT_QUOTA_EVENT_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct QuotaRefreshState {
    last_probe_started_at: Option<Instant>,
    in_flight: bool,
    pending_event_refresh: bool,
    shutdown: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NextAction {
    RunNow,
    Wait(Duration),
    Shutdown,
}

fn compute_next_action(
    state: &QuotaRefreshState,
    now: Instant,
    poll_interval: Duration,
    event_cooldown: Duration,
) -> NextAction {
    if state.shutdown {
        return NextAction::Shutdown;
    }
    let Some(last) = state.last_probe_started_at else {
        return NextAction::RunNow;
    };
    let elapsed = now.saturating_duration_since(last);
    if state.pending_event_refresh {
        if elapsed >= event_cooldown {
            return NextAction::RunNow;
        }
        return NextAction::Wait(event_cooldown.saturating_sub(elapsed));
    }
    if elapsed >= poll_interval {
        return NextAction::RunNow;
    }
    NextAction::Wait(poll_interval.saturating_sub(elapsed))
}

/// Coordinates startup, periodic, and event-driven quota refreshes without overlapping probes.
pub struct QuotaRefreshCoordinator {
    poll_interval: Duration,
    event_cooldown: Duration,
    state: Mutex<QuotaRefreshState>,
    condvar: Condvar,
}

impl QuotaRefreshCoordinator {
    pub fn new(poll_interval: Duration, event_cooldown: Duration) -> Self {
        Self {
            poll_interval,
            event_cooldown,
            state: Mutex::new(QuotaRefreshState {
                last_probe_started_at: None,
                in_flight: false,
                pending_event_refresh: false,
                shutdown: false,
            }),
            condvar: Condvar::new(),
        }
    }

    pub fn with_defaults() -> Self {
        Self::new(DEFAULT_QUOTA_POLL_INTERVAL, DEFAULT_QUOTA_EVENT_COOLDOWN)
    }

    /// Requests an event-driven refresh (coalesced by `event_cooldown`).
    pub fn request_refresh(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.shutdown {
            return;
        }
        guard.pending_event_refresh = true;
        self.condvar.notify_one();
    }

    /// Signals the background loop to exit immediately.
    pub fn shutdown(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.shutdown = true;
        self.condvar.notify_all();
    }

    #[allow(dead_code)]
    fn is_shutdown(&self) -> bool {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.shutdown
    }

    fn wait_until_next_run(&self) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let now = Instant::now();
            match compute_next_action(&guard, now, self.poll_interval, self.event_cooldown) {
                NextAction::Shutdown => return false,
                NextAction::RunNow if !guard.in_flight => {
                    guard.in_flight = true;
                    guard.last_probe_started_at = Some(now);
                    guard.pending_event_refresh = false;
                    return true;
                }
                NextAction::RunNow => {
                    guard = self.condvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                }
                NextAction::Wait(duration) => {
                    let (next_guard, _) = self
                        .condvar
                        .wait_timeout(guard, duration)
                        .unwrap_or_else(|e| e.into_inner());
                    guard = next_guard;
                }
            }
        }
    }

    fn finish_probe(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.in_flight = false;
        self.condvar.notify_all();
    }
}

/// Spawns the background quota refresh loop that runs once immediately, repeats every
/// `poll_interval`, and wakes early (with `event_cooldown` coalescing) on `request_refresh()`.
pub fn spawn_quota_refresh_loop<F>(
    coordinator: Arc<QuotaRefreshCoordinator>,
    mut probe_and_publish: F,
) -> Result<thread::JoinHandle<()>, String>
where
    F: FnMut() + Send + 'static,
{
    thread::Builder::new()
        .name("agent-desk-quota-refresher".to_string())
        .spawn(move || {
            while coordinator.wait_until_next_run() {
                probe_and_publish();
                coordinator.finish_probe();
            }
        })
        .map_err(|err| format!("failed to spawn agent-desk-quota-refresher thread: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    #[test]
    fn initial_probe_runs_immediately_without_waiting() {
        let now = Instant::now();
        let state = QuotaRefreshState {
            last_probe_started_at: None,
            in_flight: false,
            pending_event_refresh: false,
            shutdown: false,
        };
        assert_eq!(
            compute_next_action(
                &state,
                now,
                DEFAULT_QUOTA_POLL_INTERVAL,
                DEFAULT_QUOTA_EVENT_COOLDOWN,
            ),
            NextAction::RunNow
        );
    }

    #[test]
    fn periodic_wait_uses_remaining_poll_interval() {
        let start = Instant::now();
        let state = QuotaRefreshState {
            last_probe_started_at: Some(start),
            in_flight: false,
            pending_event_refresh: false,
            shutdown: false,
        };
        let elapsed = Duration::from_secs(120);
        assert_eq!(
            compute_next_action(
                &state,
                start + elapsed,
                DEFAULT_QUOTA_POLL_INTERVAL,
                DEFAULT_QUOTA_EVENT_COOLDOWN,
            ),
            NextAction::Wait(DEFAULT_QUOTA_POLL_INTERVAL - elapsed)
        );
    }

    #[test]
    fn periodic_runs_when_interval_elapsed() {
        let start = Instant::now();
        let state = QuotaRefreshState {
            last_probe_started_at: Some(start),
            in_flight: false,
            pending_event_refresh: false,
            shutdown: false,
        };
        assert_eq!(
            compute_next_action(
                &state,
                start + DEFAULT_QUOTA_POLL_INTERVAL,
                DEFAULT_QUOTA_POLL_INTERVAL,
                DEFAULT_QUOTA_EVENT_COOLDOWN,
            ),
            NextAction::RunNow
        );
    }

    #[test]
    fn pending_event_waits_only_remaining_cooldown() {
        let start = Instant::now();
        let state = QuotaRefreshState {
            last_probe_started_at: Some(start),
            in_flight: false,
            pending_event_refresh: true,
            shutdown: false,
        };
        let elapsed = Duration::from_secs(12);
        assert_eq!(
            compute_next_action(
                &state,
                start + elapsed,
                DEFAULT_QUOTA_POLL_INTERVAL,
                DEFAULT_QUOTA_EVENT_COOLDOWN,
            ),
            NextAction::Wait(Duration::from_secs(18))
        );
    }

    #[test]
    fn pending_event_runs_immediately_after_cooldown() {
        let start = Instant::now();
        let state = QuotaRefreshState {
            last_probe_started_at: Some(start),
            in_flight: false,
            pending_event_refresh: true,
            shutdown: false,
        };
        assert_eq!(
            compute_next_action(
                &state,
                start + Duration::from_secs(30),
                DEFAULT_QUOTA_POLL_INTERVAL,
                DEFAULT_QUOTA_EVENT_COOLDOWN,
            ),
            NextAction::RunNow
        );
    }

    #[test]
    fn shutdown_takes_precedence_over_pending_event() {
        let now = Instant::now();
        let state = QuotaRefreshState {
            last_probe_started_at: None,
            in_flight: false,
            pending_event_refresh: true,
            shutdown: true,
        };
        assert_eq!(
            compute_next_action(
                &state,
                now,
                DEFAULT_QUOTA_POLL_INTERVAL,
                DEFAULT_QUOTA_EVENT_COOLDOWN,
            ),
            NextAction::Shutdown
        );
    }

    #[test]
    fn loop_runs_startup_coalesces_burst_events_and_shuts_down_cleanly() {
        let coordinator = Arc::new(QuotaRefreshCoordinator::new(
            Duration::from_secs(60),
            Duration::from_millis(80),
        ));
        let count = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();

        let count_clone = Arc::clone(&count);
        let handle = spawn_quota_refresh_loop(Arc::clone(&coordinator), move || {
            let n = count_clone.fetch_add(1, Ordering::SeqCst) + 1;
            let _ = tx.send(n);
        })
        .expect("spawn quota refresh loop");

        // 1. Startup probe runs immediately.
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("startup"), 1);

        // 2. Burst of 3 events inside cooldown coalesces into a single probe.
        coordinator.request_refresh();
        coordinator.request_refresh();
        coordinator.request_refresh();
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).expect("event"), 2);
        assert!(rx.recv_timeout(Duration::from_millis(120)).is_err());

        // 3. Shutdown exits the thread promptly.
        coordinator.shutdown();
        handle.join().expect("join quota refresher thread");
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }
}
