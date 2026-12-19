use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use agent_desk_core::AppInfo;
use agent_desk_core::acp::{AcpConfig, AgentRuntime};
use agent_desk_core::auto_approve::{AutoApproveConfig, AutoApproveManager};
use agent_desk_core::extensions::{McpHttpRequest, McpHttpResponse, McpHttpTransport};
use agent_desk_core::keepawake::{KeepAwakeManager, SleepInhibitor};
use agent_desk_core::settings_store::SettingsStore;
use agent_desk_core::workspace::WorkspacePaths;
use agent_desk_server::{
    EmbeddedServerHandle, ServerConfig, start_embedded_server_on_ephemeral_port_for_extensions_test,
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

struct MockMcpHttp;

impl McpHttpTransport for MockMcpHttp {
    fn send(&self, req: McpHttpRequest) -> Result<McpHttpResponse, String> {
        let body = String::from_utf8_lossy(req.body.as_deref().unwrap_or(b""));
        if body.contains("\"initialize\"") {
            return Ok(McpHttpResponse {
                status: 200,
                headers: HashMap::from([
                    ("content-type".to_string(), "application/json".to_string()),
                    ("mcp-session-id".to_string(), "mock-s1".to_string()),
                ]),
                body: br#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","serverInfo":{"name":"test-mcp","version":"1.0"}}}"#.to_vec(),
            });
        }
        if body.contains("notifications/initialized") {
            return Ok(McpHttpResponse {
                status: 202,
                headers: HashMap::new(),
                body: Vec::new(),
            });
        }
        if !req
            .headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("authorization") && v.contains("super-secret-999"))
        {
            return Ok(McpHttpResponse {
                status: 401,
                headers: HashMap::new(),
                body: b"missing preserved auth".to_vec(),
            });
        }
        Ok(McpHttpResponse {
            status: 200,
            headers: HashMap::from([("content-type".to_string(), "application/json".to_string())]),
            body: br#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"lookup","description":"Lookup data","inputSchema":{"type":"object","required":["id"],"properties":{"id":{"type":"string"}}}}]}}"#.to_vec(),
        })
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "agent-desk-ext-api-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn start_test_server(
    label: &str,
    token: Option<&str>,
) -> (PathBuf, EmbeddedServerHandle, reqwest::Client) {
    let root = temp_dir(label);
    let home = root.join("home");
    let ws = root.join("workspace");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&ws).unwrap();

    let paths = WorkspacePaths::from_home(&home);
    let settings = Arc::new(SettingsStore::open(root.join("state.db")).unwrap());
    let (acp, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(&home)));
    let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(NoopInhibitor)));
    let auto_approve = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));
    let config = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: token.map(ToString::to_string),
        allowed_roots: Some(vec![root.clone()]),
        home_dir: Some(home),
        node_name: Some("TestMac".to_string()),
        auto_start_tunnel: false,
        enable_ls_permission_poller: false,
        ls_poll_interval_ms: 1000,
    };
    let handle = start_embedded_server_on_ephemeral_port_for_extensions_test(
        config,
        paths,
        Arc::new(acp),
        AppInfo::default(),
        keep_awake,
        Some(settings),
        auto_approve,
        Arc::new(MockMcpHttp),
    )
    .expect("server should start");
    (root, handle, reqwest::Client::new())
}

async fn send_json(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: String,
    token: &str,
    payload: Value,
) -> (StatusCode, String) {
    let resp = client
        .request(method, url)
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

async fn get_json(client: &reqwest::Client, url: String, token: &str) -> (StatusCode, Value) {
    let resp = client.get(url).bearer_auth(token).send().await.unwrap();
    let status = resp.status();
    let text = resp.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap())
}

#[tokio::test]
async fn extensions_api_full_lifecycle_auth_and_secret_masking() {
    let (root, handle, client) = start_test_server("full", Some("pin-123"));
    let base = format!("http://{}", handle.local_addr());
    let token = "pin-123";

    // 1. Auth required
    let unauth = client
        .get(format!("{base}/api/extensions"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // 2. State includes extensions summary
    let (st, state_json) = get_json(&client, format!("{base}/api/state"), token).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(state_json["extensions"]["mcpCount"], 0);

    // 3. Subagent CRUD + conflict + forceAdopt + delete
    let oc_agents = root.join("home/.config/opencode/agents");
    fs::create_dir_all(&oc_agents).unwrap();
    fs::write(
        oc_agents.join("auditor.md"),
        "---\ndescription: Old\n---\nOld\n",
    )
    .unwrap();

    let (st, sub_text) = send_json(
        &client,
        reqwest::Method::POST,
        format!("{base}/api/extensions/subagents"),
        token,
        json!({
            "handle": "auditor",
            "name": "Security Auditor",
            "description": "Checks security",
            "instructions": "Look for leaks",
            "permissionMode": "read_only",
            "scope": "global",
            "modelBinding": {
                "mode": "pinned",
                "pinnedAgent": "codex",
                "pinnedModel": "gpt-5.3-codex"
            },
            "syncTargets": {"antigravity": true, "opencode": true, "codex": true}
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sub_json: Value = serde_json::from_str(&sub_text).unwrap();
    let sub_id = sub_json["subagent"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        sub_json["subagent"]["syncStatus"]["opencode"]["state"],
        "conflict"
    );

    let (st, sync_text) = send_json(
        &client,
        reqwest::Method::POST,
        format!("{base}/api/extensions/subagents/{sub_id}/sync"),
        token,
        json!({ "forceAdopt": true }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let sync_json: Value = serde_json::from_str(&sync_text).unwrap();
    assert_eq!(
        sync_json["subagent"]["syncStatus"]["opencode"]["state"],
        "synced"
    );

    let del_sub = client
        .delete(format!("{base}/api/extensions/subagents/{sub_id}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(del_sub.status(), StatusCode::OK);
    assert!(!oc_agents.join("auditor.md").exists());

    // 4. Skill create + content + overlay model binding + GET /api/skills + duplicate + forbidden delete + delete
    let (st, skill_text) = send_json(
        &client,
        reqwest::Method::POST,
        format!("{base}/api/extensions/skills"),
        token,
        json!({
            "slug": "audit-flow",
            "description": "Audit checklist",
            "body": "# Steps\n1. Inspect",
            "scope": "global",
            "modelBinding": {
                "mode": "pinned",
                "pinnedAgent": "opencode",
                "pinnedModel": "opencode/sonnet"
            }
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let skill_json: Value = serde_json::from_str(&skill_text).unwrap();
    let skill_path = skill_json["skill"]["path"].as_str().unwrap().to_string();

    let (st, skills_resp) = get_json(&client, format!("{base}/api/skills"), token).await;
    assert_eq!(st, StatusCode::OK);
    let found_skill = skills_resp["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "audit-flow")
        .expect("audit-flow should be returned by /api/skills");
    assert_eq!(
        found_skill["modelBinding"]["pinnedModel"],
        "opencode/sonnet"
    );

    let bad_del = client
        .delete(format!(
            "{base}/api/extensions/skills?path=/etc/../etc/passwd"
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_del.status(), StatusCode::FORBIDDEN);

    let read_resp = client
        .get(format!("{base}/api/extensions/skills/content"))
        .query(&[("path", skill_path.as_str())])
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(read_resp.status(), StatusCode::OK);
    let read_content: Value = serde_json::from_str(&read_resp.text().await.unwrap()).unwrap();
    assert_eq!(read_content["description"], "Audit checklist");

    let (st, dup_text) = send_json(
        &client,
        reqwest::Method::POST,
        format!("{base}/api/extensions/skills/duplicate"),
        token,
        json!({
            "sourcePath": skill_path,
            "targetSlug": "audit-flow-copy",
            "targetScope": "global"
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let dup_json: Value = serde_json::from_str(&dup_text).unwrap();
    let dup_path = dup_json["skill"]["path"].as_str().unwrap().to_string();

    let del_orig = client
        .delete(format!("{base}/api/extensions/skills"))
        .query(&[("path", skill_path.as_str())])
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(del_orig.status(), StatusCode::OK);
    let del_dup = client
        .delete(format!("{base}/api/extensions/skills"))
        .query(&[("path", dup_path.as_str())])
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(del_dup.status(), StatusCode::OK);

    // 5. MCP CRUD + secret masking + preserveExisting + test-draft + dryRun import-json + test probe + delete
    let (st, mcp_text) = send_json(
        &client,
        reqwest::Method::POST,
        format!("{base}/api/extensions/mcp"),
        token,
        json!({
            "name": "docs-http",
            "transport": "http",
            "url": "https://docs.example/mcp",
            "scope": "global",
            "headerEntries": [
                {"key": "Authorization", "value": "Bearer super-secret-999", "isSecret": true, "preserveExisting": false}
            ]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert!(!mcp_text.contains("super-secret-999"));
    let mcp_json: Value = serde_json::from_str(&mcp_text).unwrap();
    let mcp_id = mcp_json["mcpServer"]["id"].as_str().unwrap().to_string();

    let (st, upd_text) = send_json(
        &client,
        reqwest::Method::PUT,
        format!("{base}/api/extensions/mcp/{mcp_id}"),
        token,
        json!({
            "name": "docs-http",
            "description": "Updated docs",
            "transport": "http",
            "url": "https://docs.example/mcp",
            "scope": "global",
            "headerEntries": [
                {"key": "Authorization", "value": "", "isSecret": true, "preserveExisting": true}
            ]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!upd_text.contains("super-secret-999"));

    let (st, draft_text) = send_json(
        &client,
        reqwest::Method::POST,
        format!("{base}/api/extensions/mcp/test-draft"),
        token,
        json!({
            "sourceServerId": mcp_id,
            "name": "docs-http",
            "transport": "http",
            "url": "https://docs.example/mcp",
            "headerEntries": [
                {"key": "Authorization", "value": "", "isSecret": true, "preserveExisting": true}
            ]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let draft_json: Value = serde_json::from_str(&draft_text).unwrap();
    assert_eq!(draft_json["result"]["ok"], true);
    assert_eq!(draft_json["result"]["tools"][0]["name"], "lookup");

    let mcp_test = client
        .post(format!("{base}/api/extensions/mcp/{mcp_id}/test"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(mcp_test.status(), StatusCode::OK);
    let test_json: Value = serde_json::from_str(&mcp_test.text().await.unwrap()).unwrap();
    assert_eq!(test_json["result"]["ok"], true);
    assert_eq!(test_json["result"]["tools"][0]["name"], "lookup");

    let (st, dry_text) = send_json(
        &client,
        reqwest::Method::POST,
        format!("{base}/api/extensions/mcp/import-json"),
        token,
        json!({
            "dryRun": true,
            "raw": "{\"mcpServers\":{\"alpha\":{\"command\":\"npx\",\"args\":[\"-y\",\"alpha\"],\"env\":{\"API_KEY\":\"secret-xyz\"}}}}"
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!dry_text.contains("secret-xyz"));
    let dry_json: Value = serde_json::from_str(&dry_text).unwrap();
    assert_eq!(dry_json["preview"][0]["name"], "alpha");

    let del_mcp = client
        .delete(format!("{base}/api/extensions/mcp/{mcp_id}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(del_mcp.status(), StatusCode::OK);

    // 6. hiddenContext rejects NUL bytes cleanly
    let (st, _) = send_json(
        &client,
        reqwest::Method::POST,
        format!("{base}/api/sessions"),
        token,
        json!({
            "workspacePath": root.join("workspace"),
            "prompt": "hello",
            "hiddenContext": "bad\u{0000}ctx"
        }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    handle.shutdown();
    let _ = fs::remove_dir_all(&root);
}
