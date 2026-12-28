use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use agent_desk_core::AppInfo;
use agent_desk_core::acp::{AcpConfig, AgentRuntime};
use agent_desk_core::auto_approve::{AutoApproveConfig, AutoApproveManager};
use agent_desk_core::keepawake::{KeepAwakeManager, SleepInhibitor};
use agent_desk_core::notifications::{
    NewNotificationInput, NotificationKind, NotificationListFilter, NotificationPreferences,
    NotificationTarget,
};
use agent_desk_core::settings_store::SettingsStore;
use agent_desk_core::workspace::WorkspacePaths;
use agent_desk_server::{
    EmbeddedServerHandle, ServerConfig, ServerUiEvent, start_embedded_server_on_ephemeral_port,
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);
const SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(3);
const EVENT_WAIT_TIMEOUT: Duration = Duration::from_secs(3);
const NO_EVENT_TIMEOUT: Duration = Duration::from_millis(150);

struct NoopInhibitor;

impl SleepInhibitor for NoopInhibitor {
    fn is_supported(&self) -> bool {
        true
    }

    fn acquire(&self) -> Result<(), String> {
        Ok(())
    }

    fn release(&self) -> Result<(), String> {
        Ok(())
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "agent-desk-notifications-api-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct TestHarness {
    _root: TempDir,
    db_path: PathBuf,
    store: Arc<SettingsStore>,
    handle: EmbeddedServerHandle,
    ui_rx: mpsc::Receiver<ServerUiEvent>,
    client: reqwest::Client,
}

impl TestHarness {
    fn start(label: &str, token: Option<&str>) -> Self {
        let root = TempDir::new(label);
        let home = root.path.join("home");
        fs::create_dir_all(&home).expect("create home dir");
        let db_path = root.path.join("state.db");
        let store = Arc::new(SettingsStore::open(db_path.clone()).expect("open test state.db"));
        let paths = WorkspacePaths::from_home(&home);
        let (acp, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(&home)));
        let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(NoopInhibitor)));
        let auto_approve = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));
        let cfg = ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            access_token: token.map(ToString::to_string),
            allowed_roots: Some(vec![root.path.clone()]),
            home_dir: Some(home),
            node_name: Some("NotifTestMac".to_string()),
            auto_start_tunnel: false,
            enable_ls_permission_poller: false,
            ls_poll_interval_ms: 1000,
        };
        let handle = start_embedded_server_on_ephemeral_port(
            cfg,
            paths,
            Arc::new(acp),
            AppInfo::default(),
            keep_awake,
            Some(Arc::clone(&store)),
            auto_approve,
        )
        .expect("server should start");
        let ui_rx = handle.subscribe_ui_events();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .expect("build reqwest client");

        Self {
            _root: root,
            db_path,
            store,
            handle,
            ui_rx,
            client,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.handle.local_addr())
    }
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        self.handle.shutdown();
    }
}

/// Minimal RFC 6455 client-side text frame reader with bounded socket timeouts.
struct RawWsClient {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl RawWsClient {
    async fn connect(addr: SocketAddr, path: &str) -> Result<Self, u16> {
        let mut stream = tokio::time::timeout(SOCKET_IO_TIMEOUT, TcpStream::connect(addr))
            .await
            .expect("timed out connecting websocket")
            .expect("websocket tcp connect should succeed");
        let req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        tokio::time::timeout(SOCKET_IO_TIMEOUT, stream.write_all(req.as_bytes()))
            .await
            .expect("timed out writing websocket handshake")
            .expect("write websocket handshake");
        tokio::time::timeout(SOCKET_IO_TIMEOUT, stream.flush())
            .await
            .expect("timed out flushing websocket handshake")
            .expect("flush websocket handshake");

        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        let deadline = Instant::now() + SOCKET_IO_TIMEOUT;
        let split_idx = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out reading websocket response");
            let n = tokio::time::timeout(remaining, stream.read(&mut tmp))
                .await
                .expect("timed out reading websocket response")
                .expect("read websocket response");
            assert!(n > 0, "unexpected EOF during websocket handshake");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
        };
        let head = String::from_utf8_lossy(&buf[..split_idx]);
        let status: u16 = head
            .lines()
            .next()
            .expect("status line")
            .split_whitespace()
            .nth(1)
            .expect("status code")
            .parse()
            .expect("numeric status code");
        let remaining = buf[split_idx + 4..].to_vec();
        if status != 101 {
            return Err(status);
        }
        Ok(Self {
            stream,
            buf: remaining,
        })
    }

    async fn read_exact_bounded(&mut self, len: usize, deadline: Instant) -> Vec<u8> {
        let mut tmp = [0u8; 1024];
        while self.buf.len() < len {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for websocket frame bytes"
            );
            let n = tokio::time::timeout(remaining, self.stream.read(&mut tmp))
                .await
                .expect("timed out reading websocket frame bytes")
                .expect("read websocket frame bytes");
            assert!(n > 0, "unexpected EOF reading websocket frame");
            self.buf.extend_from_slice(&tmp[..n]);
        }
        let rest = self.buf.split_off(len);
        std::mem::replace(&mut self.buf, rest)
    }

    async fn read_text_frame(&mut self, timeout: Duration) -> Result<String, ()> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.buf.len() < 2 {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(());
                }
                let mut tmp = [0u8; 1024];
                match tokio::time::timeout(remaining, self.stream.read(&mut tmp)).await {
                    Ok(Ok(n)) if n > 0 => self.buf.extend_from_slice(&tmp[..n]),
                    Ok(Ok(_)) => panic!("unexpected EOF reading websocket frame"),
                    Ok(Err(err)) => panic!("websocket read error: {err}"),
                    Err(_) => return Err(()),
                }
                continue;
            }
            let header = self.read_exact_bounded(2, deadline).await;
            let opcode = header[0] & 0x0f;
            let masked = (header[1] & 0x80) != 0;
            let len_byte = header[1] & 0x7f;
            let payload_len = match len_byte {
                0..=125 => usize::from(len_byte),
                126 => {
                    let ext = self.read_exact_bounded(2, deadline).await;
                    usize::from(u16::from_be_bytes([ext[0], ext[1]]))
                }
                127 => {
                    let ext = self.read_exact_bounded(8, deadline).await;
                    usize::try_from(u64::from_be_bytes([
                        ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
                    ]))
                    .expect("payload length fits in usize")
                }
                _ => unreachable!(),
            };
            let mask = if masked {
                Some(self.read_exact_bounded(4, deadline).await)
            } else {
                None
            };
            let mut payload = self.read_exact_bounded(payload_len, deadline).await;
            if let Some(m) = mask {
                for (idx, byte) in payload.iter_mut().enumerate() {
                    *byte ^= m[idx % 4];
                }
            }
            if opcode == 0x1 {
                return Ok(String::from_utf8(payload).expect("utf-8 websocket text frame"));
            }
        }
    }
}

async fn read_ws_until<F>(ws: &mut RawWsClient, mut pred: F) -> Value
where
    F: FnMut(&Value) -> bool,
{
    let deadline = Instant::now() + EVENT_WAIT_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for expected WS frame"
        );
        let raw = ws
            .read_text_frame(remaining)
            .await
            .expect("timed out waiting for expected WS frame");
        let parsed: Value = serde_json::from_str(&raw).expect("valid WS JSON");
        if pred(&parsed) {
            return parsed;
        }
    }
}

async fn assert_no_ws_event(ws: &mut RawWsClient) {
    let unexpected = ws.read_text_frame(NO_EVENT_TIMEOUT).await;
    assert!(
        unexpected.is_err(),
        "expected no WS event, got: {unexpected:?}"
    );
}

fn recv_ui_until<F>(ui_rx: &mpsc::Receiver<ServerUiEvent>, mut pred: F) -> ServerUiEvent
where
    F: FnMut(&ServerUiEvent) -> bool,
{
    let deadline = Instant::now() + EVENT_WAIT_TIMEOUT;
    let mut last_seen: Option<ServerUiEvent> = None;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for expected ServerUiEvent (last seen: {last_seen:?})"
        );
        match ui_rx.recv_timeout(remaining) {
            Ok(ev) => {
                if pred(&ev) {
                    return ev;
                }
                last_seen = Some(ev);
            }
            Err(err) => panic!(
                "timed out waiting for expected ServerUiEvent: {err} (last seen: {last_seen:?})"
            ),
        }
    }
}

fn assert_no_ui_event(ui_rx: &mpsc::Receiver<ServerUiEvent>) {
    match ui_rx.recv_timeout(NO_EVENT_TIMEOUT) {
        Err(mpsc::RecvTimeoutError::Timeout) => {}
        Ok(ev) => panic!("expected no ServerUiEvent, got: {ev:?}"),
        Err(err) => panic!("unexpected UI event channel error: {err}"),
    }
}

async fn read_json(resp: reqwest::Response) -> Value {
    let bytes = resp.bytes().await.expect("read response body");
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|err| panic!("invalid json ({err}): {}", String::from_utf8_lossy(&bytes)))
}

fn make_input(
    kind: NotificationKind,
    title: &str,
    body: &str,
    target: Option<NotificationTarget>,
    dedupe_key: Option<&str>,
    created_at_ms: i64,
) -> NewNotificationInput {
    NewNotificationInput {
        kind,
        severity: None,
        title: title.to_string(),
        subtitle: None,
        body: body.to_string(),
        project_name: Some("agent-desk".to_string()),
        target,
        dedupe_key: dedupe_key.map(ToString::to_string),
        created_at_ms: Some(created_at_ms),
    }
}

#[tokio::test]
async fn all_seven_notification_endpoints_require_auth_when_pin_configured() {
    let token = "notif-pin-77";
    let harness = TestHarness::start("auth", Some(token));
    let seeded = harness
        .handle
        .notifications()
        .publish(
            make_input(
                NotificationKind::SessionDone,
                "Seeded",
                "Check auth",
                Some(NotificationTarget::Session {
                    session_id: "sess-auth".to_string(),
                    subagent_id: None,
                }),
                None,
                1_700_000_001_000,
            ),
            1_700_000_001_000,
        )
        .expect("seeded notification should publish");

    let cases = [
        (reqwest::Method::GET, "/api/notifications".to_string(), None),
        (
            reqwest::Method::POST,
            format!("/api/notifications/{}/read", seeded.id),
            None,
        ),
        (
            reqwest::Method::POST,
            "/api/notifications/read-all".to_string(),
            None,
        ),
        (
            reqwest::Method::DELETE,
            format!("/api/notifications/{}", seeded.id),
            None,
        ),
        (
            reqwest::Method::DELETE,
            "/api/notifications".to_string(),
            None,
        ),
        (
            reqwest::Method::GET,
            "/api/settings/notifications".to_string(),
            None,
        ),
        (
            reqwest::Method::PUT,
            "/api/settings/notifications".to_string(),
            Some(json!({ "enabled": false })),
        ),
    ];

    for (method, path, body) in &cases {
        let mut req = harness.client.request(method.clone(), harness.url(path));
        if let Some(payload) = body {
            req = req
                .header("content-type", "application/json")
                .body(payload.to_string());
        }
        let unauth = req.send().await.expect("send unauthenticated request");
        assert_eq!(
            unauth.status(),
            StatusCode::UNAUTHORIZED,
            "expected 401 without token for {method} {path}"
        );

        let mut bad_req = harness
            .client
            .request(method.clone(), harness.url(path))
            .bearer_auth("wrong-pin");
        if let Some(payload) = body {
            bad_req = bad_req
                .header("content-type", "application/json")
                .body(payload.to_string());
        }
        let bad_auth = bad_req.send().await.expect("send wrong-token request");
        assert_eq!(
            bad_auth.status(),
            StatusCode::UNAUTHORIZED,
            "expected 401 with wrong token for {method} {path}"
        );
    }

    let ws_unauth = RawWsClient::connect(harness.handle.local_addr(), "/ws").await;
    assert_eq!(ws_unauth.err(), Some(401));

    let list_resp = harness
        .client
        .get(harness.url("/api/notifications"))
        .bearer_auth(token)
        .send()
        .await
        .expect("send authorized list request");
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_json = read_json(list_resp).await;
    assert_eq!(list_json["unreadCount"], 1);
    assert_eq!(list_json["notifications"][0]["id"], seeded.id);

    let prefs_resp = harness
        .client
        .get(harness.url("/api/settings/notifications"))
        .bearer_auth(token)
        .send()
        .await
        .expect("send authorized prefs request");
    assert_eq!(prefs_resp.status(), StatusCode::OK);
    let prefs_json = read_json(prefs_resp).await;
    assert_eq!(prefs_json["preferences"]["enabled"], true);
}

#[tokio::test]
async fn list_notifications_supports_unread_category_limit_filters_and_validation() {
    let token = "list-pin";
    let harness = TestHarness::start("filters", Some(token));
    let hub = harness.handle.notifications();

    let n_session_done = hub
        .publish(
            make_input(
                NotificationKind::SessionDone,
                "Session done",
                "Completed",
                Some(NotificationTarget::Session {
                    session_id: "s1".to_string(),
                    subagent_id: None,
                }),
                None,
                1_700_000_001_000,
            ),
            1_700_000_001_000,
        )
        .unwrap();
    let n_session_perm = hub
        .publish(
            make_input(
                NotificationKind::SessionPermission,
                "Permission needed",
                "Approve bash",
                Some(NotificationTarget::Session {
                    session_id: "s2".to_string(),
                    subagent_id: None,
                }),
                Some("perm:filter-1"),
                1_700_000_002_000,
            ),
            1_700_000_002_000,
        )
        .unwrap();
    let n_git = hub
        .publish(
            make_input(
                NotificationKind::GitNewPr,
                "PR #10",
                "alice opened PR",
                Some(NotificationTarget::PullRequest {
                    repo_id: "repo-1".to_string(),
                    number: 10,
                }),
                Some("git-pr:repo-1:10"),
                1_700_000_003_000,
            ),
            1_700_000_003_000,
        )
        .unwrap();
    let n_workflow = hub
        .publish(
            make_input(
                NotificationKind::WorkflowCheckpoint,
                "Checkpoint ready",
                "Review step",
                Some(NotificationTarget::WorkflowRun {
                    run_id: "wfr-1".to_string(),
                    feature_id: None,
                    session_id: None,
                }),
                Some("wf-cp:wfr-1:s1"),
                1_700_000_004_000,
            ),
            1_700_000_004_000,
        )
        .unwrap();
    let n_update = hub
        .publish_app_update_notification("v1.2.3", Some("Release notes"), 1_700_000_005_000)
        .unwrap();

    let mark_resp = harness
        .client
        .post(harness.url(&format!("/api/notifications/{}/read", n_session_done.id)))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(mark_resp.status(), StatusCode::OK);

    let get_list = |query: &str| {
        let url = harness.url(&format!("/api/notifications{query}"));
        let client = harness.client.clone();
        async move {
            let resp = client.get(url).bearer_auth(token).send().await.unwrap();
            let status = resp.status();
            let body = read_json(resp).await;
            (status, body)
        }
    };

    let (st, all) = get_list("").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(all["unreadCount"], 4);
    let all_ids: Vec<&str> = all["notifications"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        all_ids,
        vec![
            n_update.id.as_str(),
            n_workflow.id.as_str(),
            n_git.id.as_str(),
            n_session_perm.id.as_str(),
            n_session_done.id.as_str(),
        ]
    );

    let (st, unread_only) = get_list("?unread=true").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(unread_only["unreadCount"], 4);
    let unread_ids: Vec<&str> = unread_only["notifications"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(unread_ids.len(), 4);
    assert!(!unread_ids.contains(&n_session_done.id.as_str()));

    let (st, unread_false) = get_list("?unread=false").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(unread_false["unreadCount"], 4);
    assert_eq!(unread_false["notifications"].as_array().unwrap().len(), 5);

    let (st, session_all) = get_list("?category=session").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(session_all["unreadCount"], 4);
    assert_eq!(session_all["notifications"].as_array().unwrap().len(), 2);

    let (st, session_unread) = get_list("?category=session&unread=true").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(session_unread["unreadCount"], 4);
    assert_eq!(session_unread["notifications"].as_array().unwrap().len(), 1);
    assert_eq!(session_unread["notifications"][0]["id"], n_session_perm.id);

    let (st, git_only) = get_list("?category=git").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(git_only["unreadCount"], 4);
    assert_eq!(git_only["notifications"].as_array().unwrap().len(), 1);
    assert_eq!(git_only["notifications"][0]["id"], n_git.id);

    let (st, wf_only) = get_list("?category=workflow").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(wf_only["unreadCount"], 4);
    assert_eq!(wf_only["notifications"].as_array().unwrap().len(), 1);
    assert_eq!(wf_only["notifications"][0]["id"], n_workflow.id);

    let (st, upd_only) = get_list("?category=update").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(upd_only["unreadCount"], 4);
    assert_eq!(upd_only["notifications"].as_array().unwrap().len(), 1);
    assert_eq!(upd_only["notifications"][0]["id"], n_update.id);

    let (st, cat_all) = get_list("?category=all").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cat_all["unreadCount"], 4);
    assert_eq!(cat_all["notifications"].as_array().unwrap().len(), 5);

    let (st, limited) = get_list("?limit=2").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(limited["unreadCount"], 4);
    let limited_ids: Vec<&str> = limited["notifications"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        limited_ids,
        vec![n_update.id.as_str(), n_workflow.id.as_str()]
    );

    for bad_query in ["?category=invalid", "?unread=maybe", "?limit=abc"] {
        let (st, _) = get_list(bad_query).await;
        assert_eq!(
            st,
            StatusCode::BAD_REQUEST,
            "expected 400 for query {bad_query}"
        );
    }
}

#[tokio::test]
async fn notification_crud_persists_to_sqlite_and_broadcasts_ws_and_ui_events() {
    let harness = TestHarness::start("crud-ws", None);
    let mut ws = RawWsClient::connect(harness.handle.local_addr(), "/ws")
        .await
        .expect("connect websocket");
    let hello = read_ws_until(&mut ws, |v| v["type"] == "hello").await;
    assert_eq!(hello["unreadNotificationsCount"], 0);

    let hub = harness.handle.notifications();
    let n1 = hub
        .publish(
            make_input(
                NotificationKind::SessionDone,
                "First",
                "Body 1",
                None,
                None,
                1_700_000_010_000,
            ),
            1_700_000_010_000,
        )
        .unwrap();
    let n2 = hub
        .publish(
            make_input(
                NotificationKind::SessionError,
                "Second",
                "Body 2",
                None,
                None,
                1_700_000_011_000,
            ),
            1_700_000_011_000,
        )
        .unwrap();
    let n3 = hub
        .publish(
            make_input(
                NotificationKind::GitNewPr,
                "Third",
                "Body 3",
                None,
                Some("git-pr:repo-x:3"),
                1_700_000_012_000,
            ),
            1_700_000_012_000,
        )
        .unwrap();

    for (expected_id, expected_unread) in [(&n1.id, 1), (&n2.id, 2), (&n3.id, 3)] {
        let ws_ev = read_ws_until(&mut ws, |v| v["type"] == "notificationCreated").await;
        assert_eq!(ws_ev["notification"]["id"], expected_id.as_str());
        assert_eq!(ws_ev["unreadCount"], expected_unread);

        let ui_ev = recv_ui_until(&harness.ui_rx, |ev| {
            matches!(ev, ServerUiEvent::NotificationCreated { .. })
        });
        assert!(matches!(
            ui_ev,
            ServerUiEvent::NotificationCreated {
                notification,
                unread_count
            } if notification.id == *expected_id && unread_count == expected_unread
        ));
    }

    // Missing mark-read -> 404, no events
    let missing_read = harness
        .client
        .post(harness.url("/api/notifications/missing-id/read"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_read.status(), StatusCode::NOT_FOUND);
    assert_no_ws_event(&mut ws).await;
    assert_no_ui_event(&harness.ui_rx);

    // Mark n1 read -> 200, broadcasts 2, persisted in SQLite
    let read_n1 = harness
        .client
        .post(harness.url(&format!("/api/notifications/{}/read", n1.id)))
        .send()
        .await
        .unwrap();
    assert_eq!(read_n1.status(), StatusCode::OK);
    let read_body = read_json(read_n1).await;
    assert_eq!(read_body["ok"], true);
    assert_eq!(read_body["unreadCount"], 2);
    assert_eq!(read_body["notification"]["id"], n1.id);
    assert!(read_body["notification"]["readAtMs"].as_i64().unwrap() > 0);

    let ws_changed = read_ws_until(&mut ws, |v| v["type"] == "notificationsChanged").await;
    assert_eq!(ws_changed["unreadCount"], 2);
    assert_eq!(
        recv_ui_until(&harness.ui_rx, |ev| matches!(
            ev,
            ServerUiEvent::NotificationsChanged { .. }
        )),
        ServerUiEvent::NotificationsChanged { unread_count: 2 }
    );
    assert!(
        harness
            .store
            .get_notification(&n1.id)
            .unwrap()
            .unwrap()
            .is_read()
    );
    assert_eq!(harness.store.unread_notification_count().unwrap(), 2);

    // Repeating mark-read on already-read item is idempotent 200 with no duplicate events
    let read_n1_again = harness
        .client
        .post(harness.url(&format!("/api/notifications/{}/read", n1.id)))
        .send()
        .await
        .unwrap();
    assert_eq!(read_n1_again.status(), StatusCode::OK);
    let read_again_body = read_json(read_n1_again).await;
    assert_eq!(read_again_body["ok"], true);
    assert_eq!(read_again_body["unreadCount"], 2);
    assert_no_ws_event(&mut ws).await;
    assert_no_ui_event(&harness.ui_rx);

    // Missing delete -> 404, no events
    let missing_del = harness
        .client
        .delete(harness.url("/api/notifications/missing-id"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_del.status(), StatusCode::NOT_FOUND);
    assert_no_ws_event(&mut ws).await;
    assert_no_ui_event(&harness.ui_rx);

    // Delete unread n2 -> 200, broadcasts 1, removed from SQLite
    let del_n2 = harness
        .client
        .delete(harness.url(&format!("/api/notifications/{}", n2.id)))
        .send()
        .await
        .unwrap();
    assert_eq!(del_n2.status(), StatusCode::OK);
    let del_body = read_json(del_n2).await;
    assert_eq!(del_body["ok"], true);
    assert_eq!(del_body["unreadCount"], 1);

    let ws_changed = read_ws_until(&mut ws, |v| v["type"] == "notificationsChanged").await;
    assert_eq!(ws_changed["unreadCount"], 1);
    assert_eq!(
        recv_ui_until(&harness.ui_rx, |ev| matches!(
            ev,
            ServerUiEvent::NotificationsChanged { .. }
        )),
        ServerUiEvent::NotificationsChanged { unread_count: 1 }
    );
    assert_eq!(harness.store.get_notification(&n2.id).unwrap(), None);

    // Repeating delete on removed n2 -> 404
    let del_n2_again = harness
        .client
        .delete(harness.url(&format!("/api/notifications/{}", n2.id)))
        .send()
        .await
        .unwrap();
    assert_eq!(del_n2_again.status(), StatusCode::NOT_FOUND);

    // Mark all read -> updates n3, broadcasts 0
    let read_all = harness
        .client
        .post(harness.url("/api/notifications/read-all"))
        .send()
        .await
        .unwrap();
    assert_eq!(read_all.status(), StatusCode::OK);
    let read_all_body = read_json(read_all).await;
    assert_eq!(read_all_body["updated"], 1);
    assert_eq!(read_all_body["unreadCount"], 0);

    let ws_changed = read_ws_until(&mut ws, |v| v["type"] == "notificationsChanged").await;
    assert_eq!(ws_changed["unreadCount"], 0);
    assert_eq!(
        recv_ui_until(&harness.ui_rx, |ev| matches!(
            ev,
            ServerUiEvent::NotificationsChanged { .. }
        )),
        ServerUiEvent::NotificationsChanged { unread_count: 0 }
    );
    assert_eq!(harness.store.unread_notification_count().unwrap(), 0);
    assert!(
        harness
            .store
            .get_notification(&n3.id)
            .unwrap()
            .unwrap()
            .is_read()
    );

    // Repeating read-all is a no-op without duplicate broadcasts
    let read_all_again = harness
        .client
        .post(harness.url("/api/notifications/read-all"))
        .send()
        .await
        .unwrap();
    assert_eq!(read_all_again.status(), StatusCode::OK);
    let read_all_again_body = read_json(read_all_again).await;
    assert_eq!(read_all_again_body["updated"], 0);
    assert_eq!(read_all_again_body["unreadCount"], 0);
    assert_no_ws_event(&mut ws).await;
    assert_no_ui_event(&harness.ui_rx);

    // Clear all -> deletes n1 and n3, broadcasts 0
    let clear = harness
        .client
        .delete(harness.url("/api/notifications"))
        .send()
        .await
        .unwrap();
    assert_eq!(clear.status(), StatusCode::OK);
    let clear_body = read_json(clear).await;
    assert_eq!(clear_body["deleted"], 2);
    assert_eq!(clear_body["unreadCount"], 0);

    let ws_changed = read_ws_until(&mut ws, |v| v["type"] == "notificationsChanged").await;
    assert_eq!(ws_changed["unreadCount"], 0);
    assert_eq!(
        recv_ui_until(&harness.ui_rx, |ev| matches!(
            ev,
            ServerUiEvent::NotificationsChanged { .. }
        )),
        ServerUiEvent::NotificationsChanged { unread_count: 0 }
    );
    assert!(
        harness
            .store
            .list_notifications(&NotificationListFilter::default())
            .unwrap()
            .is_empty()
    );
    let empty_list = read_json(
        harness
            .client
            .get(harness.url("/api/notifications"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(empty_list, json!({ "notifications": [], "unreadCount": 0 }));

    // Repeating clear is a no-op without duplicate broadcasts
    let clear_again = harness
        .client
        .delete(harness.url("/api/notifications"))
        .send()
        .await
        .unwrap();
    assert_eq!(clear_again.status(), StatusCode::OK);
    assert_eq!(
        read_json(clear_again).await,
        json!({ "deleted": 0, "unreadCount": 0 })
    );
    assert_no_ws_event(&mut ws).await;
    assert_no_ui_event(&harness.ui_rx);
}

#[tokio::test]
async fn notification_preferences_update_persists_broadcasts_and_suppresses_disabled_events() {
    let harness = TestHarness::start("prefs", None);
    let mut ws = RawWsClient::connect(harness.handle.local_addr(), "/ws")
        .await
        .expect("connect websocket");
    let _hello = read_ws_until(&mut ws, |v| v["type"] == "hello").await;

    // Default preferences
    let get_resp = harness
        .client
        .get(harness.url("/api/settings/notifications"))
        .send()
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::OK);
    let get_json = read_json(get_resp).await;
    let initial: NotificationPreferences =
        serde_json::from_value(get_json["preferences"].clone()).unwrap();
    assert_eq!(initial, NotificationPreferences::default());

    // Invalid payload -> 400
    let bad_put = harness
        .client
        .put(harness.url("/api/settings/notifications"))
        .header("content-type", "application/json")
        .body(r#"{"enabled":"nope"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_put.status(), StatusCode::BAD_REQUEST);

    // Disable git_new_pr and app_update
    let put_resp = harness
        .client
        .put(harness.url("/api/settings/notifications"))
        .header("content-type", "application/json")
        .body(json!({ "gitNewPr": false, "appUpdate": false }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(put_resp.status(), StatusCode::OK);
    let put_json = read_json(put_resp).await;
    let updated: NotificationPreferences =
        serde_json::from_value(put_json["preferences"].clone()).unwrap();
    assert!(updated.enabled);
    assert!(!updated.git_new_pr);
    assert!(!updated.app_update);
    assert!(updated.session_done);

    let ws_ev = read_ws_until(&mut ws, |v| v["type"] == "notificationPreferencesUpdated").await;
    assert_eq!(
        serde_json::from_value::<NotificationPreferences>(ws_ev["preferences"].clone()).unwrap(),
        updated
    );
    assert_eq!(
        recv_ui_until(&harness.ui_rx, |ev| matches!(
            ev,
            ServerUiEvent::NotificationPreferencesUpdated { .. }
        )),
        ServerUiEvent::NotificationPreferencesUpdated {
            preferences: updated.clone()
        }
    );

    // Verify persistence by reopening state.db independently
    let reopened = SettingsStore::open(harness.db_path.clone()).expect("reopen state.db");
    assert_eq!(reopened.load_notification_preferences().unwrap(), updated);

    // Verify GET /api/settings/notifications and GET /api/state reflect the update
    let get_after = read_json(
        harness
            .client
            .get(harness.url("/api/settings/notifications"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        serde_json::from_value::<NotificationPreferences>(get_after["preferences"].clone())
            .unwrap(),
        updated
    );
    let state_json = read_json(
        harness
            .client
            .get(harness.url("/api/state"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        serde_json::from_value::<NotificationPreferences>(
            state_json["notificationPreferences"].clone()
        )
        .unwrap(),
        updated
    );

    // Disabled per-kind events are suppressed with no DB write or broadcasts
    let hub = harness.handle.notifications();
    assert_eq!(
        hub.publish(
            make_input(
                NotificationKind::GitNewPr,
                "Blocked PR",
                "Should not appear",
                None,
                Some("git-pr:repo:99"),
                1_700_000_020_000,
            ),
            1_700_000_020_000,
        ),
        None
    );
    assert_eq!(
        hub.publish_app_update_notification("v3.0.0", Some("Notes"), 1_700_000_021_000),
        None
    );
    assert_eq!(harness.store.unread_notification_count().unwrap(), 0);
    assert_no_ws_event(&mut ws).await;
    assert_no_ui_event(&harness.ui_rx);

    // Enabled kind still publishes
    let allowed = hub
        .publish(
            make_input(
                NotificationKind::SessionDone,
                "Allowed session done",
                "Still works",
                None,
                None,
                1_700_000_022_000,
            ),
            1_700_000_022_000,
        )
        .expect("enabled session_done should publish");
    let ws_created = read_ws_until(&mut ws, |v| v["type"] == "notificationCreated").await;
    assert_eq!(ws_created["notification"]["id"], allowed.id);
    assert_eq!(ws_created["unreadCount"], 1);
    let _ = recv_ui_until(&harness.ui_rx, |ev| {
        matches!(ev, ServerUiEvent::NotificationCreated { .. })
    });

    let list_one = read_json(
        harness
            .client
            .get(harness.url("/api/notifications"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(list_one["unreadCount"], 1);
    assert_eq!(list_one["notifications"].as_array().unwrap().len(), 1);

    // Disable master switch
    let off_resp = harness
        .client
        .put(harness.url("/api/settings/notifications"))
        .header("content-type", "application/json")
        .body(json!({ "enabled": false }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(off_resp.status(), StatusCode::OK);
    let off_prefs: NotificationPreferences =
        serde_json::from_value(read_json(off_resp).await["preferences"].clone()).unwrap();
    assert!(!off_prefs.enabled);
    assert!(off_prefs.session_done);

    let ws_off = read_ws_until(&mut ws, |v| v["type"] == "notificationPreferencesUpdated").await;
    assert_eq!(ws_off["preferences"]["enabled"], false);
    assert_eq!(
        recv_ui_until(&harness.ui_rx, |ev| matches!(
            ev,
            ServerUiEvent::NotificationPreferencesUpdated { .. }
        )),
        ServerUiEvent::NotificationPreferencesUpdated {
            preferences: off_prefs.clone()
        }
    );
    assert_eq!(reopened.load_notification_preferences().unwrap(), off_prefs);

    assert_eq!(
        hub.publish(
            make_input(
                NotificationKind::SessionDone,
                "Blocked by master",
                "Nope",
                None,
                None,
                1_700_000_023_000,
            ),
            1_700_000_023_000,
        ),
        None
    );
    assert_eq!(
        hub.publish(
            make_input(
                NotificationKind::WorkflowCheckpoint,
                "Blocked checkpoint",
                "Nope",
                None,
                Some("wf-cp:blocked:1"),
                1_700_000_024_000,
            ),
            1_700_000_024_000,
        ),
        None
    );
    assert_eq!(harness.store.unread_notification_count().unwrap(), 1);
    assert_no_ws_event(&mut ws).await;
    assert_no_ui_event(&harness.ui_rx);

    // Re-enable master switch and confirm publishing resumes
    let on_resp = harness
        .client
        .put(harness.url("/api/settings/notifications"))
        .header("content-type", "application/json")
        .body(json!({ "enabled": true }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(on_resp.status(), StatusCode::OK);
    let _ws_on = read_ws_until(&mut ws, |v| v["type"] == "notificationPreferencesUpdated").await;
    let _ui_on = recv_ui_until(&harness.ui_rx, |ev| {
        matches!(ev, ServerUiEvent::NotificationPreferencesUpdated { .. })
    });

    let resumed = hub
        .publish(
            make_input(
                NotificationKind::SessionDone,
                "Resumed",
                "Back online",
                None,
                None,
                1_700_000_025_000,
            ),
            1_700_000_025_000,
        )
        .expect("re-enabled master switch should allow session_done");
    let ws_resumed = read_ws_until(&mut ws, |v| v["type"] == "notificationCreated").await;
    assert_eq!(ws_resumed["notification"]["id"], resumed.id);
    assert_eq!(ws_resumed["unreadCount"], 2);
}

#[tokio::test]
async fn event_sources_route_through_hub_and_respect_preference_gating_across_all_4_groups() {
    use agent_desk_core::gitforge::{GitForgeNotifier, GitForgePushAlert};
    use agent_desk_core::notifications::NotificationCategory;
    use agent_desk_server::gitforge_bridge::ServerGitForgeNotifier;

    let harness = TestHarness::start("event-groups-gating", Some("evt-pin"));
    let auth = "Bearer evt-pin";
    let mut ws = RawWsClient::connect(harness.handle.local_addr(), "/ws?token=evt-pin")
        .await
        .expect("ws connect should succeed");
    let _hello = read_ws_until(&mut ws, |v| v["type"] == "hello").await;

    // Seed an active Antigravity session in hub.db for LS poller permission + transition tests.
    let hub_store =
        SettingsStore::open(WorkspacePaths::from_home(&harness._root.path.join("home")).hub_db)
            .unwrap();
    let put_session = |sid: &str, status: &str, updated_at: &str| {
        hub_store
            .set_kv(
                "session",
                sid,
                &json!({
                    "id": sid,
                    "nodeId": "local",
                    "agentType": "antigravity",
                    "workspacePath": harness._root.path.display().to_string(),
                    "projectName": "GroupDemo",
                    "title": "Demo task",
                    "status": status,
                    "summary": "All done",
                    "updatedAt": updated_at,
                })
                .to_string(),
            )
            .unwrap();
    };
    put_session("s-group-1", "running", "2026-12-23T10:00:00Z");

    // Prime LS poller baseline.
    harness
        .handle
        .set_ls_permission_hooks(agent_desk_server::LsPermissionHooks {
            inspect: Arc::new(|_| (None, true)),
            resolve: Arc::new(|_, _, _, _, _| Ok(())),
        });
    assert_eq!(
        harness.handle.poll_ls_permissions_once().status_transitions,
        0
    );

    // 1. Session event (LS poller transition Running -> Idle)
    put_session("s-group-1", "idle", "2026-12-23T10:00:02Z");
    assert_eq!(
        harness.handle.poll_ls_permissions_once().status_transitions,
        1
    );
    let ws_sess = read_ws_until(&mut ws, |v| v["type"] == "notificationCreated").await;
    assert_eq!(ws_sess["notification"]["category"], "session");
    assert_eq!(ws_sess["notification"]["kind"], "session_done");
    assert_eq!(
        ws_sess["notification"]["dedupeKey"],
        "session-done:s-group-1"
    );

    // 1b. Session permission event (POST /hook/PreToolUse with remoteIntercept enabled)
    let ri_resp = harness
        .client
        .post(harness.url("/api/settings/remote-intercept"))
        .header("authorization", auth)
        .header("content-type", "application/json")
        .body(json!({ "enabled": true }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(ri_resp.status(), StatusCode::OK);
    let hook_url = harness.url("/hook/PreToolUse");
    let hook_client = harness.client.clone();
    let hook_task = tokio::spawn(async move {
        hook_client
            .post(hook_url)
            .header("content-type", "application/json")
            .body(
                json!({
                    "conversationId": "conv-group-hook",
                    "hookEventName": "PreToolUse",
                    "toolCall": {
                        "name": "run_command",
                        "args": { "BypassSandbox": true, "CommandLine": "git status" }
                    }
                })
                .to_string(),
            )
            .send()
            .await
    });
    let ws_perm = read_ws_until(&mut ws, |v| v["type"] == "notificationCreated").await;
    assert_eq!(ws_perm["notification"]["category"], "session");
    assert_eq!(ws_perm["notification"]["kind"], "session_permission");
    let perm_dedupe = ws_perm["notification"]["dedupeKey"]
        .as_str()
        .unwrap()
        .to_string();
    let perm_id = perm_dedupe
        .strip_prefix("perm:")
        .expect("perm dedupe key should start with perm:");
    harness
        .handle
        .decide_hook_permission(perm_id, true, None, None)
        .expect("decide hook permission");
    let _ = tokio::time::timeout(EVENT_WAIT_TIMEOUT, hook_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    // 2. Git event (ServerGitForgeNotifier publishes through the server's real hub)
    let (notifier_ws_tx, _) = tokio::sync::broadcast::channel(8);
    let git_notifier = ServerGitForgeNotifier {
        ws_tx: notifier_ws_tx,
        ui_event_tx: Arc::new(std::sync::Mutex::new(Vec::new())),
        notifications: harness.handle.notifications(),
    };
    git_notifier.on_push(GitForgePushAlert {
        title: "PR #7 · org/repo".to_string(),
        body: "bob: Wire hub".to_string(),
        tag: "git-pr-repo7-7".to_string(),
        url: "/#/prs/repo7/7".to_string(),
        kind: "git_pr".to_string(),
        repo_id: "repo7".to_string(),
        repo_full_name: "org/repo".to_string(),
        pr_number: 7,
        pr_title: "Wire hub".to_string(),
        author: "bob".to_string(),
    });
    let ws_git = read_ws_until(&mut ws, |v| v["type"] == "notificationCreated").await;
    assert_eq!(ws_git["notification"]["category"], "git");
    assert_eq!(ws_git["notification"]["kind"], "git_new_pr");
    assert_eq!(ws_git["notification"]["dedupeKey"], "git-pr:repo7:7");

    // 3. Workflow event (real checkpoint run through POST /api/workflows/runs)
    let wf_resp = harness
        .client
        .post(harness.url("/api/workflows/runs"))
        .header("authorization", auth)
        .header("content-type", "application/json")
        .body(
            json!({
                "name": "Ship check",
                "workspacePath": harness._root.path.display().to_string(),
                "steps": [
                    { "id": "cp-1", "title": "Confirm deploy", "kind": "checkpoint" }
                ]
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(wf_resp.status(), StatusCode::CREATED);
    let ws_wf = read_ws_until(&mut ws, |v| v["type"] == "notificationCreated").await;
    assert_eq!(ws_wf["notification"]["category"], "workflow");
    assert_eq!(ws_wf["notification"]["kind"], "workflow_checkpoint");
    assert!(
        ws_wf["notification"]["dedupeKey"]
            .as_str()
            .is_some_and(|k| k.starts_with("wf-cp:")),
        "unexpected workflow dedupeKey: {ws_wf}"
    );

    // 4. Update event
    let upd_rec = harness
        .handle
        .publish_app_update_notification("v2.0.0", Some("Release 2.0"))
        .expect("app update should publish");
    assert_eq!(upd_rec.category, NotificationCategory::Update);
    let _ws_upd = read_ws_until(&mut ws, |v| v["type"] == "notificationCreated").await;

    let list_all = harness
        .client
        .get(harness.url("/api/notifications"))
        .header("authorization", auth)
        .send()
        .await
        .unwrap();
    assert_eq!(list_all.status(), StatusCode::OK);
    let list_json = read_json(list_all).await;
    assert_eq!(list_json["unreadCount"], 5);

    // Gate all 4 event groups off via PUT /api/settings/notifications.
    let gate_resp = harness
        .client
        .put(harness.url("/api/settings/notifications"))
        .header("authorization", auth)
        .header("content-type", "application/json")
        .body(
            json!({
                "sessionDone": false,
                "sessionError": false,
                "sessionPermission": false,
                "gitNewPr": false,
                "workflowCheckpoint": false,
                "workflowStatus": false,
                "automationStatus": false,
                "appUpdate": false
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(gate_resp.status(), StatusCode::OK);
    let _ = read_ws_until(&mut ws, |v| v["type"] == "notificationPreferencesUpdated").await;
    let _ = recv_ui_until(&harness.ui_rx, |ev| {
        matches!(ev, ServerUiEvent::NotificationPreferencesUpdated { .. })
    });

    // Trigger events across all 4 groups; all must be suppressed from DB, WS, and UI.
    put_session("s-group-muted", "running", "2026-12-23T10:00:05Z");
    assert_eq!(
        harness.handle.poll_ls_permissions_once().status_transitions,
        0
    );
    put_session("s-group-muted", "idle", "2026-12-23T10:00:06Z");
    assert_eq!(
        harness.handle.poll_ls_permissions_once().status_transitions,
        1
    );

    git_notifier.on_push(GitForgePushAlert {
        title: String::new(),
        body: String::new(),
        tag: String::new(),
        url: String::new(),
        kind: String::new(),
        repo_id: "repo7".to_string(),
        repo_full_name: "org/repo".to_string(),
        pr_number: 8,
        pr_title: "Muted PR".to_string(),
        author: "bob".to_string(),
    });
    let wf_muted = harness
        .client
        .post(harness.url("/api/workflows/runs"))
        .header("authorization", auth)
        .header("content-type", "application/json")
        .body(
            json!({
                "name": "Muted ship",
                "workspacePath": harness._root.path.display().to_string(),
                "steps": [
                    { "id": "cp-muted", "title": "Confirm muted", "kind": "checkpoint" }
                ]
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(wf_muted.status(), StatusCode::CREATED);
    assert!(
        harness
            .handle
            .publish_app_update_notification("v2.1.0", Some("Muted update"))
            .is_none()
    );
    let list_after = harness
        .client
        .get(harness.url("/api/notifications"))
        .header("authorization", auth)
        .send()
        .await
        .unwrap();
    assert_eq!(read_json(list_after).await["unreadCount"], 5);

    // Status transitions and workflow state changes still emit `resync`,
    // but zero `notificationCreated` events may be broadcast over WS or UI.
    let drain_deadline = Instant::now() + NO_EVENT_TIMEOUT;
    loop {
        let remaining = drain_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match ws.read_text_frame(remaining).await {
            Ok(raw) => {
                let frame: Value = serde_json::from_str(&raw).expect("ws frame JSON");
                assert_ne!(
                    frame["type"], "notificationCreated",
                    "muted event leaked over WS: {frame}"
                );
            }
            Err(()) => break,
        }
    }
    while let Ok(ev) = harness.ui_rx.try_recv() {
        assert!(
            !matches!(ev, ServerUiEvent::NotificationCreated { .. }),
            "muted event leaked over UI: {ev:?}"
        );
    }
}
