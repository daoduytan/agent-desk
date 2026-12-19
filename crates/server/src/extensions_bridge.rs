use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};

use agent_desk_core::extensions::{
    ExtensionsNotifier, MAX_MCP_PROBE_RESPONSE_BYTES, McpHttpRequest, McpHttpResponse,
    McpHttpTransport,
};
use agent_desk_core::gitforge::same_origin;
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use tokio::sync::broadcast;

use crate::live::WsServerMessage;
use crate::routes::{ServerUiEvent, emit_ui_event_to};

const MAX_REDIRECTS: usize = 10;

/// Async `reqwest`-backed [`McpHttpTransport`] blocking cross-origin redirects
/// (so custom auth headers never leak across hosts or downgrade HTTPS->HTTP)
/// and capping body size at [`MAX_MCP_PROBE_RESPONSE_BYTES`].
pub struct ReqwestMcpHttpTransport {
    client: reqwest::Client,
    runtime: tokio::runtime::Runtime,
}

impl ReqwestMcpHttpTransport {
    pub fn new() -> Result<Self, String> {
        let redirect_policy = Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                return attempt.error("stopped after 10 redirects");
            }
            if let Some(origin) = attempt.previous().first()
                && !same_origin(origin, attempt.url())
            {
                let msg = format!(
                    "cross-origin redirect to {}://{} is blocked",
                    attempt.url().scheme(),
                    attempt.url().host_str().unwrap_or("")
                );
                return attempt.error(msg);
            }
            attempt.follow()
        });

        let client = reqwest::Client::builder()
            .redirect(redirect_policy)
            .build()
            .map_err(|err| format!("failed to build MCP probe reqwest client: {err}"))?;

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("agent-desk-mcp-probe-http")
            .enable_all()
            .build()
            .map_err(|err| format!("failed to build MCP probe http runtime: {err}"))?;

        Ok(Self { client, runtime })
    }
}

impl McpHttpTransport for ReqwestMcpHttpTransport {
    fn send(&self, request: McpHttpRequest) -> Result<McpHttpResponse, String> {
        let client = self.client.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        self.runtime.spawn(async move {
            let outcome = execute_reqwest(&client, request).await;
            let _ = tx.send(outcome);
        });
        rx.recv()
            .map_err(|_| "MCP probe HTTP worker channel closed unexpectedly".to_string())?
    }
}

async fn execute_reqwest(
    client: &reqwest::Client,
    request: McpHttpRequest,
) -> Result<McpHttpResponse, String> {
    let method = reqwest::Method::from_bytes(request.method.as_bytes())
        .map_err(|err| format!("invalid HTTP method: {err}"))?;
    let mut builder = client
        .request(method, &request.url)
        .timeout(request.timeout);
    for (k, v) in &request.headers {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|err| format!("invalid header name '{k}': {err}"))?;
        let val = HeaderValue::from_str(v).map_err(|err| format!("invalid header value: {err}"))?;
        builder = builder.header(name, val);
    }
    if let Some(body) = request.body {
        builder = builder.body(body);
    }

    let mut resp = builder
        .send()
        .await
        .map_err(|err| format!("MCP HTTP request failed: {err}"))?;

    let status = resp.status().as_u16();
    let mut headers = HashMap::new();
    for (k, v) in resp.headers() {
        if let Ok(text) = v.to_str() {
            headers.insert(k.as_str().to_ascii_lowercase(), text.to_string());
        }
    }

    let mut body = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|err| format!("MCP HTTP read failed: {err}"))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_MCP_PROBE_RESPONSE_BYTES {
            return Err("MCP HTTP response exceeded 256 KiB limit".to_string());
        }
        body.extend_from_slice(&chunk);
    }

    Ok(McpHttpResponse {
        status,
        headers,
        body,
    })
}

/// Bridges [`ExtensionsNotifier`] events to WebSocket clients and the desktop GPUI shell.
pub struct ServerExtensionsNotifier {
    pub ws_tx: broadcast::Sender<WsServerMessage>,
    pub ui_event_tx: Arc<Mutex<Vec<mpsc::Sender<ServerUiEvent>>>>,
}

impl ExtensionsNotifier for ServerExtensionsNotifier {
    fn on_extensions_changed(&self, skills_changed: bool) {
        let _ = self
            .ws_tx
            .send(WsServerMessage::ExtensionsUpdated { skills_changed });
        emit_ui_event_to(
            &self.ui_event_tx,
            ServerUiEvent::ExtensionsUpdated { skills_changed },
        );
    }
}
