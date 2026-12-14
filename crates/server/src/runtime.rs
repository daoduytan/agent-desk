use std::fmt;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread::{self, JoinHandle};

use agent_desk_core::AppInfo;
use agent_desk_core::acp::{AcpEvent, AcpManager};
use agent_desk_core::keepawake::KeepAwakeManager;
use agent_desk_core::network::{AccessEndpoint, AccessUrlKind, discover_access_endpoints};
use agent_desk_core::settings_store::SettingsStore;
use agent_desk_core::workspace::WorkspacePaths;
use tokio::sync::{broadcast, mpsc as tokio_mpsc, watch};

use crate::hook_bridge::HookBridge;
use crate::live::{ServerLiveState, WsServerMessage};
use crate::push::{DEFAULT_VAPID_SUBJECT, PushPayload, PushService};
use crate::routes::{
    AppServerState, ServerUiEvent, build_permission_push_payload, build_router, emit_ui_event_to,
    now_epoch_ms, read_unpoisoned, wait_for_shutdown, write_unpoisoned,
};
use crate::{ServerConfig, ServerRuntimeStatus};

const WS_BROADCAST_CAPACITY: usize = 256;

/// Handle to a running embedded HTTP/WebSocket server background thread.
pub struct EmbeddedServerHandle {
    status: ServerRuntimeStatus,
    local_addr: SocketAddr,
    shutdown_tx: watch::Sender<bool>,
    ws_tx: broadcast::Sender<WsServerMessage>,
    access_urls: Arc<RwLock<Vec<AccessEndpoint>>>,
    ui_event_tx: Arc<Mutex<Vec<mpsc::Sender<ServerUiEvent>>>>,
    http_thread: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for EmbeddedServerHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmbeddedServerHandle")
            .field("status", &self.status)
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

impl EmbeddedServerHandle {
    /// Returns the runtime startup status reported for this server instance.
    pub fn status(&self) -> ServerRuntimeStatus {
        self.status.clone()
    }

    /// Returns the bound local socket address (including resolved port when bound to `:0`).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns the currently discovered phone/local access URLs for this server.
    pub fn access_urls(&self) -> Vec<AccessEndpoint> {
        read_unpoisoned(&self.access_urls).clone()
    }

    /// Subscribes to out-of-band server UI events over a standard `mpsc::Receiver`.
    ///
    /// If the server has already shut down, returns an immediately disconnected receiver.
    pub fn subscribe_ui_events(&self) -> mpsc::Receiver<ServerUiEvent> {
        let (tx, rx) = mpsc::channel();
        let mut guard = match self.ui_event_tx.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if !*self.shutdown_tx.borrow() {
            guard.push(tx);
        }
        rx
    }

    /// Broadcasts a desktop-initiated Keep-Awake change to all connected WebSocket clients.
    pub fn broadcast_keep_awake(&self, enabled: bool) {
        let _ = self.ws_tx.send(WsServerMessage::KeepAwakeChanged {
            keep_awake: enabled,
        });
    }

    /// Idempotently signals graceful shutdown to Axum and all active WebSocket connections,
    /// closes UI event subscribers, and joins the HTTP runtime thread without blocking on the ACP bridge thread.
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        {
            let mut guard = match self.ui_event_tx.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.clear();
        }
        let thread_handle = match self.http_thread.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(handle) = thread_handle {
            let _ = handle.join();
        }
    }
}

impl Drop for EmbeddedServerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Starts the embedded Axum HTTP/WebSocket server using production validation (`port` must be `1..=65535`).
pub fn start_embedded_server(
    config: ServerConfig,
    paths: WorkspacePaths,
    acp: Arc<AcpManager>,
    app_info: AppInfo,
    keep_awake: Arc<KeepAwakeManager>,
    settings_store: Option<Arc<SettingsStore>>,
) -> Result<EmbeddedServerHandle, String> {
    start_inner(
        config,
        paths,
        acp,
        app_info,
        keep_awake,
        settings_store,
        false,
        true,
    )
}

/// Starts the embedded Axum HTTP/WebSocket server allowing ephemeral port `0` (intended for loopback tests).
pub fn start_embedded_server_on_ephemeral_port(
    config: ServerConfig,
    paths: WorkspacePaths,
    acp: Arc<AcpManager>,
    app_info: AppInfo,
    keep_awake: Arc<KeepAwakeManager>,
    settings_store: Option<Arc<SettingsStore>>,
) -> Result<EmbeddedServerHandle, String> {
    start_inner(
        config,
        paths,
        acp,
        app_info,
        keep_awake,
        settings_store,
        true,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn start_inner(
    config: ServerConfig,
    paths: WorkspacePaths,
    acp: Arc<AcpManager>,
    app_info: AppInfo,
    keep_awake: Arc<KeepAwakeManager>,
    settings_store: Option<Arc<SettingsStore>>,
    allow_ephemeral_port: bool,
    discover_network: bool,
) -> Result<EmbeddedServerHandle, String> {
    config.validate_for_bind(allow_ephemeral_port)?;

    let bind_addr_str = config.bind_addr();
    let std_listener = std::net::TcpListener::bind(&bind_addr_str)
        .map_err(|err| format!("failed to bind {bind_addr_str}: {err}"))?;
    std_listener
        .set_nonblocking(true)
        .map_err(|err| format!("failed to configure nonblocking listener: {err}"))?;
    let actual_addr = std_listener
        .local_addr()
        .map_err(|err| format!("failed to resolve bound address: {err}"))?;

    let local_url = config.local_url_for_port(actual_addr.port());
    let status = ServerRuntimeStatus::Running {
        local_url: local_url.clone(),
        bind_addr: actual_addr.to_string(),
        auth_enabled: config.has_auth_token(),
    };

    let acp_rx = acp.subscribe();
    let (ws_tx, _) = broadcast::channel::<WsServerMessage>(WS_BROADCAST_CAPACITY);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let live = Arc::new(RwLock::new(ServerLiveState::default()));
    let access_urls = Arc::new(RwLock::new(vec![AccessEndpoint {
        kind: AccessUrlKind::Local,
        label: "Local".to_string(),
        url: local_url,
    }]));
    let ui_event_tx: Arc<Mutex<Vec<mpsc::Sender<ServerUiEvent>>>> =
        Arc::new(Mutex::new(Vec::new()));

    let allow_loopback_push = allow_ephemeral_port;
    let vapid_subject = std::env::var("AGENT_DESK_VAPID_SUBJECT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_VAPID_SUBJECT.to_string());
    let push = settings_store
        .as_ref()
        .and_then(|store| {
            PushService::new(Arc::clone(store), vapid_subject, allow_loopback_push).ok()
        })
        .map(Arc::new);
    let initial_remote_intercept = settings_store
        .as_ref()
        .and_then(|store| store.get_remote_intercept().ok())
        .unwrap_or(false);
    let hook_bridge = Arc::new(HookBridge::new(initial_remote_intercept));

    let (push_tx, push_rx_opt) = if push.is_some() {
        let (tx, rx) = tokio_mpsc::unbounded_channel::<PushPayload>();
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };

    let state = Arc::new(AppServerState {
        config,
        paths,
        acp,
        app_info,
        live: Arc::clone(&live),
        ws_tx: ws_tx.clone(),
        shutdown_rx: shutdown_rx.clone(),
        keep_awake,
        settings_store,
        access_urls: Arc::clone(&access_urls),
        ui_event_tx: Arc::clone(&ui_event_tx),
        push: push.clone(),
        push_tx: push_tx.clone(),
        hook_bridge,
    });

    let bridge_live = Arc::clone(&live);
    let bridge_ws_tx = ws_tx.clone();
    let bridge_shutdown_rx = shutdown_rx.clone();
    let bridge_push_tx = push_tx;
    thread::Builder::new()
        .name("agent-desk-acp-bridge".to_string())
        .spawn(move || {
            while let Ok(event) = acp_rx.recv() {
                if *bridge_shutdown_rx.borrow() {
                    break;
                }
                let maybe_push = push_payload_for_acp_event(&event);
                {
                    let mut guard = write_unpoisoned(&bridge_live);
                    guard.apply_acp_event(&event, now_epoch_ms());
                    let _ = bridge_ws_tx.send(WsServerMessage::AcpEvent { event });
                }
                if let (Some(tx), Some(payload)) = (&bridge_push_tx, maybe_push) {
                    let _ = tx.send(payload);
                }
            }
        })
        .map_err(|err| format!("failed to spawn agent-desk-acp-bridge thread: {err}"))?;

    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    let mut serve_shutdown_rx = shutdown_rx.clone();
    let mut push_shutdown_rx = shutdown_rx.clone();
    let http_thread = match thread::Builder::new()
        .name("agent-desk-http".to_string())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    let _ = ready_tx.send(Err(format!("failed to build tokio runtime: {err}")));
                    return;
                }
            };

            runtime.block_on(async move {
                let tokio_listener = match tokio::net::TcpListener::from_std(std_listener) {
                    Ok(listener) => listener,
                    Err(err) => {
                        let _ = ready_tx.send(Err(format!(
                            "failed to convert listener into tokio listener: {err}"
                        )));
                        return;
                    }
                };

                let push_worker =
                    if let (Some(push_service), Some(mut push_rx)) = (push, push_rx_opt) {
                        Some(tokio::spawn(async move {
                            loop {
                                let next_payload = tokio::select! {
                                    biased;
                                    _ = wait_for_shutdown(&mut push_shutdown_rx) => break,
                                    maybe_payload = push_rx.recv() => maybe_payload,
                                };
                                let Some(payload) = next_payload else {
                                    break;
                                };
                                tokio::select! {
                                    biased;
                                    _ = wait_for_shutdown(&mut push_shutdown_rx) => break,
                                    _ = push_service.send_all(payload, false) => {}
                                }
                            }
                        }))
                    } else {
                        None
                    };

                let router = build_router(state);
                let _ = ready_tx.send(Ok(()));

                let _ = axum::serve(
                    tokio_listener,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .with_graceful_shutdown(async move {
                    wait_for_shutdown(&mut serve_shutdown_rx).await;
                })
                .await;

                if let Some(worker) = push_worker {
                    worker.abort();
                }
            });
        }) {
        Ok(handle) => handle,
        Err(err) => {
            let _ = shutdown_tx.send(true);
            return Err(format!("failed to spawn agent-desk-http thread: {err}"));
        }
    };

    match ready_rx.recv() {
        Ok(Ok(())) => {
            if discover_network {
                let discover_port = actual_addr.port();
                let discover_urls = Arc::clone(&access_urls);
                let discover_ui_tx = Arc::clone(&ui_event_tx);
                let discover_shutdown_rx = shutdown_rx;
                let _ = thread::Builder::new()
                    .name("agent-desk-net-discover".to_string())
                    .spawn(move || {
                        if *discover_shutdown_rx.borrow() {
                            return;
                        }
                        let urls = discover_access_endpoints(discover_port);
                        if *discover_shutdown_rx.borrow() {
                            return;
                        }
                        {
                            let mut guard = write_unpoisoned(&discover_urls);
                            *guard = urls.clone();
                        }
                        emit_ui_event_to(&discover_ui_tx, ServerUiEvent::AccessUrlsUpdated(urls));
                    });
            }

            Ok(EmbeddedServerHandle {
                status,
                local_addr: actual_addr,
                shutdown_tx,
                ws_tx,
                access_urls,
                ui_event_tx,
                http_thread: Mutex::new(Some(http_thread)),
            })
        }
        Ok(Err(err)) => {
            let _ = shutdown_tx.send(true);
            let _ = http_thread.join();
            Err(err)
        }
        Err(_) => {
            let _ = shutdown_tx.send(true);
            let _ = http_thread.join();
            Err("embedded HTTP server thread exited before becoming ready".to_string())
        }
    }
}

fn push_payload_for_acp_event(event: &AcpEvent) -> Option<PushPayload> {
    match event {
        AcpEvent::PermissionRequested(info) => Some(build_permission_push_payload(info)),
        AcpEvent::TurnCompleted {
            session_id,
            cancelled: false,
            error,
        } => match error {
            Some(err) => Some(PushPayload {
                title: "❌ Agent gặp lỗi".to_string(),
                body: err.clone(),
                tag: format!("err-{session_id}"),
                url: format!("/#/session/{session_id}"),
                kind: "error".to_string(),
                session_id: session_id.clone(),
            }),
            None => Some(PushPayload {
                title: "✅ Agent đã hoàn tất".to_string(),
                body: "Phiên làm việc đã trả lời xong.".to_string(),
                tag: format!("done-{session_id}"),
                url: format!("/#/session/{session_id}"),
                kind: "done".to_string(),
                session_id: session_id.clone(),
            }),
        },
        _ => None,
    }
}
