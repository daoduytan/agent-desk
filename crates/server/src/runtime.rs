use std::fmt;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread::{self, JoinHandle};

use agent_desk_core::AppInfo;
use agent_desk_core::acp::AcpManager;
use agent_desk_core::workspace::WorkspacePaths;
use tokio::sync::{broadcast, watch};

use crate::live::{ServerLiveState, WsServerMessage};
use crate::routes::{AppServerState, build_router, now_epoch_ms, write_unpoisoned};
use crate::{ServerConfig, ServerRuntimeStatus};

const WS_BROADCAST_CAPACITY: usize = 256;

/// Handle to a running embedded HTTP/WebSocket server background thread.
pub struct EmbeddedServerHandle {
    status: ServerRuntimeStatus,
    local_addr: SocketAddr,
    shutdown_tx: watch::Sender<bool>,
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

    /// Idempotently signals graceful shutdown to Axum and all active WebSocket connections,
    /// then joins the HTTP runtime thread without blocking on the ACP bridge thread.
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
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
) -> Result<EmbeddedServerHandle, String> {
    start_inner(config, paths, acp, app_info, false)
}

/// Starts the embedded Axum HTTP/WebSocket server allowing ephemeral port `0` (intended for loopback tests).
pub fn start_embedded_server_on_ephemeral_port(
    config: ServerConfig,
    paths: WorkspacePaths,
    acp: Arc<AcpManager>,
    app_info: AppInfo,
) -> Result<EmbeddedServerHandle, String> {
    start_inner(config, paths, acp, app_info, true)
}

fn start_inner(
    config: ServerConfig,
    paths: WorkspacePaths,
    acp: Arc<AcpManager>,
    app_info: AppInfo,
    allow_ephemeral_port: bool,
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

    let status = ServerRuntimeStatus::Running {
        local_url: config.local_url_for_port(actual_addr.port()),
        bind_addr: actual_addr.to_string(),
        auth_enabled: config.has_auth_token(),
    };

    let acp_rx = acp.subscribe();
    let (ws_tx, _ws_rx_keepalive) = broadcast::channel::<WsServerMessage>(WS_BROADCAST_CAPACITY);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let live = Arc::new(RwLock::new(ServerLiveState::default()));

    let state = Arc::new(AppServerState {
        config,
        paths,
        acp,
        app_info,
        live: Arc::clone(&live),
        ws_tx: ws_tx.clone(),
        shutdown_rx: shutdown_rx.clone(),
    });

    let bridge_live = Arc::clone(&live);
    let bridge_ws_tx = ws_tx;
    let bridge_shutdown_rx = shutdown_rx.clone();
    thread::Builder::new()
        .name("agent-desk-acp-bridge".to_string())
        .spawn(move || {
            while let Ok(event) = acp_rx.recv() {
                if *bridge_shutdown_rx.borrow() {
                    break;
                }
                {
                    let mut guard = write_unpoisoned(&bridge_live);
                    guard.apply_acp_event(&event, now_epoch_ms());
                }
                let _ = bridge_ws_tx.send(WsServerMessage::AcpEvent { event });
            }
        })
        .map_err(|err| format!("failed to spawn agent-desk-acp-bridge thread: {err}"))?;

    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    let mut serve_shutdown_rx = shutdown_rx;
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

                let router = build_router(state);
                let _ = ready_tx.send(Ok(()));

                let _ = axum::serve(tokio_listener, router)
                    .with_graceful_shutdown(async move {
                        if *serve_shutdown_rx.borrow() {
                            return;
                        }
                        while serve_shutdown_rx.changed().await.is_ok() {
                            if *serve_shutdown_rx.borrow() {
                                break;
                            }
                        }
                    })
                    .await;
            });
        }) {
        Ok(handle) => handle,
        Err(err) => {
            let _ = shutdown_tx.send(true);
            return Err(format!("failed to spawn agent-desk-http thread: {err}"));
        }
    };

    match ready_rx.recv() {
        Ok(Ok(())) => Ok(EmbeddedServerHandle {
            status,
            local_addr: actual_addr,
            shutdown_tx,
            http_thread: Mutex::new(Some(http_thread)),
        }),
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
