use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};

use agent_desk_core::gitforge::{
    GitForgeError, GitForgeHttpRequest, GitForgeHttpResponse, GitForgeHttpTransport,
    GitForgeNotifier, GitForgePushAlert, MAX_RESPONSE_BODY_BYTES, same_origin,
};
use agent_desk_core::notifications::{
    NewNotificationInput, NotificationKind, NotificationSeverity, NotificationTarget,
};
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use tokio::sync::broadcast;

use crate::live::WsServerMessage;
use crate::notifications::{ServerNotificationHub, trimmed_non_empty};
use crate::routes::{ServerUiEvent, emit_ui_event_to, now_epoch_ms};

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

/// Builds a normalized [`NewNotificationInput`] for a newly discovered PR/MR alert.
pub(crate) fn build_gitforge_notification_input(
    alert: &GitForgePushAlert,
    now_ms: i64,
) -> NewNotificationInput {
    let repo_id = alert.repo_id.trim();
    let repo_full_name = trimmed_non_empty(&alert.repo_full_name);
    let title = trimmed_non_empty(&alert.title).unwrap_or_else(|| {
        if alert.pr_number > 0
            && let Some(ref repo) = repo_full_name
        {
            format!("PR #{} · {repo}", alert.pr_number)
        } else {
            NotificationKind::GitNewPr.default_title().to_string()
        }
    });
    let (subtitle, body) = if !alert.pr_title.trim().is_empty() {
        (
            trimmed_non_empty(&alert.author),
            alert.pr_title.trim().to_string(),
        )
    } else {
        (
            None,
            trimmed_non_empty(&alert.body)
                .unwrap_or_else(|| NotificationKind::GitNewPr.default_body().to_string()),
        )
    };
    let target =
        (!repo_id.is_empty() && alert.pr_number > 0).then(|| NotificationTarget::PullRequest {
            repo_id: repo_id.to_string(),
            number: alert.pr_number,
        });
    let dedupe_key = if !repo_id.is_empty() && alert.pr_number > 0 {
        Some(format!("git-pr:{repo_id}:{}", alert.pr_number))
    } else {
        trimmed_non_empty(&alert.tag)
    };

    NewNotificationInput {
        kind: NotificationKind::GitNewPr,
        severity: Some(NotificationSeverity::Info),
        title,
        subtitle,
        body,
        project_name: repo_full_name,
        target,
        dedupe_key,
        created_at_ms: Some(now_ms),
    }
}

/// Bridges [`GitForgeNotifier`] events from `agent-desk-core` onto server WebSocket,
/// Desktop GPUI UI channels, and the unified [`ServerNotificationHub`].
pub struct ServerGitForgeNotifier {
    pub ws_tx: broadcast::Sender<WsServerMessage>,
    pub ui_event_tx: Arc<Mutex<Vec<mpsc::Sender<ServerUiEvent>>>>,
    pub notifications: Arc<ServerNotificationHub>,
}

impl GitForgeNotifier for ServerGitForgeNotifier {
    fn on_state_changed(&self) {
        let _ = self.ws_tx.send(WsServerMessage::GitForgeUpdated);
        let _ = self.ws_tx.send(WsServerMessage::Resync);
        emit_ui_event_to(&self.ui_event_tx, ServerUiEvent::GitForgeUpdated);
    }

    fn on_push(&self, alert: GitForgePushAlert) {
        let now_ms = now_epoch_ms();
        self.notifications
            .publish(build_gitforge_notification_input(&alert, now_ms), now_ms);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::notifications::{NotificationListFilter, NotificationPreferencesPatch};
    use agent_desk_core::settings_store::SettingsStore;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::sync::mpsc as tokio_mpsc;

    use crate::push::PushPayload;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn sample_pr_alert(repo_id: &str, number: i64) -> GitForgePushAlert {
        GitForgePushAlert {
            title: format!("PR #{number} · org/repo"),
            body: "alice: Add notification center".to_string(),
            tag: format!("git-pr-{repo_id}-{number}"),
            url: format!("/#/prs/{repo_id}/{number}"),
            kind: "git_pr".to_string(),
            repo_id: repo_id.to_string(),
            repo_full_name: "org/repo".to_string(),
            pr_number: number,
            pr_title: "Add notification center".to_string(),
            author: "alice".to_string(),
        }
    }

    #[test]
    fn on_push_persists_dedupes_and_respects_git_new_pr_preference() {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "agent-desk-gitforge-bridge-notif-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(SettingsStore::open(dir.join("state.db")).unwrap());
        let (ws_tx, mut ws_rx) = broadcast::channel(16);
        let (ui_tx, ui_rx) = mpsc::channel();
        let ui_event_tx = Arc::new(Mutex::new(vec![ui_tx]));
        let (push_tx, mut push_rx) = tokio_mpsc::unbounded_channel::<PushPayload>();
        let notifications = Arc::new(ServerNotificationHub::new(
            Some(Arc::clone(&store)),
            ws_tx.clone(),
            Arc::clone(&ui_event_tx),
            Some(push_tx),
        ));
        let notifier = ServerGitForgeNotifier {
            ws_tx,
            ui_event_tx,
            notifications: Arc::clone(&notifications),
        };

        notifier.on_push(sample_pr_alert("repo-1", 42));
        let rows = notifications
            .list(&NotificationListFilter::default())
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, NotificationKind::GitNewPr);
        assert_eq!(rows[0].dedupe_key.as_deref(), Some("git-pr:repo-1:42"));
        assert_eq!(
            rows[0].target,
            Some(NotificationTarget::PullRequest {
                repo_id: "repo-1".to_string(),
                number: 42,
            })
        );
        assert_eq!(rows[0].subtitle.as_deref(), Some("alice"));
        assert_eq!(rows[0].body, "Add notification center");
        assert!(matches!(
            ws_rx.try_recv(),
            Ok(WsServerMessage::NotificationCreated {
                unread_count: 1,
                ..
            })
        ));
        assert!(matches!(
            ui_rx.try_recv(),
            Ok(ServerUiEvent::NotificationCreated {
                unread_count: 1,
                ..
            })
        ));
        let push = push_rx.try_recv().expect("expected git_pr push");
        assert_eq!(push.kind, "git_pr");
        assert_eq!(push.tag, "git-pr:repo-1:42");
        assert_eq!(push.url, "/#/prs/repo-1/42");
        assert_eq!(push.body, "alice — Add notification center");

        // Duplicate PR alert is suppressed permanently by exact dedupe key.
        notifier.on_push(sample_pr_alert("repo-1", 42));
        assert_eq!(notifications.unread_count().unwrap(), 1);
        assert!(ws_rx.try_recv().is_err());
        assert!(ui_rx.try_recv().is_err());
        assert!(push_rx.try_recv().is_err());

        // Turning off git_new_pr suppresses DB, WS, UI, and Push.
        notifications
            .update_preferences(&NotificationPreferencesPatch {
                git_new_pr: Some(false),
                ..Default::default()
            })
            .unwrap();
        let _ = ws_rx.try_recv();
        let _ = ui_rx.try_recv();

        notifier.on_push(sample_pr_alert("repo-1", 43));
        assert_eq!(notifications.unread_count().unwrap(), 1);
        assert!(ws_rx.try_recv().is_err());
        assert!(ui_rx.try_recv().is_err());
        assert!(push_rx.try_recv().is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
