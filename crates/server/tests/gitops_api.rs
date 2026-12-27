use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use agent_desk_core::AppInfo;
use agent_desk_core::acp::{AcpConfig, AgentRuntime};
use agent_desk_core::agent_store::record_agent_session_created;
use agent_desk_core::auto_approve::{AutoApproveConfig, AutoApproveManager};
use agent_desk_core::keepawake::{KeepAwakeManager, SleepInhibitor};
use agent_desk_core::models::AgentType;
use agent_desk_core::settings_store::SettingsStore;
use agent_desk_core::workspace::WorkspacePaths;
use agent_desk_server::{
    EmbeddedServerHandle, ServerConfig, start_embedded_server_on_ephemeral_port,
};
use reqwest::StatusCode;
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

fn temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "agent-desk-gitops-api-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-c")
        .arg("user.name=Test User")
        .arg("-c")
        .arg("user.email=test@example.com")
        .arg("-c")
        .arg("commit.gpgsign=false")
        .arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {:?} failed: stdout={} stderr={}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_git_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git_in(dir, &["init", "-b", "main"]);
    fs::write(dir.join("README.md"), "hello\n").unwrap();
    git_in(dir, &["add", "README.md"]);
    git_in(dir, &["commit", "-m", "initial commit"]);
    git_in(dir, &["config", "user.name", "Test User"]);
    git_in(dir, &["config", "user.email", "test@example.com"]);
    git_in(dir, &["config", "commit.gpgsign", "false"]);
}

async fn read_json(resp: reqwest::Response) -> Value {
    let bytes = resp.bytes().await.unwrap();
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|err| panic!("invalid json ({err}): {}", String::from_utf8_lossy(&bytes)))
}

async fn post_json(client: &reqwest::Client, url: String, payload: Value) -> reqwest::Response {
    client
        .post(url)
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&payload).unwrap())
        .send()
        .await
        .unwrap()
}

struct TestHarness {
    _root: PathBuf,
    repo: PathBuf,
    outside_repo: PathBuf,
    handle: EmbeddedServerHandle,
    client: reqwest::Client,
}

impl TestHarness {
    fn start(label: &str, token: Option<&str>) -> Self {
        let root = temp_dir(label);
        let allowed = root.join("allowed");
        let home = allowed.join("home");
        let repo = allowed.join("repo");
        let outside_repo = root.join("outside-repo");
        fs::create_dir_all(&home).unwrap();
        init_git_repo(&repo);
        init_git_repo(&outside_repo);

        let paths = WorkspacePaths::from_home(&home);
        let settings = Arc::new(SettingsStore::open(root.join("state.db")).unwrap());
        record_agent_session_created(
            &settings,
            &AgentType::Codex,
            "codex-gitops-1",
            &repo.to_string_lossy(),
            "repo",
            "gitops test",
            1_700_000_000_000,
        )
        .unwrap();
        record_agent_session_created(
            &settings,
            &AgentType::Codex,
            "codex-gitops-outside",
            &outside_repo.to_string_lossy(),
            "outside-repo",
            "outside test",
            1_700_000_000_000,
        )
        .unwrap();

        let (acp, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(&home)));
        let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(NoopInhibitor)));
        let auto_approve = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));
        let cfg = ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            access_token: token.map(ToString::to_string),
            allowed_roots: Some(vec![allowed]),
            home_dir: Some(home),
            node_name: Some("TestMac".to_string()),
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
            Some(settings),
            auto_approve,
        )
        .expect("server should start");

        Self {
            _root: root,
            repo,
            outside_repo,
            handle,
            client: reqwest::Client::new(),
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

#[tokio::test]
async fn gitops_endpoints_require_auth_and_enforce_allowed_roots() {
    let harness = TestHarness::start("auth-roots", Some("secret-pin"));

    let unauth = harness
        .client
        .get(harness.url("/api/sessions/codex-gitops-1/git/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let outside = harness
        .client
        .get(harness.url("/api/sessions/codex-gitops-outside/git/status"))
        .bearer_auth("secret-pin")
        .send()
        .await
        .unwrap();
    assert_eq!(outside.status(), StatusCode::FORBIDDEN);
    let body = read_json(outside).await;
    assert_eq!(body["code"], "outside_allowed_roots");
    assert!(harness.outside_repo.exists());

    let missing = harness
        .client
        .get(harness.url("/api/sessions/codex-nope/git/status"))
        .bearer_auth("secret-pin")
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn gitops_stage_unstage_commit_branch_stash_log_and_prompts_flow() {
    let harness = TestHarness::start("flow", None);
    let base = "/api/sessions/codex-gitops-1/git";

    // Initial clean status
    let status_resp = harness
        .client
        .get(harness.url(&format!("{base}/status")))
        .send()
        .await
        .unwrap();
    assert_eq!(status_resp.status(), StatusCode::OK);
    let status = read_json(status_resp).await;
    assert_eq!(status["branch"], "main");
    assert_eq!(status["isProtectedBranch"], true);
    assert_eq!(status["isDirty"], false);
    assert_eq!(status["aheadBehind"]["ahead"], 0);
    assert_eq!(status["aheadBehind"]["behind"], 0);

    // Nothing to commit -> 409
    let empty_commit = post_json(
        &harness.client,
        harness.url(&format!("{base}/commit")),
        json!({ "message": "feat: nothing" }),
    )
    .await;
    assert_eq!(empty_commit.status(), StatusCode::CONFLICT);
    assert_eq!(read_json(empty_commit).await["code"], "nothing_to_commit");

    // Blank commit message -> 400
    let blank_msg = post_json(
        &harness.client,
        harness.url(&format!("{base}/commit")),
        json!({ "message": "   " }),
    )
    .await;
    assert_eq!(blank_msg.status(), StatusCode::BAD_REQUEST);
    assert_eq!(read_json(blank_msg).await["code"], "empty_commit_message");

    // Create untracked file -> stage -> unstage -> stage -> commit
    fs::write(harness.repo.join("notes.txt"), "first line\n").unwrap();

    let staged_resp = post_json(
        &harness.client,
        harness.url(&format!("{base}/stage")),
        json!({ "path": "notes.txt" }),
    )
    .await;
    assert_eq!(staged_resp.status(), StatusCode::OK);
    let staged = read_json(staged_resp).await;
    assert_eq!(staged["stagedCount"], 1);
    assert_eq!(staged["untrackedCount"], 0);

    // Commit message prompt reads staged diff automatically
    let commit_prompt_resp = harness
        .client
        .post(harness.url(&format!("{base}/commit-message-prompt")))
        .body("")
        .send()
        .await
        .unwrap();
    assert_eq!(commit_prompt_resp.status(), StatusCode::OK);
    let commit_prompt = read_json(commit_prompt_resp).await;
    assert_eq!(commit_prompt["hasStagedDiff"], true);
    assert!(
        commit_prompt["prompt"]
            .as_str()
            .unwrap()
            .contains("Conventional Commit")
    );
    assert!(
        commit_prompt["prompt"]
            .as_str()
            .unwrap()
            .contains("first line")
    );

    let unstaged_resp = post_json(
        &harness.client,
        harness.url(&format!("{base}/unstage")),
        json!({ "path": "notes.txt" }),
    )
    .await;
    assert_eq!(unstaged_resp.status(), StatusCode::OK);
    let unstaged = read_json(unstaged_resp).await;
    assert_eq!(unstaged["stagedCount"], 0);
    assert_eq!(unstaged["untrackedCount"], 1);

    let stage_all_resp = post_json(
        &harness.client,
        harness.url(&format!("{base}/stage")),
        json!({ "all": true }),
    )
    .await;
    assert_eq!(stage_all_resp.status(), StatusCode::OK);

    let committed_resp = post_json(
        &harness.client,
        harness.url(&format!("{base}/commit")),
        json!({ "message": "feat: add notes" }),
    )
    .await;
    assert_eq!(committed_resp.status(), StatusCode::OK);
    let committed = read_json(committed_resp).await;
    assert_eq!(committed["branch"], "main");
    assert_eq!(committed["isProtectedBranch"], true);
    assert!(!committed["commitHash"].as_str().unwrap().is_empty());

    // Log returns newest commit first
    let log_resp = harness
        .client
        .get(harness.url(&format!("{base}/log?limit=5")))
        .send()
        .await
        .unwrap();
    assert_eq!(log_resp.status(), StatusCode::OK);
    let log = read_json(log_resp).await;
    let commits = log["commits"].as_array().unwrap();
    assert_eq!(commits.len(), 2);
    assert_eq!(commits[0]["subject"], "feat: add notes");
    assert_eq!(commits[1]["subject"], "initial commit");

    // Push/pull without upstream -> 409
    let push_resp = harness
        .client
        .post(harness.url(&format!("{base}/push")))
        .send()
        .await
        .unwrap();
    assert_eq!(push_resp.status(), StatusCode::CONFLICT);
    assert_eq!(read_json(push_resp).await["code"], "no_upstream");

    let pull_resp = harness
        .client
        .post(harness.url(&format!("{base}/pull")))
        .send()
        .await
        .unwrap();
    assert_eq!(pull_resp.status(), StatusCode::CONFLICT);
    assert_eq!(read_json(pull_resp).await["code"], "no_upstream");

    // Branches: create, list, dirty switch conflict, stash push, switch, stash pop
    let created_branch = post_json(
        &harness.client,
        harness.url(&format!("{base}/branches")),
        json!({ "name": "feat/review-api" }),
    )
    .await;
    assert_eq!(created_branch.status(), StatusCode::CREATED);
    assert_eq!(read_json(created_branch).await["name"], "feat/review-api");

    let branches_resp = harness
        .client
        .get(harness.url(&format!("{base}/branches")))
        .send()
        .await
        .unwrap();
    assert_eq!(branches_resp.status(), StatusCode::OK);
    let branches_list = read_json(branches_resp).await;
    assert!(
        branches_list["branches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["name"] == "feat/review-api")
    );

    // Modify tracked file to test review prompt auto-diff & dirty switch guard
    fs::write(harness.repo.join("notes.txt"), "first line\nsecond line\n").unwrap();

    let review_resp = post_json(
        &harness.client,
        harness.url(&format!("{base}/review-prompt")),
        json!({
            "focusPreset": "tests_and_edge_cases",
            "comments": [{
                "filePath": "notes.txt",
                "line": 2,
                "lineType": "add",
                "body": "Add a unit test covering the second line."
            }],
            "overallNote": "Focus on edge cases."
        }),
    )
    .await;
    assert_eq!(review_resp.status(), StatusCode::OK);
    let review_prompt = read_json(review_resp).await;
    assert_eq!(review_prompt["commentCount"], 1);
    let prompt_text = review_prompt["prompt"].as_str().unwrap();
    assert!(prompt_text.contains("Tests & edge cases"));
    assert!(prompt_text.contains("notes.txt:2"));
    assert!(prompt_text.contains("Add a unit test covering the second line."));
    assert!(prompt_text.contains("second line"));
    assert!(prompt_text.contains("Focus on edge cases."));

    let dirty_switch = post_json(
        &harness.client,
        harness.url(&format!("{base}/branches/switch")),
        json!({ "name": "feat/review-api" }),
    )
    .await;
    assert_eq!(dirty_switch.status(), StatusCode::CONFLICT);
    assert_eq!(read_json(dirty_switch).await["code"], "dirty_working_tree");

    let stash_push_resp = post_json(
        &harness.client,
        harness.url(&format!("{base}/stash/push")),
        json!({ "message": "wip review", "includeUntracked": true }),
    )
    .await;
    assert_eq!(stash_push_resp.status(), StatusCode::OK);
    assert_eq!(read_json(stash_push_resp).await["saved"], true);

    let stash_list_resp = harness
        .client
        .get(harness.url(&format!("{base}/stash")))
        .send()
        .await
        .unwrap();
    assert_eq!(stash_list_resp.status(), StatusCode::OK);
    assert_eq!(
        read_json(stash_list_resp).await["stashes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let switched = post_json(
        &harness.client,
        harness.url(&format!("{base}/branches/switch")),
        json!({ "name": "feat/review-api" }),
    )
    .await;
    assert_eq!(switched.status(), StatusCode::OK);
    let switched_body = read_json(switched).await;
    assert_eq!(switched_body["status"], "switched");
    assert_eq!(switched_body["branch"], "feat/review-api");

    let pop_resp = harness
        .client
        .post(harness.url(&format!("{base}/stash/pop")))
        .body("")
        .send()
        .await
        .unwrap();
    assert_eq!(pop_resp.status(), StatusCode::OK);

    let stash_list_after_resp = harness
        .client
        .get(harness.url(&format!("{base}/stash")))
        .send()
        .await
        .unwrap();
    assert_eq!(stash_list_after_resp.status(), StatusCode::OK);
    assert_eq!(
        read_json(stash_list_after_resp).await["stashes"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}
