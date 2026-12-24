use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_desk_core::AppInfo;
use agent_desk_core::acp::{AcpConfig, AgentRuntime};
use agent_desk_core::auto_approve::{AutoApproveConfig, AutoApproveManager};
use agent_desk_core::gitforge::{
    GitForgeError, GitForgeHttpRequest, GitForgeHttpResponse, GitForgeHttpTransport,
};
use agent_desk_core::keepawake::{KeepAwakeManager, SleepInhibitor};
use agent_desk_core::projectfs::GitCloneRunner;
use agent_desk_core::settings_store::SettingsStore;
use agent_desk_core::workspace::WorkspacePaths;
use agent_desk_server::{ServerConfig, start_embedded_server_on_ephemeral_port_for_gitforge_test};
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

struct MockGitForgeTransport;

impl GitForgeHttpTransport for MockGitForgeTransport {
    fn send(&self, req: GitForgeHttpRequest) -> Result<GitForgeHttpResponse, GitForgeError> {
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
                r#"{"iid":15,"title":"Add metrics","description":"desc","state":"opened","source_branch":"feat/metrics","target_branch":"main","sha":"1111aaaa","web_url":"https://gitlab.example.com/team/service/-/merge_requests/15","created_at":"2026-12-10T01:00:00Z","updated_at":"2026-12-10T02:00:00Z","author":{"username":"gl_dev"}}"#,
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
        Arc::new(MockGitForgeTransport),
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
