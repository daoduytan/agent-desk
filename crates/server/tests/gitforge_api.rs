use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use agent_desk_core::AppInfo;
use agent_desk_core::acp::{AcpConfig, AcpStarter, AcpTransport, AgentRuntime};
use agent_desk_core::auto_approve::{AutoApproveConfig, AutoApproveManager};
use agent_desk_core::gitforge::{
    GitForgeError, GitForgeHttpRequest, GitForgeHttpResponse, GitForgeHttpTransport,
};
use agent_desk_core::keepawake::{KeepAwakeManager, SleepInhibitor};
use agent_desk_core::models::{AgentType, CoreError};
use agent_desk_core::projectfs::GitCloneRunner;
use agent_desk_core::settings_store::SettingsStore;
use agent_desk_core::workspace::WorkspacePaths;
use agent_desk_server::{
    EmbeddedServerHandle, ServerConfig, start_embedded_server_on_ephemeral_port_for_gitforge_test,
};
use serde_json::{Value, json};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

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

fn temp_dir(label: &str) -> std::path::PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "agent-desk-server-gitforge-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    url: String,
    body: String,
}

#[derive(Clone, Default)]
struct MockGitForgeTransport {
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
    pr7_version: Arc<AtomicU64>,
}

impl MockGitForgeTransport {
    fn set_pr7_version(&self, version: u64) {
        self.pr7_version.store(version, Ordering::SeqCst);
    }

    fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.recorded.lock().unwrap().clone()
    }
}

fn extract_secret_token(headers: &[(String, String)]) -> String {
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("authorization") {
            let trimmed = v.trim();
            if let Some(rest) = trimmed.strip_prefix("Bearer ") {
                return rest.trim().to_string();
            }
            if let Some(rest) = trimmed.strip_prefix("bearer ") {
                return rest.trim().to_string();
            }
            return trimmed.to_string();
        }
        if k.eq_ignore_ascii_case("private-token") {
            return v.trim().to_string();
        }
    }
    String::new()
}

impl GitForgeHttpTransport for MockGitForgeTransport {
    fn send(&self, req: GitForgeHttpRequest) -> Result<GitForgeHttpResponse, GitForgeError> {
        let body_text = req
            .body
            .as_deref()
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            .unwrap_or_default();
        self.recorded.lock().unwrap().push(RecordedRequest {
            method: req.method.clone(),
            url: req.url.clone(),
            body: body_text.clone(),
        });

        let json_ok = |status: u16, body: &str| GitForgeHttpResponse {
            status,
            headers: HashMap::new(),
            body: body.as_bytes().to_vec(),
        };

        if req
            .headers
            .iter()
            .any(|(_, v)| v.contains("bad_secret_pat"))
        {
            return Ok(json_ok(
                401,
                r#"{"message":"Invalid token bad_secret_pat"}"#,
            ));
        }

        let secret = extract_secret_token(&req.headers);

        if req.url.ends_with("/api/v4/user") {
            return Ok(json_ok(200, r#"{"username":"gl_dev","avatar_url":""}"#));
        }
        if req.url.ends_with("/user") {
            return Ok(json_ok(200, r#"{"login":"gh_dev","avatar_url":""}"#));
        }
        if req.url.contains("/user/orgs") && req.method == "GET" {
            return Ok(json_ok(200, r#"[{"login":"acme"}]"#));
        }
        if req.url.ends_with("/user/repos") && req.method == "POST" {
            return Ok(json_ok(
                201,
                r#"{"full_name":"gh_dev/new-repo","default_branch":"main","html_url":"https://github.com/gh_dev/new-repo","clone_url":"https://github.com/gh_dev/new-repo.git","private":true}"#,
            ));
        }
        if req.url.contains("/api/v4/projects?membership=true") {
            return Ok(json_ok(
                200,
                r#"[{"path_with_namespace":"team/service","default_branch":"main","web_url":"https://gitlab.example.com/team/service","visibility":"private"}]"#,
            ));
        }
        if req.url.contains("/merge_requests?state=opened") {
            return Ok(json_ok(
                200,
                r#"[{"iid":15,"title":"Add metrics","description":"desc","state":"opened","source_branch":"feat/metrics","target_branch":"main","sha":"1111aaaa","web_url":"https://gitlab.example.com/team/service/-/merge_requests/15","created_at":"2026-12-10T01:00:00Z","updated_at":"2026-12-10T02:00:00Z","author":{"username":"gl_dev"}}]"#,
            ));
        }
        if req.url.contains("/pipelines") {
            return Ok(json_ok(200, "[]"));
        }
        if req.method == "GET" && req.url.ends_with("/merge_requests/15") {
            return Ok(json_ok(
                200,
                r#"{"iid":15,"title":"Add metrics","description":"desc","state":"opened","source_branch":"feat/metrics","target_branch":"main","sha":"1111aaaa","diff_refs":{"base_sha":"0000bbbb","start_sha":"0000aaaa","head_sha":"1111aaaa"},"web_url":"https://gitlab.example.com/team/service/-/merge_requests/15","created_at":"2026-12-10T01:00:00Z","updated_at":"2026-12-10T02:00:00Z","author":{"username":"gl_dev"}}"#,
            ));
        }
        if req.url.ends_with("/merge_requests/15/commits?per_page=100") {
            return Ok(json_ok(
                200,
                r#"[{"id":"1111aaaa2222","short_id":"1111aaa","title":"feat: metrics","author_name":"Dev","created_at":"2026-12-10T01:05:00Z"}]"#,
            ));
        }
        if req.url.ends_with("/merge_requests/15/diffs") {
            return Ok(json_ok(
                200,
                r#"[{"old_path":"src/main.rs","new_path":"src/main.rs","diff":"@@ -1,1 +1,2 @@\n fn main() {}\n+// metrics\n"}]"#,
            ));
        }
        if req.url.contains("/merge_requests/15/notes") && req.method == "GET" {
            return Ok(json_ok(200, "[]"));
        }
        if req.url.ends_with("/merge_requests/15/notes") && req.method == "POST" {
            return Ok(json_ok(201, r#"{"id":1}"#));
        }
        if req.url.contains("/merge_requests/15/discussions") && req.method == "GET" {
            return Ok(json_ok(200, "[]"));
        }
        if req.url.ends_with("/merge_requests/15/discussions") && req.method == "POST" {
            return Ok(json_ok(201, r#"{"id":"disc-new"}"#));
        }
        if req.url.contains("/merge_requests/15/discussions/")
            && req.url.ends_with("/notes")
            && req.method == "POST"
        {
            if req.url.contains("/leak-pat-thread/notes") {
                let msg = format!(r#"{{"message":"Upstream error with {secret}"}}"#);
                return Ok(json_ok(502, &msg));
            }
            return Ok(json_ok(201, r#"{"id":201}"#));
        }
        if req.url.contains("/merge_requests/15/discussions/")
            && !req.url.ends_with("/notes")
            && req.method == "PUT"
        {
            if req.url.ends_with("/leak-pat-thread") {
                let msg = format!(r#"{{"message":"Upstream error with {secret}"}}"#);
                return Ok(json_ok(502, &msg));
            }
            return Ok(json_ok(200, r#"{"id":"disc-1","resolved":true}"#));
        }
        if req.url.ends_with("/merge_requests/15/approvals") {
            return Ok(json_ok(200, r#"{"approved":false,"approved_by":[]}"#));
        }
        if req.url.ends_with("/merge_requests/15/approve") && req.method == "POST" {
            return Ok(json_ok(201, r#"{"approved":true}"#));
        }
        if req.url.ends_with("/merge_requests/15/merge") && req.method == "PUT" {
            return Ok(json_ok(
                200,
                r#"{"iid":15,"state":"merged","merge_commit_sha":"deadbeef9999"}"#,
            ));
        }
        if req.url.contains("/repository/branches") && req.method == "GET" {
            return Ok(json_ok(
                200,
                r#"[{"name":"main","default":true,"protected":true},{"name":"staging","default":false,"protected":true}]"#,
            ));
        }
        if req.method == "GET" && req.url.ends_with("/merge_requests/10") {
            return Ok(json_ok(
                200,
                r#"{"iid":10,"title":"Hotfix","state":"merged","source_branch":"fix/hot","target_branch":"develop","merge_commit_sha":"cafe12345678"}"#,
            ));
        }
        if req.method == "POST" && req.url.ends_with("/repository/branches") {
            return Ok(json_ok(201, r#"{"name":"cherry-pick-cafe1234"}"#));
        }
        if req.method == "POST" && req.url.contains("/cherry_pick") {
            return Ok(json_ok(
                201,
                r#"{"id":"abcd1234","web_url":"https://gitlab.example.com/commit/abcd1234"}"#,
            ));
        }
        if req.method == "POST" && req.url.ends_with("/merge_requests") {
            return Ok(json_ok(
                201,
                r#"{"iid":33,"web_url":"https://gitlab.example.com/team/service/-/merge_requests/33"}"#,
            ));
        }
        if req.url.contains("/pulls?state=open") {
            return Ok(json_ok(200, "[]"));
        }

        // GitHub PR #7 on acme/app (versioned headSha/diff for revalidation tests)
        if req.method == "GET" && req.url.ends_with("/repos/acme/app/pulls/7") {
            let head_sha = if self.pr7_version.load(Ordering::SeqCst) == 0 {
                "sha-v1"
            } else {
                "sha-v2"
            };
            let body = json!({
                "number": 7,
                "title": "Add greeting",
                "body": "Implements greet helper",
                "state": "open",
                "draft": false,
                "html_url": "https://github.com/acme/app/pull/7",
                "user": { "login": "alice" },
                "head": { "ref": "feat/greet", "sha": head_sha },
                "base": { "ref": "main", "sha": "00001111" },
                "created_at": "2026-12-20T00:00:00Z",
                "updated_at": "2026-12-20T01:00:00Z"
            })
            .to_string();
            return Ok(json_ok(200, &body));
        }
        if req.method == "GET" && req.url.contains("/repos/acme/app/pulls/7/commits") {
            return Ok(json_ok(200, "[]"));
        }
        if req.method == "GET" && req.url.contains("/repos/acme/app/pulls/7/files") {
            let patch = if self.pr7_version.load(Ordering::SeqCst) == 0 {
                "@@ -1,2 +1,4 @@\n fn greet() {\n+    let a = 1;\n+    let b = 2;\n }\n"
            } else {
                "@@ -1,2 +1,3 @@\n fn greet() {\n+    let a = 2;\n }\n"
            };
            let body = json!([{
                "filename": "src/lib.rs",
                "status": "modified",
                "additions": 2,
                "deletions": 0,
                "patch": patch
            }])
            .to_string();
            return Ok(json_ok(200, &body));
        }
        if req.method == "GET" && req.url.contains("/repos/acme/app/issues/7/comments") {
            return Ok(json_ok(200, "[]"));
        }
        if req.method == "GET" && req.url.contains("/repos/acme/app/pulls/7/reviews") {
            return Ok(json_ok(200, "[]"));
        }
        if req.method == "POST" && req.url.ends_with("/repos/acme/app/pulls/7/reviews") {
            return Ok(json_ok(200, r#"{"id":1,"state":"COMMENTED"}"#));
        }
        if req.method == "GET" && req.url.contains("/repos/acme/app/pulls/7/comments") {
            return Ok(json_ok(200, "[]"));
        }
        if req.method == "POST"
            && req
                .url
                .ends_with("/repos/acme/app/pulls/7/comments/1001/replies")
        {
            return Ok(json_ok(
                201,
                r#"{"id":2002,"body":"reply","user":{"login":"gh_dev"},"created_at":"2026-12-20T00:00:00Z"}"#,
            ));
        }
        if req.url.contains("/repos/acme/app/commits/") && req.url.contains("/check-runs") {
            return Ok(json_ok(200, r#"{"check_runs":[]}"#));
        }
        if req.url.contains("/repos/acme/app/commits/") && req.url.ends_with("/status") {
            return Ok(json_ok(200, r#"{"statuses":[]}"#));
        }
        if req.method == "GET" && req.url.ends_with("/repos/acme/app") {
            return Ok(json_ok(
                200,
                r#"{"full_name":"acme/app","allow_merge_commit":true,"allow_squash_merge":true,"allow_rebase_merge":true}"#,
            ));
        }
        if req.method == "POST" && req.url.ends_with("/graphql") {
            let parsed: Value = serde_json::from_str(&body_text).unwrap_or(Value::Null);
            let query = parsed
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let thread_id = parsed
                .pointer("/variables/threadId")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            if thread_id == "PRRT_leak_pat" {
                let msg = format!(r#"{{"message":"GraphQL error with {secret}"}}"#);
                return Ok(json_ok(502, &msg));
            }
            if query.contains("unresolveReviewThread") {
                let body = json!({
                    "data": {
                        "unresolveReviewThread": {
                            "thread": { "id": thread_id, "isResolved": false }
                        }
                    }
                })
                .to_string();
                return Ok(json_ok(200, &body));
            }
            if query.contains("resolveReviewThread") {
                let body = json!({
                    "data": {
                        "resolveReviewThread": {
                            "thread": { "id": thread_id, "isResolved": true }
                        }
                    }
                })
                .to_string();
                return Ok(json_ok(200, &body));
            }
        }

        // PAT-leak PR #99 on acme/app
        if req.url.ends_with("/repos/acme/app/pulls/99")
            || req.url.ends_with("/repos/acme/app/pulls/99/reviews")
        {
            let msg = format!(r#"{{"message":"upstream failed for {secret}"}}"#);
            return Ok(json_ok(502, &msg));
        }

        Ok(json_ok(404, r#"{"message":"not found"}"#))
    }
}

struct CaptureCloneRunner {
    saw_askpass: Mutex<bool>,
}

impl GitCloneRunner for CaptureCloneRunner {
    fn clone_repo(
        &self,
        _clone_url: &str,
        target_path: &Path,
        extra_env: &[(String, String)],
        _cancel: &AtomicBool,
        _timeout: Duration,
    ) -> Result<(), String> {
        let has_askpass = extra_env.iter().any(|(k, _)| k == "GIT_ASKPASS");
        *self.saw_askpass.lock().unwrap() = has_askpass;
        std::fs::create_dir_all(target_path).map_err(|e| e.to_string())?;
        Ok(())
    }
}

async fn post_json(
    client: &reqwest::Client,
    url: String,
    token: &str,
    payload: Value,
) -> (reqwest::StatusCode, String) {
    let resp = client
        .post(url)
        .bearer_auth(token)
        .header("content-type", "application/json")
        .body(payload.to_string())
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let text = resp.text().await.unwrap();
    (status, text)
}

async fn post_raw(
    client: &reqwest::Client,
    url: String,
    token: &str,
    body: String,
) -> (reqwest::StatusCode, String) {
    let resp = client
        .post(url)
        .bearer_auth(token)
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let text = resp.text().await.unwrap();
    (status, text)
}

async fn put_json(
    client: &reqwest::Client,
    url: String,
    token: &str,
    payload: Value,
) -> (reqwest::StatusCode, String) {
    let resp = client
        .put(url)
        .bearer_auth(token)
        .header("content-type", "application/json")
        .body(payload.to_string())
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let text = resp.text().await.unwrap();
    (status, text)
}

async fn delete_json(
    client: &reqwest::Client,
    url: String,
    token: &str,
) -> (reqwest::StatusCode, String) {
    let resp = client.delete(url).bearer_auth(token).send().await.unwrap();
    let status = resp.status();
    let text = resp.text().await.unwrap();
    (status, text)
}

async fn get_json(
    client: &reqwest::Client,
    url: String,
    token: &str,
) -> (reqwest::StatusCode, Value) {
    let resp = client.get(url).bearer_auth(token).send().await.unwrap();
    let status = resp.status();
    let text = resp.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap())
}

#[derive(Default)]
struct PipeState {
    buf: VecDeque<u8>,
    closed: bool,
}

#[derive(Clone)]
struct PipeEnd(Arc<(Mutex<PipeState>, Condvar)>);

impl PipeEnd {
    fn pair() -> (Self, Self) {
        let shared = Arc::new((Mutex::new(PipeState::default()), Condvar::new()));
        (Self(Arc::clone(&shared)), Self(shared))
    }
}

impl Read for PipeEnd {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let (m, cv) = &*self.0;
        let mut st = m.lock().unwrap();
        while st.buf.is_empty() {
            if st.closed {
                return Ok(0);
            }
            st = cv.wait(st).unwrap();
        }
        let n = out.len().min(st.buf.len());
        for slot in out.iter_mut().take(n) {
            *slot = st.buf.pop_front().unwrap();
        }
        Ok(n)
    }
}

impl Write for PipeEnd {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let (m, cv) = &*self.0;
        let mut st = m.lock().unwrap();
        if st.closed {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "closed",
            ));
        }
        st.buf.extend(data);
        cv.notify_all();
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for PipeEnd {
    fn drop(&mut self) {
        let (m, cv) = &*self.0;
        m.lock().unwrap().closed = true;
        cv.notify_all();
    }
}

struct ScriptedBlockingAcpStarter {
    session_id: String,
    prompt_started: Arc<AtomicBool>,
    saw_cancel: Arc<AtomicBool>,
    cancel_release: Arc<(Mutex<bool>, Condvar)>,
}

impl ScriptedBlockingAcpStarter {
    fn new(session_id: &str) -> Self {
        Self {
            session_id: session_id.to_string(),
            prompt_started: Arc::new(AtomicBool::new(false)),
            saw_cancel: Arc::new(AtomicBool::new(false)),
            cancel_release: Arc::new((Mutex::new(false), Condvar::new())),
        }
    }
}

impl AcpStarter for ScriptedBlockingAcpStarter {
    fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
        let (c2s_r, c2s_w) = PipeEnd::pair();
        let (s2c_r, s2c_w) = PipeEnd::pair();
        let c2s_ctrl = Arc::clone(&c2s_w.0);
        let s2c_ctrl = Arc::clone(&s2c_w.0);
        let sid = self.session_id.clone();
        let prompt_started = Arc::clone(&self.prompt_started);
        let saw_cancel = Arc::clone(&self.saw_cancel);
        let cancel_release = Arc::clone(&self.cancel_release);
        let cancel_release_shutdown = Arc::clone(&self.cancel_release);
        let s2c_w = Arc::new(Mutex::new(s2c_w));

        let handle = std::thread::spawn(move || {
            let mut reader = BufReader::new(c2s_r);
            let mut line = String::new();
            let mut prompt_workers = Vec::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                let Ok(val) = serde_json::from_str::<Value>(&line) else {
                    line.clear();
                    continue;
                };
                line.clear();
                let method = val.get("method").and_then(|v| v.as_str()).unwrap_or("");
                let send_json = |w: &Arc<Mutex<PipeEnd>>, v: &Value| {
                    let mut raw = serde_json::to_vec(v).unwrap();
                    raw.push(b'\n');
                    let _ = w.lock().unwrap().write_all(&raw);
                };

                if method == "session/cancel" {
                    saw_cancel.store(true, Ordering::SeqCst);
                    let (m, cv) = &*cancel_release;
                    *m.lock().unwrap() = true;
                    cv.notify_all();
                    continue;
                }

                let Some(id) = val.get("id").cloned() else {
                    continue;
                };

                match method {
                    "initialize" => send_json(
                        &s2c_w,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "protocolVersion": 1 }
                        }),
                    ),
                    "session/new" => send_json(
                        &s2c_w,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "sessionId": sid }
                        }),
                    ),
                    "session/prompt" => {
                        prompt_started.store(true, Ordering::SeqCst);
                        let writer = Arc::clone(&s2c_w);
                        let release = Arc::clone(&cancel_release);
                        prompt_workers.push(std::thread::spawn(move || {
                            let (m, cv) = &*release;
                            let mut done = m.lock().unwrap();
                            let deadline = Instant::now() + Duration::from_secs(5);
                            while !*done {
                                let now = Instant::now();
                                if now >= deadline {
                                    break;
                                }
                                let (next, _) = cv
                                    .wait_timeout(done, deadline.saturating_duration_since(now))
                                    .unwrap();
                                done = next;
                            }
                            let mut raw = serde_json::to_vec(&json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "stopReason": "cancelled" }
                            }))
                            .unwrap();
                            raw.push(b'\n');
                            let _ = writer.lock().unwrap().write_all(&raw);
                        }));
                    }
                    _ => send_json(
                        &s2c_w,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {}
                        }),
                    ),
                }
            }
            for worker in prompt_workers {
                let _ = worker.join();
            }
        });

        Ok(AcpTransport {
            stdin: Box::new(c2s_w),
            stdout: Box::new(s2c_r),
            stderr: None,
            pid: None,
            shutdown: Box::new(move || {
                {
                    let (m, cv) = &*cancel_release_shutdown;
                    *m.lock().unwrap() = true;
                    cv.notify_all();
                }
                for ctrl in [c2s_ctrl, s2c_ctrl] {
                    let (m, cv) = &*ctrl;
                    m.lock().unwrap().closed = true;
                    cv.notify_all();
                }
                let _ = handle.join();
            }),
        })
    }
}

struct TestServerFixture {
    dir: PathBuf,
    handle: EmbeddedServerHandle,
    acp: Arc<AgentRuntime>,
    transport: MockGitForgeTransport,
    base: String,
    client: reqwest::Client,
    gl_repo_id: String,
    gh_repo_id: String,
}

impl TestServerFixture {
    async fn start(label: &str, acp_starter: Option<Arc<ScriptedBlockingAcpStarter>>) -> Self {
        let dir = temp_dir(label);
        let home_dir = dir.join("home");
        std::fs::create_dir_all(&home_dir).unwrap();

        let paths = WorkspacePaths::from_home(&home_dir);
        let settings = Arc::new(SettingsStore::open(dir.join("state.db")).unwrap());
        let (acp, _rx) = match acp_starter {
            Some(starter) => AgentRuntime::new(AcpConfig {
                home_dir: Some(home_dir.clone()),
                binary_path: Some(PathBuf::from("fake-agy")),
                app_data_dir: "antigravity".to_string(),
                disable_sandbox: true,
                agent_type: AgentType::Antigravity,
                starter,
            }),
            None => AgentRuntime::new(AcpConfig::default_antigravity(Some(&home_dir))),
        };
        acp.attach_settings_store(Arc::clone(&settings));
        let acp = Arc::new(acp);
        let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(NoopInhibitor)));
        let auto_approve = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));
        let transport = MockGitForgeTransport::default();

        let cfg = ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            access_token: Some("pin-9999".to_string()),
            home_dir: Some(home_dir),
            ..ServerConfig::default()
        };

        let handle = start_embedded_server_on_ephemeral_port_for_gitforge_test(
            cfg,
            paths,
            Arc::clone(&acp),
            AppInfo::default(),
            keep_awake,
            Some(settings),
            auto_approve,
            Arc::new(transport.clone()),
            None,
        )
        .expect("start server");

        let base = format!("http://{}", handle.local_addr());
        let client = reqwest::Client::new();

        let (st_gl, text_gl) = post_json(
            &client,
            format!("{base}/api/git/accounts"),
            "pin-9999",
            json!({
                "provider": "gitlab",
                "label": "Work GL",
                "baseUrl": "https://gitlab.example.com",
                "token": "glpat_valid_secret"
            }),
        )
        .await;
        assert_eq!(st_gl, reqwest::StatusCode::CREATED);
        let gl_acc_id = serde_json::from_str::<Value>(&text_gl).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();

        let (st_gh, text_gh) = post_json(
            &client,
            format!("{base}/api/git/accounts"),
            "pin-9999",
            json!({
                "provider": "github",
                "label": "GH",
                "token": "ghp_valid_secret"
            }),
        )
        .await;
        assert_eq!(st_gh, reqwest::StatusCode::CREATED);
        let gh_acc_id = serde_json::from_str::<Value>(&text_gh).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();

        let (st_r1, text_r1) = post_json(
            &client,
            format!("{base}/api/git/repos"),
            "pin-9999",
            json!({
                "accountId": gl_acc_id,
                "fullName": "team/service",
                "notifyNewPr": false
            }),
        )
        .await;
        assert_eq!(st_r1, reqwest::StatusCode::CREATED);
        let gl_repo_id = serde_json::from_str::<Value>(&text_r1).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();

        let (st_r2, text_r2) = post_json(
            &client,
            format!("{base}/api/git/repos"),
            "pin-9999",
            json!({
                "accountId": gh_acc_id,
                "fullName": "acme/app",
                "notifyNewPr": false
            }),
        )
        .await;
        assert_eq!(st_r2, reqwest::StatusCode::CREATED);
        let gh_repo_id = serde_json::from_str::<Value>(&text_r2).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();

        Self {
            dir,
            handle,
            acp,
            transport,
            base,
            client,
            gl_repo_id,
            gh_repo_id,
        }
    }

    fn shutdown(self) {
        self.handle.shutdown();
        self.acp.shutdown();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn gitforge_rest_endpoints_and_saved_account_clone_work_end_to_end() {
    let dir = temp_dir("e2e");
    let home_dir = dir.join("home");
    let ws_dir = home_dir.join("work");
    std::fs::create_dir_all(&ws_dir).unwrap();

    let paths = WorkspacePaths::from_home(&home_dir);
    let settings = Arc::new(SettingsStore::open(dir.join("state.db")).unwrap());
    let (acp, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(&home_dir)));
    let acp = Arc::new(acp);
    let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(NoopInhibitor)));
    let auto_approve = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));
    let clone_runner = Arc::new(CaptureCloneRunner {
        saw_askpass: Mutex::new(false),
    });

    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("pin-9999".to_string()),
        home_dir: Some(home_dir),
        ..ServerConfig::default()
    };

    let handle = start_embedded_server_on_ephemeral_port_for_gitforge_test(
        cfg,
        paths,
        acp,
        AppInfo::default(),
        keep_awake,
        Some(settings),
        auto_approve,
        Arc::new(MockGitForgeTransport::default()),
        Some(clone_runner.clone()),
    )
    .expect("start server");

    let base = format!("http://{}", handle.local_addr());
    let client = reqwest::Client::new();

    // 1. Auth required
    let unauth = client
        .get(format!("{base}/api/git/accounts"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 2. Bad PAT returns 401 and redacts secret
    let (bad_status, bad_text) = post_json(
        &client,
        format!("{base}/api/git/accounts"),
        "pin-9999",
        json!({
            "provider": "gitlab",
            "label": "Bad",
            "baseUrl": "https://gitlab.example.com",
            "token": "bad_secret_pat"
        }),
    )
    .await;
    assert_eq!(bad_status, reqwest::StatusCode::UNAUTHORIZED);
    assert!(!bad_text.contains("bad_secret_pat"));
    assert!(bad_text.contains("[REDACTED]"));

    // 3. Add valid GitLab + GitHub accounts; verify PAT omitted from response & /api/state
    let (st_gl, text_gl) = post_json(
        &client,
        format!("{base}/api/git/accounts"),
        "pin-9999",
        json!({
            "provider": "gitlab",
            "label": "Work GL",
            "baseUrl": "https://gitlab.example.com",
            "token": "glpat_valid_secret"
        }),
    )
    .await;
    assert_eq!(st_gl, reqwest::StatusCode::CREATED);
    assert!(!text_gl.contains("glpat_valid_secret"));
    let created_gl: Value = serde_json::from_str(&text_gl).unwrap();
    let gl_acc_id = created_gl["id"].as_str().unwrap().to_string();
    assert_eq!(created_gl["username"], "gl_dev");

    let (st_gh, text_gh) = post_json(
        &client,
        format!("{base}/api/git/accounts"),
        "pin-9999",
        json!({
            "provider": "github",
            "label": "GH",
            "token": "ghp_valid_secret"
        }),
    )
    .await;
    assert_eq!(st_gh, reqwest::StatusCode::CREATED);
    let created_gh: Value = serde_json::from_str(&text_gh).unwrap();
    let gh_acc_id = created_gh["id"].as_str().unwrap().to_string();

    // 4. Remote repos & add watched repos
    let (st_rem, remote) = get_json(
        &client,
        format!("{base}/api/git/accounts/{gl_acc_id}/remote-repos"),
        "pin-9999",
    )
    .await;
    assert_eq!(st_rem, reqwest::StatusCode::OK);
    assert_eq!(remote["repos"][0]["fullName"], "team/service");

    // 4b. Namespaces & Create Remote Repo (GitHub)
    let (st_ns, ns_body) = get_json(
        &client,
        format!("{base}/api/git/accounts/{gh_acc_id}/namespaces"),
        "pin-9999",
    )
    .await;
    assert_eq!(st_ns, reqwest::StatusCode::OK);
    assert_eq!(ns_body["namespaces"].as_array().unwrap().len(), 2);

    let (st_bad_cr, _) = post_json(
        &client,
        format!("{base}/api/git/accounts/{gh_acc_id}/repos"),
        "pin-9999",
        json!({ "name": "invalid/name", "private": true }),
    )
    .await;
    assert_eq!(st_bad_cr, reqwest::StatusCode::BAD_REQUEST);

    let (st_cr, cr_text) = post_json(
        &client,
        format!("{base}/api/git/accounts/{gh_acc_id}/repos"),
        "pin-9999",
        json!({
            "name": "new-repo",
            "description": "Created from API",
            "private": true,
            "watch": true
        }),
    )
    .await;
    assert_eq!(st_cr, reqwest::StatusCode::CREATED);
    let created_repo: Value = serde_json::from_str(&cr_text).unwrap();
    assert_eq!(created_repo["fullName"], "gh_dev/new-repo");
    assert_eq!(
        created_repo["cloneUrl"],
        "https://github.com/gh_dev/new-repo.git"
    );
    assert_eq!(created_repo["watchedRepo"]["fullName"], "gh_dev/new-repo");

    let (st_r1, text_r1) = post_json(
        &client,
        format!("{base}/api/git/repos"),
        "pin-9999",
        json!({
            "accountId": gl_acc_id,
            "fullName": "team/service",
            "notifyNewPr": true
        }),
    )
    .await;
    assert_eq!(st_r1, reqwest::StatusCode::CREATED);
    let gl_repo: Value = serde_json::from_str(&text_r1).unwrap();
    let gl_repo_id = gl_repo["id"].as_str().unwrap().to_string();

    let (st_r2, text_r2) = post_json(
        &client,
        format!("{base}/api/git/repos"),
        "pin-9999",
        json!({
            "accountId": gh_acc_id,
            "fullName": "acme/app",
            "notifyNewPr": true
        }),
    )
    .await;
    assert_eq!(st_r2, reqwest::StatusCode::CREATED);
    let gh_repo: Value = serde_json::from_str(&text_r2).unwrap();
    let gh_repo_id = gh_repo["id"].as_str().unwrap().to_string();

    // 5. /api/state exposes openPrCount, gitAccounts (no tokens), watchedRepos
    let (st_state, state_json) = get_json(&client, format!("{base}/api/state"), "pin-9999").await;
    assert_eq!(st_state, reqwest::StatusCode::OK);
    assert_eq!(state_json["openPrCount"], 1);
    assert!(!state_json.to_string().contains("glpat_valid_secret"));
    assert!(!state_json.to_string().contains("ghp_valid_secret"));

    // 6. List PRs, fetch detail & on-demand file diff, comment, approve, merge
    let (_, prs) = get_json(
        &client,
        format!("{base}/api/git/prs?state=open&refresh=1"),
        "pin-9999",
    )
    .await;
    assert_eq!(prs["prs"].as_array().unwrap().len(), 1);
    assert_eq!(prs["prs"][0]["number"], 15);

    let (_, detail) = get_json(
        &client,
        format!("{base}/api/git/prs/{gl_repo_id}/15"),
        "pin-9999",
    )
    .await;
    assert_eq!(detail["files"][0]["path"], "src/main.rs");

    let (_, diff) = get_json(
        &client,
        format!("{base}/api/git/prs/{gl_repo_id}/15/diff?path=src/main.rs"),
        "pin-9999",
    )
    .await;
    assert_eq!(diff["additions"], 1);

    let (st_c, _) = post_json(
        &client,
        format!("{base}/api/git/prs/{gl_repo_id}/15/comment"),
        "pin-9999",
        json!({ "body": "Looks good!" }),
    )
    .await;
    assert_eq!(st_c, reqwest::StatusCode::OK);

    let (st_a, _) = post_json(
        &client,
        format!("{base}/api/git/prs/{gl_repo_id}/15/review"),
        "pin-9999",
        json!({ "action": "approve" }),
    )
    .await;
    assert_eq!(st_a, reqwest::StatusCode::OK);

    let (st_m, merge_text) = post_json(
        &client,
        format!("{base}/api/git/prs/{gl_repo_id}/15/merge"),
        "pin-9999",
        json!({ "method": "squash", "deleteBranch": true }),
    )
    .await;
    assert_eq!(st_m, reqwest::StatusCode::OK);
    let merge_res: Value = serde_json::from_str(&merge_text).unwrap();
    assert_eq!(merge_res["merged"], true);

    // 7. GitLab branches + cherry-pick; GitHub cherry-pick returns 501
    let (_, branches) = get_json(
        &client,
        format!("{base}/api/git/repos/{gl_repo_id}/branches"),
        "pin-9999",
    )
    .await;
    assert_eq!(branches["branches"].as_array().unwrap().len(), 2);

    let (st_cp, cp_text) = post_json(
        &client,
        format!("{base}/api/git/prs/{gl_repo_id}/10/cherry-pick"),
        "pin-9999",
        json!({ "targetBranch": "staging", "createMergeRequest": true }),
    )
    .await;
    assert_eq!(st_cp, reqwest::StatusCode::OK);
    let cp_res: Value = serde_json::from_str(&cp_text).unwrap();
    assert_eq!(cp_res["cherryPicked"], true);
    assert_eq!(cp_res["mergeRequestNumber"], 33);

    let (st_gh_cp, _) = post_json(
        &client,
        format!("{base}/api/git/prs/{gh_repo_id}/1/cherry-pick"),
        "pin-9999",
        json!({ "targetBranch": "release", "createMergeRequest": true }),
    )
    .await;
    assert_eq!(st_gh_cp, reqwest::StatusCode::NOT_IMPLEMENTED);

    // 8. Stage 5A Clone using saved gitAccountId resolves PAT via GIT_ASKPASS server-side
    let (st_cl, clone_text) = post_json(
        &client,
        format!("{base}/api/projects/clone"),
        "pin-9999",
        json!({
            "url": "https://gitlab.example.com/team/service.git",
            "parentDir": ws_dir.to_string_lossy(),
            "gitAccountId": gl_acc_id,
        }),
    )
    .await;
    assert_eq!(st_cl, reqwest::StatusCode::ACCEPTED);
    assert!(!clone_text.contains("glpat_valid_secret"));
    let clone_body: Value = serde_json::from_str(&clone_text).unwrap();
    assert_eq!(clone_body["job"]["gitAccountId"], gl_acc_id);

    let deadline = Instant::now() + Duration::from_secs(3);
    while !*clone_runner.saw_askpass.lock().unwrap() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for clone runner"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    handle.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn pr_review_draft_crud_validation_revalidation_and_body_limit() {
    let fx = TestServerFixture::start("drafts", None).await;
    let draft_url = format!("{}/api/git/prs/{}/7/review-draft", fx.base, fx.gh_repo_id);

    // 1. Auth required
    let unauth = fx.client.get(&draft_url).send().await.unwrap();
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 2. Invalid PR number (0) on GET/PUT/DELETE
    let bad_url = format!("{}/api/git/prs/{}/0/review-draft", fx.base, fx.gh_repo_id);
    assert_eq!(
        fx.client
            .get(&bad_url)
            .bearer_auth("pin-9999")
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::BAD_REQUEST
    );
    let (st_bad_put, _) = put_json(&fx.client, bad_url.clone(), "pin-9999", json!({})).await;
    assert_eq!(st_bad_put, reqwest::StatusCode::BAD_REQUEST);
    let (st_bad_del, _) = delete_json(&fx.client, bad_url, "pin-9999").await;
    assert_eq!(st_bad_del, reqwest::StatusCode::BAD_REQUEST);

    // 3. GET before saving returns default empty draft
    let (st_empty, empty_draft) = get_json(&fx.client, draft_url.clone(), "pin-9999").await;
    assert_eq!(st_empty, reqwest::StatusCode::OK);
    assert_eq!(empty_draft["verdict"], "comment");
    assert_eq!(empty_draft["overallBody"], "");
    assert_eq!(empty_draft["comments"], json!([]));
    assert_eq!(empty_draft["updatedAt"], 0);

    // 4. PUT validation errors
    let (st_bad_verdict, _) = put_json(
        &fx.client,
        draft_url.clone(),
        "pin-9999",
        json!({ "verdict": "ship_it" }),
    )
    .await;
    assert_eq!(st_bad_verdict, reqwest::StatusCode::BAD_REQUEST);

    let (st_blank_body, _) = put_json(
        &fx.client,
        draft_url.clone(),
        "pin-9999",
        json!({
            "comments": [{
                "filePath": "src/lib.rs",
                "line": 2,
                "side": "new",
                "body": "   "
            }]
        }),
    )
    .await;
    assert_eq!(st_blank_body, reqwest::StatusCode::BAD_REQUEST);

    let (st_missing_path, _) = put_json(
        &fx.client,
        draft_url.clone(),
        "pin-9999",
        json!({
            "comments": [{
                "filePath": " ",
                "line": 2,
                "side": "new",
                "body": "Missing path"
            }]
        }),
    )
    .await;
    assert_eq!(st_missing_path, reqwest::StatusCode::BAD_REQUEST);

    let (st_zero_line, _) = put_json(
        &fx.client,
        draft_url.clone(),
        "pin-9999",
        json!({
            "comments": [{
                "filePath": "src/lib.rs",
                "line": 0,
                "side": "new",
                "body": "Line zero"
            }]
        }),
    )
    .await;
    assert_eq!(st_zero_line, reqwest::StatusCode::BAD_REQUEST);

    // 5. Unknown repo_id -> 404
    let (st_missing_repo, _) = put_json(
        &fx.client,
        format!("{}/api/git/prs/missing-repo/7/review-draft", fx.base),
        "pin-9999",
        json!({ "overallBody": "hello" }),
    )
    .await;
    assert_eq!(st_missing_repo, reqwest::StatusCode::NOT_FOUND);

    // 6. > 1 MiB body rejected with 413 Payload Too Large
    let oversized = json!({ "overallBody": "x".repeat(1024 * 1024 + 1024) }).to_string();
    let oversized_resp = fx
        .client
        .put(&draft_url)
        .bearer_auth("pin-9999")
        .header("content-type", "application/json")
        .body(oversized)
        .send()
        .await
        .unwrap();
    assert_eq!(
        oversized_resp.status(),
        reqwest::StatusCode::PAYLOAD_TOO_LARGE
    );

    // 7. Valid PUT persists draft (generating missing ID and timestamps, allowing outOfDiff line 0)
    let (st_save, save_text) = put_json(
        &fx.client,
        draft_url.clone(),
        "pin-9999",
        json!({
            "headSha": "sha-v1",
            "verdict": "request_changes",
            "overallBody": "Initial draft",
            "comments": [
                {
                    "id": "",
                    "filePath": "src/lib.rs",
                    "line": 2,
                    "side": "new",
                    "body": "Line 2 stays in diff"
                },
                {
                    "id": "c-line-4",
                    "filePath": "src/lib.rs",
                    "line": 4,
                    "side": "new",
                    "body": "Line 4 becomes stale"
                },
                {
                    "id": "c-general",
                    "filePath": "",
                    "line": 0,
                    "side": "new",
                    "body": "Out of diff note",
                    "outOfDiff": true
                }
            ]
        }),
    )
    .await;
    assert_eq!(st_save, reqwest::StatusCode::OK, "save failed: {save_text}");
    let saved: Value = serde_json::from_str(&save_text).unwrap();
    assert_eq!(saved["headSha"], "sha-v1");
    assert_eq!(saved["verdict"], "request_changes");
    assert!(saved["updatedAt"].as_i64().unwrap() > 0);
    let saved_comments = saved["comments"].as_array().unwrap();
    assert_eq!(saved_comments.len(), 3);
    assert!(!saved_comments[0]["id"].as_str().unwrap().is_empty());
    assert!(saved_comments[0]["createdAt"].as_i64().unwrap() > 0);

    // 8. GET returns persisted draft
    let (st_get, loaded) = get_json(&fx.client, draft_url.clone(), "pin-9999").await;
    assert_eq!(st_get, reqwest::StatusCode::OK);
    assert_eq!(loaded["overallBody"], "Initial draft");
    assert_eq!(loaded["comments"].as_array().unwrap().len(), 3);

    // 9. Revalidate via GET ?revalidate=true after PR moves to sha-v2 (line 4 now out of diff)
    fx.transport.set_pr7_version(1);
    let (st_reval_get, reval_get) = get_json(
        &fx.client,
        format!("{draft_url}?revalidate=true"),
        "pin-9999",
    )
    .await;
    assert_eq!(st_reval_get, reqwest::StatusCode::OK);
    assert_eq!(reval_get["headSha"], "sha-v2");
    let reval_comments = reval_get["comments"].as_array().unwrap();
    let line2 = reval_comments
        .iter()
        .find(|c| c["body"] == "Line 2 stays in diff")
        .unwrap();
    let line4 = reval_comments
        .iter()
        .find(|c| c["id"] == "c-line-4")
        .unwrap();
    assert_eq!(line2["outOfDiff"], false);
    assert_eq!(line4["outOfDiff"], true);

    // 10. Reset headSha to stale value and revalidate via POST .../review-draft/revalidate
    let mut stale_payload = reval_get.clone();
    stale_payload["headSha"] = json!("sha-old");
    let (st_reset, _) = put_json(&fx.client, draft_url.clone(), "pin-9999", stale_payload).await;
    assert_eq!(st_reset, reqwest::StatusCode::OK);

    let (st_reval_post, reval_post_text) = post_json(
        &fx.client,
        format!("{draft_url}/revalidate"),
        "pin-9999",
        json!({}),
    )
    .await;
    assert_eq!(st_reval_post, reqwest::StatusCode::OK);
    let reval_post: Value = serde_json::from_str(&reval_post_text).unwrap();
    assert_eq!(reval_post["headSha"], "sha-v2");

    // 11. PAT redaction on POST .../review-draft/revalidate for PR #99
    let leak_draft_url = format!("{}/api/git/prs/{}/99/review-draft", fx.base, fx.gh_repo_id);
    let (st_leak_save, _) = put_json(
        &fx.client,
        leak_draft_url.clone(),
        "pin-9999",
        json!({ "overallBody": "Draft on failing PR" }),
    )
    .await;
    assert_eq!(st_leak_save, reqwest::StatusCode::OK);
    let (st_leak_reval, leak_reval_text) = post_json(
        &fx.client,
        format!("{leak_draft_url}/revalidate"),
        "pin-9999",
        json!({}),
    )
    .await;
    assert_eq!(st_leak_reval, reqwest::StatusCode::BAD_GATEWAY);
    assert!(!leak_reval_text.contains("ghp_valid_secret"));
    assert!(leak_reval_text.contains("[REDACTED]"));

    // 12. DELETE clears draft and is idempotent
    let (st_del, del_text) = delete_json(&fx.client, draft_url.clone(), "pin-9999").await;
    assert_eq!(st_del, reqwest::StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&del_text).unwrap(),
        json!({ "ok": true })
    );
    let (_, after_del) = get_json(&fx.client, draft_url.clone(), "pin-9999").await;
    assert_eq!(after_del["overallBody"], "");
    assert_eq!(after_del["comments"], json!([]));

    let (st_del_again, _) = delete_json(&fx.client, draft_url, "pin-9999").await;
    assert_eq!(st_del_again, reqwest::StatusCode::OK);

    fx.shutdown();
}

#[tokio::test]
async fn pr_review_submit_legacy_batch_clear_draft_and_threads() {
    let fx = TestServerFixture::start("submit-threads", None).await;
    let gh_base = format!("{}/api/git/prs/{}/7", fx.base, fx.gh_repo_id);
    let gl_base = format!("{}/api/git/prs/{}/15", fx.base, fx.gl_repo_id);

    // 1. Validation errors on POST /review
    for bad in [
        json!({ "action": "comment", "body": "" }),
        json!({ "action": "request_changes", "body": "   " }),
        json!({ "action": "invalid", "body": "hello" }),
        json!({
            "action": "comment",
            "comments": [{ "filePath": "src/lib.rs", "line": 2, "side": "new", "body": "  " }]
        }),
    ] {
        let (st, text) = post_json(&fx.client, format!("{gh_base}/review"), "pin-9999", bad).await;
        assert_eq!(st, reqwest::StatusCode::BAD_REQUEST, "body: {text}");
    }

    // 2. Legacy payloads on GitHub PR #7
    let (st_app, app_text) = post_json(
        &fx.client,
        format!("{gh_base}/review"),
        "pin-9999",
        json!({ "action": "approve" }),
    )
    .await;
    assert_eq!(st_app, reqwest::StatusCode::OK);
    let app_json: Value = serde_json::from_str(&app_text).unwrap();
    assert_eq!(app_json["ok"], true);
    assert_eq!(app_json["submittedCommentIds"], json!([]));
    assert_eq!(app_json["foldedOutOfDiffCount"], 0);

    let (st_cmt, cmt_text) = post_json(
        &fx.client,
        format!("{gh_base}/review"),
        "pin-9999",
        json!({ "action": "comment", "body": "Legacy summary" }),
    )
    .await;
    assert_eq!(st_cmt, reqwest::StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&cmt_text).unwrap()["ok"],
        true
    );

    let (st_req, req_text) = post_json(
        &fx.client,
        format!("{gh_base}/review"),
        "pin-9999",
        json!({ "action": "request_changes", "body": "Please update" }),
    )
    .await;
    assert_eq!(st_req, reqwest::StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&req_text).unwrap()["ok"],
        true
    );

    // 3. Batch inline review + out-of-diff folding + clearDraft: true on GitHub PR #7
    let c1 = json!({
        "id": "c1",
        "filePath": "src/lib.rs",
        "line": 2,
        "side": "new",
        "body": "Inline comment on line 2"
    });
    let c2 = json!({
        "id": "c2",
        "filePath": "src/lib.rs",
        "line": 99,
        "side": "new",
        "body": "Out-of-diff note for line 99",
        "outOfDiff": true
    });
    let c3 = json!({
        "id": "c3",
        "filePath": "src/lib.rs",
        "line": 3,
        "side": "new",
        "body": "Keep this draft comment"
    });
    let (st_seed, _) = put_json(
        &fx.client,
        format!("{gh_base}/review-draft"),
        "pin-9999",
        json!({
            "headSha": "sha-v1",
            "verdict": "request_changes",
            "overallBody": "Draft summary",
            "comments": [c1, c2, c3]
        }),
    )
    .await;
    assert_eq!(st_seed, reqwest::StatusCode::OK);

    let (st_batch, batch_text) = post_json(
        &fx.client,
        format!("{gh_base}/review"),
        "pin-9999",
        json!({
            "action": "request_changes",
            "body": "",
            "commitSha": "sha-v1",
            "comments": [c1, c2],
            "clearDraft": true
        }),
    )
    .await;
    assert_eq!(
        st_batch,
        reqwest::StatusCode::OK,
        "batch failed: {batch_text}"
    );
    let batch_res: Value = serde_json::from_str(&batch_text).unwrap();
    assert_eq!(batch_res["ok"], true);
    assert_eq!(batch_res["submittedCommentIds"], json!(["c1"]));
    assert_eq!(batch_res["failedCommentIds"], json!([]));
    assert_eq!(batch_res["foldedOutOfDiffCount"], 1);

    let gh_review_req = fx
        .transport
        .recorded_requests()
        .into_iter()
        .rfind(|r| r.method == "POST" && r.url.ends_with("/repos/acme/app/pulls/7/reviews"))
        .expect("recorded GitHub review request");
    let gh_review_body: Value = serde_json::from_str(&gh_review_req.body).unwrap();
    assert_eq!(gh_review_body["event"], "REQUEST_CHANGES");
    assert_eq!(gh_review_body["commit_id"], "sha-v1");
    let gh_inline = gh_review_body["comments"].as_array().unwrap();
    assert_eq!(gh_inline.len(), 1);
    assert_eq!(gh_inline[0]["path"], "src/lib.rs");
    assert_eq!(gh_inline[0]["line"], 2);
    assert_eq!(gh_inline[0]["side"], "RIGHT");
    assert!(
        gh_review_body["body"]
            .as_str()
            .unwrap()
            .contains("Out-of-diff note for line 99")
    );

    let (_, remaining_draft) =
        get_json(&fx.client, format!("{gh_base}/review-draft"), "pin-9999").await;
    assert_eq!(remaining_draft["overallBody"], "");
    assert_eq!(remaining_draft["verdict"], "comment");
    let remaining_comments = remaining_draft["comments"].as_array().unwrap();
    assert_eq!(remaining_comments.len(), 1);
    assert_eq!(remaining_comments[0]["id"], "c3");

    let (st_final, _) = post_json(
        &fx.client,
        format!("{gh_base}/review"),
        "pin-9999",
        json!({
            "action": "comment",
            "body": "",
            "commitSha": "sha-v1",
            "comments": [c3],
            "clearDraft": true
        }),
    )
    .await;
    assert_eq!(st_final, reqwest::StatusCode::OK);
    let (_, cleared_draft) =
        get_json(&fx.client, format!("{gh_base}/review-draft"), "pin-9999").await;
    assert_eq!(cleared_draft["comments"], json!([]));

    // 4. Batch inline review on GitLab MR #15
    let gl_comment = json!({
        "id": "gl-1",
        "filePath": "src/main.rs",
        "line": 2,
        "side": "new",
        "body": "Check metric name"
    });
    let (st_gl_seed, _) = put_json(
        &fx.client,
        format!("{gl_base}/review-draft"),
        "pin-9999",
        json!({
            "headSha": "1111aaaa",
            "comments": [gl_comment]
        }),
    )
    .await;
    assert_eq!(st_gl_seed, reqwest::StatusCode::OK);

    let (st_gl_batch, gl_batch_text) = post_json(
        &fx.client,
        format!("{gl_base}/review"),
        "pin-9999",
        json!({
            "action": "comment",
            "body": "",
            "comments": [gl_comment],
            "clearDraft": true
        }),
    )
    .await;
    assert_eq!(
        st_gl_batch,
        reqwest::StatusCode::OK,
        "gitlab batch failed: {gl_batch_text}"
    );
    let gl_batch_res: Value = serde_json::from_str(&gl_batch_text).unwrap();
    assert_eq!(gl_batch_res["ok"], true);
    assert_eq!(gl_batch_res["submittedCommentIds"], json!(["gl-1"]));
    let gl_disc_req = fx
        .transport
        .recorded_requests()
        .into_iter()
        .rfind(|r| r.method == "POST" && r.url.ends_with("/merge_requests/15/discussions"))
        .expect("recorded GitLab discussion request");
    let gl_disc_body: Value = serde_json::from_str(&gl_disc_req.body).unwrap();
    assert_eq!(gl_disc_body["position"]["new_line"], 2);
    let (_, gl_cleared) = get_json(&fx.client, format!("{gl_base}/review-draft"), "pin-9999").await;
    assert_eq!(gl_cleared["comments"], json!([]));

    // 5. Thread reply & resolve (GitHub & GitLab)
    assert_eq!(
        fx.client
            .post(format!("{gh_base}/threads/1001/reply"))
            .header("content-type", "application/json")
            .body(json!({ "body": "no auth" }).to_string())
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        fx.client
            .post(format!("{gh_base}/threads/PRRT_1/resolve"))
            .header("content-type", "application/json")
            .body(json!({ "resolved": true }).to_string())
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );

    let (st_empty_reply, _) = post_json(
        &fx.client,
        format!("{gh_base}/threads/1001/reply"),
        "pin-9999",
        json!({ "body": "   " }),
    )
    .await;
    assert_eq!(st_empty_reply, reqwest::StatusCode::BAD_REQUEST);

    let (st_gh_reply, gh_reply_text) = post_json(
        &fx.client,
        format!("{gh_base}/threads/1001/reply"),
        "pin-9999",
        json!({ "body": "Fixed!" }),
    )
    .await;
    assert_eq!(st_gh_reply, reqwest::StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&gh_reply_text).unwrap(),
        json!({ "ok": true })
    );
    assert!(fx.transport.recorded_requests().iter().any(|r| {
        r.method == "POST"
            && r.url
                .ends_with("/repos/acme/app/pulls/7/comments/1001/replies")
    }));

    let (st_gl_reply, gl_reply_text) = post_json(
        &fx.client,
        format!("{gl_base}/threads/disc-1/reply"),
        "pin-9999",
        json!({ "body": "Done" }),
    )
    .await;
    assert_eq!(st_gl_reply, reqwest::StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&gl_reply_text).unwrap(),
        json!({ "ok": true })
    );
    assert!(fx.transport.recorded_requests().iter().any(|r| {
        r.method == "POST"
            && r.url
                .ends_with("/merge_requests/15/discussions/disc-1/notes")
    }));

    let (st_missing_resolved, _) = post_json(
        &fx.client,
        format!("{gh_base}/threads/PRRT_1/resolve"),
        "pin-9999",
        json!({}),
    )
    .await;
    assert_eq!(st_missing_resolved, reqwest::StatusCode::BAD_REQUEST);

    let (st_gh_res, gh_res_text) = post_json(
        &fx.client,
        format!("{gh_base}/threads/PRRT_1/resolve"),
        "pin-9999",
        json!({ "resolved": true }),
    )
    .await;
    assert_eq!(st_gh_res, reqwest::StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&gh_res_text).unwrap(),
        json!({ "ok": true, "resolved": true })
    );

    let (st_gh_unres, gh_unres_text) = post_json(
        &fx.client,
        format!("{gh_base}/threads/PRRT_1/resolve"),
        "pin-9999",
        json!({ "resolved": false }),
    )
    .await;
    assert_eq!(st_gh_unres, reqwest::StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&gh_unres_text).unwrap(),
        json!({ "ok": true, "resolved": false })
    );
    let gql_reqs: Vec<_> = fx
        .transport
        .recorded_requests()
        .into_iter()
        .filter(|r| r.method == "POST" && r.url.ends_with("/graphql"))
        .collect();
    assert!(
        gql_reqs
            .iter()
            .any(|r| r.body.contains("resolveReviewThread"))
    );
    assert!(
        gql_reqs
            .iter()
            .any(|r| r.body.contains("unresolveReviewThread"))
    );

    let (st_gl_res, gl_res_text) = post_json(
        &fx.client,
        format!("{gl_base}/threads/disc-1/resolve"),
        "pin-9999",
        json!({ "resolved": true }),
    )
    .await;
    assert_eq!(st_gl_res, reqwest::StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&gl_res_text).unwrap(),
        json!({ "ok": true, "resolved": true })
    );
    assert!(
        fx.transport
            .recorded_requests()
            .iter()
            .any(|r| r.method == "PUT" && r.url.ends_with("/merge_requests/15/discussions/disc-1"))
    );

    // 6. PAT redaction on review submit and thread reply/resolve
    let (st_rev_leak, rev_leak_text) = post_json(
        &fx.client,
        format!("{}/api/git/prs/{}/99/review", fx.base, fx.gh_repo_id),
        "pin-9999",
        json!({ "action": "comment", "body": "Trigger upstream error" }),
    )
    .await;
    assert_eq!(st_rev_leak, reqwest::StatusCode::BAD_GATEWAY);
    assert!(!rev_leak_text.contains("ghp_valid_secret"));
    assert!(rev_leak_text.contains("[REDACTED]"));

    let (st_gl_reply_leak, gl_reply_leak_text) = post_json(
        &fx.client,
        format!("{gl_base}/threads/leak-pat-thread/reply"),
        "pin-9999",
        json!({ "body": "Trigger leak" }),
    )
    .await;
    assert_eq!(st_gl_reply_leak, reqwest::StatusCode::BAD_GATEWAY);
    assert!(!gl_reply_leak_text.contains("glpat_valid_secret"));
    assert!(gl_reply_leak_text.contains("[REDACTED]"));

    let (st_gl_res_leak, gl_res_leak_text) = post_json(
        &fx.client,
        format!("{gl_base}/threads/leak-pat-thread/resolve"),
        "pin-9999",
        json!({ "resolved": true }),
    )
    .await;
    assert_eq!(st_gl_res_leak, reqwest::StatusCode::BAD_GATEWAY);
    assert!(!gl_res_leak_text.contains("glpat_valid_secret"));
    assert!(gl_res_leak_text.contains("[REDACTED]"));

    let (st_gh_res_leak, gh_res_leak_text) = post_json(
        &fx.client,
        format!("{gh_base}/threads/PRRT_leak_pat/resolve"),
        "pin-9999",
        json!({ "resolved": true }),
    )
    .await;
    // GitHub maps non-401/403/429 GraphQL failures to NotSupported (501) while scrubbing the PAT.
    assert_eq!(st_gh_res_leak, reqwest::StatusCode::NOT_IMPLEMENTED);
    assert!(!gh_res_leak_text.contains("ghp_valid_secret"));
    assert!(gh_res_leak_text.contains("[REDACTED]"));

    fx.shutdown();
}

#[tokio::test]
async fn pr_agent_review_start_validation_conflict_cancel_and_pat_redaction() {
    let starter = Arc::new(ScriptedBlockingAcpStarter::new("sess-api-review-1"));
    let fx = TestServerFixture::start("agent-review", Some(Arc::clone(&starter))).await;
    let start_url = format!("{}/api/git/prs/{}/7/agent-review", fx.base, fx.gh_repo_id);
    let cancel_url = format!("{start_url}/cancel");

    // 1. Auth required
    assert_eq!(
        fx.client
            .post(&start_url)
            .header("content-type", "application/json")
            .body(json!({}).to_string())
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        fx.client.post(&cancel_url).send().await.unwrap().status(),
        reqwest::StatusCode::UNAUTHORIZED
    );

    // 2. Invalid PR number, bad JSON/focusPreset, unknown/unavailable agent
    let bad_pr_url = format!("{}/api/git/prs/{}/0/agent-review", fx.base, fx.gh_repo_id);
    let (st_bad_num, _) = post_json(&fx.client, bad_pr_url, "pin-9999", json!({})).await;
    assert_eq!(st_bad_num, reqwest::StatusCode::BAD_REQUEST);

    let (st_bad_json, _) = post_raw(
        &fx.client,
        start_url.clone(),
        "pin-9999",
        "{invalid-json".to_string(),
    )
    .await;
    assert_eq!(st_bad_json, reqwest::StatusCode::BAD_REQUEST);

    let (st_bad_preset, _) = post_json(
        &fx.client,
        start_url.clone(),
        "pin-9999",
        json!({ "focusPreset": "not_a_preset" }),
    )
    .await;
    assert_eq!(st_bad_preset, reqwest::StatusCode::BAD_REQUEST);

    let (st_unknown_agent, _) = post_json(
        &fx.client,
        start_url.clone(),
        "pin-9999",
        json!({ "agentType": "unknown-agent" }),
    )
    .await;
    assert_eq!(st_unknown_agent, reqwest::StatusCode::BAD_REQUEST);

    let (st_unavail_agent, _) = post_json(
        &fx.client,
        start_url.clone(),
        "pin-9999",
        json!({ "agentType": "opencode" }),
    )
    .await;
    assert_eq!(st_unavail_agent, reqwest::StatusCode::BAD_REQUEST);

    // 3. Unknown repo -> 404; cancel with no active run -> 404
    let (st_missing_repo, _) = post_json(
        &fx.client,
        format!("{}/api/git/prs/missing-repo/7/agent-review", fx.base),
        "pin-9999",
        json!({ "agentType": "antigravity" }),
    )
    .await;
    assert_eq!(st_missing_repo, reqwest::StatusCode::NOT_FOUND);

    let (st_no_active, _) = post_json(&fx.client, cancel_url.clone(), "pin-9999", json!({})).await;
    assert_eq!(st_no_active, reqwest::StatusCode::NOT_FOUND);

    // 4. PAT redaction when upstream PR detail fetch fails
    let (st_leak, leak_text) = post_json(
        &fx.client,
        format!("{}/api/git/prs/{}/99/agent-review", fx.base, fx.gh_repo_id),
        "pin-9999",
        json!({ "agentType": "antigravity" }),
    )
    .await;
    assert_eq!(st_leak, reqwest::StatusCode::BAD_GATEWAY);
    assert!(!leak_text.contains("ghp_valid_secret"));
    assert!(leak_text.contains("[REDACTED]"));

    // 5. Start agent review -> 202 Accepted
    let (st_start, start_text) = post_json(
        &fx.client,
        start_url.clone(),
        "pin-9999",
        json!({
            "agentType": "antigravity",
            "focusPreset": "bugs_and_security",
            "extraInstructions": "Check error handling"
        }),
    )
    .await;
    assert_eq!(
        st_start,
        reqwest::StatusCode::ACCEPTED,
        "start failed: {start_text}"
    );
    let started: Value = serde_json::from_str(&start_text).unwrap();
    assert_eq!(started["agentRun"]["status"], "running");
    assert_eq!(started["agentRun"]["focusPreset"], "bugs_and_security");
    assert_eq!(started["agentRun"]["contextMode"], "diff_only");

    // 6. Duplicate start while active -> 409 Conflict
    let (st_dup, _) = post_json(
        &fx.client,
        start_url,
        "pin-9999",
        json!({ "agentType": "antigravity" }),
    )
    .await;
    assert_eq!(st_dup, reqwest::StatusCode::CONFLICT);

    // 7. Wait for prompt start, then cancel -> 200 OK with cancelled run
    let prompt_deadline = Instant::now() + Duration::from_secs(5);
    while !starter.prompt_started.load(Ordering::SeqCst) {
        assert!(Instant::now() < prompt_deadline, "prompt never started");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let (st_cancel, cancel_text) =
        post_json(&fx.client, cancel_url.clone(), "pin-9999", json!({})).await;
    assert_eq!(
        st_cancel,
        reqwest::StatusCode::OK,
        "cancel failed: {cancel_text}"
    );
    let cancelled: Value = serde_json::from_str(&cancel_text).unwrap();
    assert_eq!(cancelled["agentRun"]["status"], "cancelled");
    assert!(cancelled["agentRun"]["finishedAt"].is_number());

    let cancel_deadline = Instant::now() + Duration::from_secs(2);
    while !starter.saw_cancel.load(Ordering::SeqCst) {
        assert!(
            Instant::now() < cancel_deadline,
            "expected session/cancel notification"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // 8. Repeat cancel -> 404 Not Found
    let (st_cancel_again, _) = post_json(&fx.client, cancel_url, "pin-9999", json!({})).await;
    assert_eq!(st_cancel_again, reqwest::StatusCode::NOT_FOUND);

    fx.shutdown();
}
