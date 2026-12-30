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
use agent_desk_core::models::{AgentType, Project};
use agent_desk_core::projects::upsert_project;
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
    project_id: String,
    outside_project_id: String,
    nongit_project_id: String,
    handle: EmbeddedServerHandle,
    client: reqwest::Client,
}

impl TestHarness {
    fn start(label: &str, token: Option<&str>) -> Self {
        let root = temp_dir(label);
        let allowed = root.join("allowed");
        let home = allowed.join("home");
        let repo = allowed.join("repo");
        let nongit_dir = allowed.join("plain-dir");
        let outside_repo = root.join("outside-repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&nongit_dir).unwrap();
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

        let project = upsert_project(
            &settings,
            &paths,
            Project {
                id: "proj-gitops-1".to_string(),
                name: "repo".to_string(),
                path: repo.to_string_lossy().into_owned(),
                ..Default::default()
            },
            1_700_000_000_000,
        )
        .unwrap();
        let outside_project = upsert_project(
            &settings,
            &paths,
            Project {
                id: "proj-gitops-outside".to_string(),
                name: "outside-repo".to_string(),
                path: outside_repo.to_string_lossy().into_owned(),
                ..Default::default()
            },
            1_700_000_000_000,
        )
        .unwrap();
        let nongit_project = upsert_project(
            &settings,
            &paths,
            Project {
                id: "proj-gitops-nongit".to_string(),
                name: "plain-dir".to_string(),
                path: nongit_dir.to_string_lossy().into_owned(),
                ..Default::default()
            },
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
            project_id: project.id,
            outside_project_id: outside_project.id,
            nongit_project_id: nongit_project.id,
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

#[tokio::test]
async fn project_gitops_endpoints_enforce_auth_allowed_roots_and_error_codes() {
    let harness = TestHarness::start("proj-errors", Some("secret-pin"));

    let unauth = harness
        .client
        .get(harness.url(&format!("/api/projects/{}/git/status", harness.project_id)))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let missing = harness
        .client
        .get(harness.url("/api/projects/proj-does-not-exist/git/status"))
        .bearer_auth("secret-pin")
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(read_json(missing).await["code"], "project_not_found");

    let outside = harness
        .client
        .get(harness.url(&format!(
            "/api/projects/{}/git/status",
            harness.outside_project_id
        )))
        .bearer_auth("secret-pin")
        .send()
        .await
        .unwrap();
    assert_eq!(outside.status(), StatusCode::FORBIDDEN);
    assert_eq!(read_json(outside).await["code"], "outside_allowed_roots");

    let nongit = harness
        .client
        .get(harness.url(&format!(
            "/api/projects/{}/git/status",
            harness.nongit_project_id
        )))
        .bearer_auth("secret-pin")
        .send()
        .await
        .unwrap();
    assert_eq!(nongit.status(), StatusCode::BAD_REQUEST);
    assert_eq!(read_json(nongit).await["code"], "not_git_repo");
}

#[tokio::test]
async fn project_gitops_full_flow_status_commit_amend_fetch_branches_stash_graph_and_diff() {
    let harness = TestHarness::start("proj-flow", None);
    let base = format!("/api/projects/{}/git", harness.project_id);

    // Status
    let status_resp = harness
        .client
        .get(harness.url(&format!("{base}/status")))
        .send()
        .await
        .unwrap();
    assert_eq!(status_resp.status(), StatusCode::OK);
    let status = read_json(status_resp).await;
    assert_eq!(status["branch"], "main");
    assert_eq!(status["isDirty"], false);

    // Stage + commit
    fs::write(harness.repo.join("feature.txt"), "v1\n").unwrap();
    let stage_resp = post_json(
        &harness.client,
        harness.url(&format!("{base}/stage")),
        json!({ "path": "feature.txt" }),
    )
    .await;
    assert_eq!(stage_resp.status(), StatusCode::OK);

    let commit_resp = post_json(
        &harness.client,
        harness.url(&format!("{base}/commit")),
        json!({ "message": "feat: initial feature" }),
    )
    .await;
    assert_eq!(commit_resp.status(), StatusCode::OK);
    let first_sha = read_json(commit_resp).await["commitHash"]
        .as_str()
        .unwrap()
        .to_string();

    // Amend blank message -> 400
    let bad_amend = post_json(
        &harness.client,
        harness.url(&format!("{base}/commit/amend")),
        json!({ "message": "   " }),
    )
    .await;
    assert_eq!(bad_amend.status(), StatusCode::BAD_REQUEST);
    assert_eq!(read_json(bad_amend).await["code"], "empty_commit_message");

    // Amend valid update
    fs::write(harness.repo.join("feature.txt"), "v1\nv2\n").unwrap();
    let stage_resp = post_json(
        &harness.client,
        harness.url(&format!("{base}/stage")),
        json!({ "all": true }),
    )
    .await;
    assert_eq!(stage_resp.status(), StatusCode::OK);

    let amend_resp = post_json(
        &harness.client,
        harness.url(&format!("{base}/commit/amend")),
        json!({ "message": "feat: amended feature" }),
    )
    .await;
    assert_eq!(amend_resp.status(), StatusCode::OK);
    let amend_body = read_json(amend_resp).await;
    assert_eq!(amend_body["previousHeadOid"], first_sha);
    let amended_sha = amend_body["commitHash"].as_str().unwrap().to_string();
    assert_ne!(amended_sha, first_sha);

    // Fetch (no remote configured -> clean no-op)
    let fetch_resp = harness
        .client
        .post(harness.url(&format!("{base}/fetch")))
        .send()
        .await
        .unwrap();
    assert_eq!(fetch_resp.status(), StatusCode::OK);
    assert_eq!(read_json(fetch_resp).await["branch"], "main");

    // Branches: create, rename, validation error, switch, delete
    let created = post_json(
        &harness.client,
        harness.url(&format!("{base}/branches")),
        json!({ "name": "feat/old-name" }),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);

    let bad_rename = post_json(
        &harness.client,
        harness.url(&format!("{base}/branches/rename")),
        json!({ "oldName": "feat/old-name", "newName": "  " }),
    )
    .await;
    assert_eq!(bad_rename.status(), StatusCode::BAD_REQUEST);
    assert_eq!(read_json(bad_rename).await["code"], "missing_branch_name");

    let renamed = post_json(
        &harness.client,
        harness.url(&format!("{base}/branches/rename")),
        json!({ "oldName": "feat/old-name", "newName": "feat/new-name" }),
    )
    .await;
    assert_eq!(renamed.status(), StatusCode::OK);
    assert_eq!(read_json(renamed).await["name"], "feat/new-name");

    let deleted = post_json(
        &harness.client,
        harness.url(&format!("{base}/branches/delete")),
        json!({ "name": "feat/new-name", "force": false }),
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::OK);
    let deleted_body = read_json(deleted).await;
    assert_eq!(deleted_body["ok"], true);
    assert_eq!(deleted_body["deleted"], "feat/new-name");

    // Stash: push, list, drop validation errors, drop valid ref
    fs::write(harness.repo.join("scratch.txt"), "wip\n").unwrap();
    let push_stash = post_json(
        &harness.client,
        harness.url(&format!("{base}/stash/push")),
        json!({ "message": "project wip", "includeUntracked": true }),
    )
    .await;
    assert_eq!(push_stash.status(), StatusCode::OK);
    assert_eq!(read_json(push_stash).await["saved"], true);

    let missing_ref = post_json(
        &harness.client,
        harness.url(&format!("{base}/stash/drop")),
        json!({ "ref": "  " }),
    )
    .await;
    assert_eq!(missing_ref.status(), StatusCode::BAD_REQUEST);
    assert_eq!(read_json(missing_ref).await["code"], "missing_stash_ref");

    let invalid_ref = post_json(
        &harness.client,
        harness.url(&format!("{base}/stash/drop")),
        json!({ "ref": "not-a-stash" }),
    )
    .await;
    assert_eq!(invalid_ref.status(), StatusCode::BAD_REQUEST);
    assert_eq!(read_json(invalid_ref).await["code"], "invalid_ref");

    let dropped = post_json(
        &harness.client,
        harness.url(&format!("{base}/stash/drop")),
        json!({ "ref": "stash@{0}" }),
    )
    .await;
    assert_eq!(dropped.status(), StatusCode::OK);
    assert_eq!(read_json(dropped).await["ok"], true);

    let stashes_after = harness
        .client
        .get(harness.url(&format!("{base}/stash")))
        .send()
        .await
        .unwrap();
    assert_eq!(stashes_after.status(), StatusCode::OK);
    assert_eq!(
        read_json(stashes_after).await["stashes"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // Graph with limit, skip, ref, search
    let graph_resp = harness
        .client
        .get(harness.url(&format!(
            "{base}/graph?limit=1&skip=0&ref=main&search=amended"
        )))
        .send()
        .await
        .unwrap();
    assert_eq!(graph_resp.status(), StatusCode::OK);
    let graph = read_json(graph_resp).await;
    let rows = graph["commits"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["entry"]["sha"], amended_sha);
    assert_eq!(rows[0]["entry"]["subject"], "feat: amended feature");

    // Commit diff
    let diff_resp = harness
        .client
        .get(harness.url(&format!("{base}/commits/{amended_sha}/diff")))
        .send()
        .await
        .unwrap();
    assert_eq!(diff_resp.status(), StatusCode::OK);
    let diff_body = read_json(diff_resp).await;
    assert_eq!(diff_body["sha"], amended_sha);
    assert!(diff_body["diff"].as_str().unwrap().contains("feature.txt"));
    assert!(diff_body["diff"].as_str().unwrap().contains("+v2"));

    let unknown_diff = harness
        .client
        .get(harness.url(&format!("{base}/commits/deadbeefdeadbeef/diff")))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown_diff.status(), StatusCode::BAD_REQUEST);
    assert_eq!(read_json(unknown_diff).await["code"], "invalid_ref");
}

#[tokio::test]
async fn project_git_diff_lists_groups_and_returns_group_scoped_file_diffs() {
    let harness = TestHarness::start("proj-diff", None);
    let base = format!("/api/projects/{}/git", harness.project_id);

    fs::write(harness.repo.join("README.md"), "hello\nunstaged line\n").unwrap();
    fs::write(harness.repo.join("staged.txt"), "staged line\n").unwrap();
    git_in(&harness.repo, &["add", "staged.txt"]);
    fs::write(harness.repo.join("untracked.txt"), "untracked line\n").unwrap();

    let summary_resp = harness
        .client
        .get(harness.url(&format!("{base}/diff")))
        .send()
        .await
        .unwrap();
    assert_eq!(summary_resp.status(), StatusCode::OK);
    let summary = read_json(summary_resp).await;
    assert_eq!(summary["isGitRepo"], true);
    let files = summary["files"].as_array().unwrap();
    assert!(files.iter().any(|f| {
        f["path"] == "staged.txt" && f["group"] == "staged" && f["status"] == "added"
    }));
    assert!(files.iter().any(|f| {
        f["path"] == "README.md" && f["group"] == "unstaged" && f["status"] == "modified"
    }));
    assert!(files.iter().any(|f| {
        f["path"] == "untracked.txt" && f["group"] == "untracked" && f["status"] == "untracked"
    }));

    let staged_resp = harness
        .client
        .get(harness.url(&format!("{base}/diff/file?path=staged.txt&group=staged")))
        .send()
        .await
        .unwrap();
    assert_eq!(staged_resp.status(), StatusCode::OK);
    let staged_diff = read_json(staged_resp).await;
    assert_eq!(staged_diff["status"], "added");
    assert!(
        staged_diff["hunks"]
            .as_array()
            .is_some_and(|h| !h.is_empty())
    );

    let unstaged_resp = harness
        .client
        .get(harness.url(&format!("{base}/diff/file?path=README.md&group=unstaged")))
        .send()
        .await
        .unwrap();
    assert_eq!(unstaged_resp.status(), StatusCode::OK);
    let unstaged_diff = read_json(unstaged_resp).await;
    assert_eq!(unstaged_diff["status"], "modified");
    assert!(
        unstaged_diff["hunks"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|h| h["lines"].as_array().unwrap())
            .any(|line| line["type"] == "add" && line["content"] == "unstaged line")
    );

    let untracked_resp = harness
        .client
        .get(harness.url(&format!(
            "{base}/diff/file?path=untracked.txt&group=untracked"
        )))
        .send()
        .await
        .unwrap();
    assert_eq!(untracked_resp.status(), StatusCode::OK);
    let untracked_diff = read_json(untracked_resp).await;
    assert_eq!(untracked_diff["status"], "untracked");
    assert!(
        untracked_diff["hunks"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|h| h["lines"].as_array().unwrap())
            .any(|line| line["type"] == "add" && line["content"] == "untracked line")
    );

    let missing_path = harness
        .client
        .get(harness.url(&format!("{base}/diff/file")))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_path.status(), StatusCode::BAD_REQUEST);
    assert_eq!(read_json(missing_path).await["code"], "missing_path");

    let nongit_resp = harness
        .client
        .get(harness.url(&format!(
            "/api/projects/{}/git/diff",
            harness.nongit_project_id
        )))
        .send()
        .await
        .unwrap();
    assert_eq!(nongit_resp.status(), StatusCode::OK);
    assert_eq!(read_json(nongit_resp).await["isGitRepo"], false);
}
