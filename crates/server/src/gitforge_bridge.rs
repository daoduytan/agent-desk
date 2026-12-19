use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};

use agent_desk_core::gitforge::{
    GitForgeError, GitForgeHttpRequest, GitForgeHttpResponse, GitForgeHttpTransport,
    GitForgeNotifier, GitForgePushAlert, MAX_RESPONSE_BODY_BYTES, same_origin,
};
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use tokio::sync::{broadcast, mpsc as tokio_mpsc};

use crate::live::WsServerMessage;
use crate::push::PushPayload;
use crate::routes::{ServerUiEvent, emit_ui_event_to};

const MAX_REDIRECTS: usize = 10;

/// Async `reqwest`-backed [`GitForgeHttpTransport`] enforcing same-origin redirects
/// (so `Authorization` and `PRIVATE-TOKEN` headers never cross origins or downgrade HTTPS->HTTP)
/// and bounded response body reads (`MAX_RESPONSE_BODY_BYTES`).
pub struct ReqwestGitForgeTransport {
    client: reqwest::Client,
    runtime: tokio::runtime::Runtime,
}

impl ReqwestGitForgeTransport {
    /// Constructs a new `reqwest` transport with its own lightweight 1-worker Tokio runtime.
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
            .map_err(|err| format!("failed to build gitforge reqwest client: {err}"))?;

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("agent-desk-gitforge-http")
            .enable_all()
            .build()
            .map_err(|err| format!("failed to build gitforge http runtime: {err}"))?;

        Ok(Self { client, runtime })
    }
}

impl GitForgeHttpTransport for ReqwestGitForgeTransport {
    fn send(&self, request: GitForgeHttpRequest) -> Result<GitForgeHttpResponse, GitForgeError> {
        let client = self.client.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        self.runtime.spawn(async move {
            let outcome = execute_reqwest(&client, request).await;
            let _ = tx.send(outcome);
        });
        rx.recv().map_err(|_| {
            GitForgeError::Upstream("gitforge: HTTP worker channel closed unexpectedly".to_string())
        })?
    }
}

async fn execute_reqwest(
    client: &reqwest::Client,
    request: GitForgeHttpRequest,
) -> Result<GitForgeHttpResponse, GitForgeError> {
    let method = reqwest::Method::from_bytes(request.method.as_bytes())
        .map_err(|err| GitForgeError::InvalidInput(format!("invalid HTTP method: {err}")))?;
    let mut builder = client
        .request(method, &request.url)
        .timeout(request.timeout);
    for (k, v) in &request.headers {
        let name = HeaderName::from_bytes(k.as_bytes()).map_err(|err| {
            GitForgeError::InvalidInput(format!("invalid header name '{k}': {err}"))
        })?;
        let val = HeaderValue::from_str(v)
            .map_err(|err| GitForgeError::InvalidInput(format!("invalid header value: {err}")))?;
        builder = builder.header(name, val);
    }
    if let Some(body) = request.body {
        builder = builder.body(body);
    }

    let mut resp = builder
        .send()
        .await
        .map_err(|err| GitForgeError::Upstream(format!("gitforge: request failed: {err}")))?;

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
        .map_err(|err| GitForgeError::Upstream(format!("gitforge: read response failed: {err}")))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BODY_BYTES {
            return Err(GitForgeError::Upstream(
                "gitforge: upstream response exceeded 32 MiB size limit".to_string(),
            ));
        }
        body.extend_from_slice(&chunk);
    }

    Ok(GitForgeHttpResponse {
        status,
        headers,
        body,
    })
}

/// Bridges [`GitForgeNotifier`] events from `agent-desk-core` onto server WebSocket,
/// Desktop GPUI UI channels, and Web Push delivery.
pub struct ServerGitForgeNotifier {
    pub ws_tx: broadcast::Sender<WsServerMessage>,
    pub ui_event_tx: Arc<Mutex<Vec<mpsc::Sender<ServerUiEvent>>>>,
    pub push_tx: Option<tokio_mpsc::UnboundedSender<PushPayload>>,
}

impl GitForgeNotifier for ServerGitForgeNotifier {
    fn on_state_changed(&self) {
        let _ = self.ws_tx.send(WsServerMessage::GitForgeUpdated);
        let _ = self.ws_tx.send(WsServerMessage::Resync);
        emit_ui_event_to(&self.ui_event_tx, ServerUiEvent::GitForgeUpdated);
    }

    fn on_push(&self, alert: GitForgePushAlert) {
        if let Some(ref tx) = self.push_tx {
            let _ = tx.send(PushPayload {
                title: alert.title,
                body: alert.body,
                tag: alert.tag,
                url: alert.url,
                kind: alert.kind,
                session_id: String::new(),
            });
        }
    }
}
