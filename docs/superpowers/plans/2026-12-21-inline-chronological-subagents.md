# Inline Chronological SubAgents Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Render runtime Antigravity subagents inline in the chat timeline at the exact turn where the parent session spawned them (with a scrollable bottom fallback for unanchored or off-page active subagents), removing the top pinned `SubagentsCard` across Desktop GPUI (primary + secondary split pane) and Mobile PWA.

**Architecture:** `crates/core` links parent `invoke_subagent` / `swarm(action="add")` tool calls to child UUIDs with `step_index` and `spawn_order`, attaching `spawned_subagents` to `ChatMessage` and `parent_step_index`/`spawn_order` to `SubagentInfo` (with nested depth inheritance and guards for branch-context and multi-agent sessions). Desktop (`crates/app`) and Mobile PWA (`web/`) share the same chronological interleaving algorithm to emit inline `SubagentGroup` rows inside the scrollable message stream, suppress redundant synthetic launch tool rows, and emit a `SubagentsFallback` row at the bottom of the scroll stream only for active off-page or unanchored subagents.

**Tech Stack:** Rust (Edition 2024, `serde`, `rusqlite`, GPUI), TypeScript 5.7, React 19, Vite 6, Node 24 (`node --test`).

**Spec:** [2026-12-21-inline-chronological-subagents-design.md](../specs/2026-12-21-inline-chronological-subagents-design.md)

## Global Constraints

- **0 new external dependencies:** Do not add or upgrade any crate in `Cargo.toml`/`Cargo.lock` or any npm package in `web/package.json`.
- **Dependency boundaries (`AGENTS.md`):** `crates/core` uses only `std`, `rusqlite`, `serde`, `serde_json` (no `gpui`, `axum`, `regex`); `crates/server` forbids `gpui`; pure chat-row state logic lives in `crates/app/src/state.rs` (unit-testable without GPU).
- **Read-only external data:** Never mutate `~/.agent-manager/hub.db`, `~/.gemini/antigravity/conversation_summaries.db`, `~/.gemini/antigravity/brain/`, or `../agent-manager`.
- **Backwards-compatible `camelCase` JSON wire contract:** New fields (`parentStepIndex`, `spawnOrder`, `spawnedSubagents`) use `#[serde(default, skip_serializing_if = ...)]` and null-tolerant deserialization; keep `MAX_IDLE_SUBAGENTS_PER_SESSION = 10` and all existing HTTP route signatures unchanged.
- **Safety & UI hygiene:** No `.unwrap()`/`.expect()` in production code; use `saturating_*` arithmetic; no `window.confirm()`; preserve Vietnamese IME handling; rebuild `web/dist/` after editing `web/`.
- **Verification gates:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` (prepend `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` on macOS if `xcode-select` points to CommandLineTools).

## Review Focus

1. **Case-insensitive UUID deduplication:** Antigravity `transcript.jsonl` may emit uppercase/mixed-case UUIDs while `conversation_summaries.db` stores lowercase (or vice versa) — the subagent must appear **once** inline with live status and never duplicate in `SubagentsFallback`. *(Pinned in Task 4 & Task 6 tests.)*
2. **Mid-flight launch before UUID lands in transcript:** When `invoke_subagent` is written to `transcript.jsonl` before the `GENERIC`/`SYSTEM` step records `conversationId`, `parse_transcript` must NOT emit an empty-ID `SpawnedSubagentRef`, and the step must not be silently swallowed into nothingness. *(Pinned in Task 2 & Task 4 tests.)*
3. **Mixed step with `invoke_subagent` listed BEFORE a regular tool (`read_file`):** Suppressing redundant launch tool rows must NOT hide `read_file`; the non-subagent tool must remain visible with the inline subagent card directly after it. *(Pinned in Task 2 & Task 4 tests.)*
4. **Filtered/missing parent step between two visible messages (gap anchoring):** If a subagent's `parent_step_index` falls strictly between two visible `ChatMessage.step_index` values (e.g., step 12 omitted while 11 and 14 are visible), it must still render inline between 11 and 14 without duplicating into fallback. *(Pinned in Task 4 & Task 6 tests.)*
5. **Active subagent live mutation without message reload (`ListState` height/render sync):** When a subagent transitions `Running` → `WaitingPermission` → `Idle` or toggles `stopping` during a snapshot-only reload (no message list change), GPUI `compute_chat_list_splice` must detect the row change and splice only from that row onward without resetting scroll. *(Pinned in Task 4 tests.)*

---

## File Structure Map

| File | Responsibility |
| :--- | :--- |
| `crates/core/src/models.rs` | Add `SpawnedSubagentRef`; add `ChatMessage.spawned_subagents`, `SubagentInfo.parent_step_index`, `SubagentInfo.spawn_order`. |
| `crates/core/src/branch.rs` | Clear `spawned_subagents` on cloned `is_branch_context` messages in `normalize_branch_snapshot`. |
| `crates/core/src/antigravity.rs` | Extend `SubagentHint` (`step_index`, `spawn_order`); support sharded `swarm(action="add")`; attach `spawned_subagents` to `ChatMessage` and prefer non-subagent `tool_name` in mixed steps. |
| `crates/core/src/workspace.rs` | Populate `parent_step_index` + `spawn_order` in `attach_discovered_subagents` with nested inheritance (`nesting_depth > 1`) and `is_multi_agent` guard (`None`). |
| `crates/app/src/state.rs` | Add `InlineSubagentEntry`, `ChatRow::SubagentGroup`, `ChatRow::SubagentsFallback`, launch-only helpers, and §5.3 timeline interleaving in `build_chat_rows`. |
| `crates/app/src/view.rs` | Extend `chat_row_unchanged` / `compute_chat_list_splice` for live subagent changes; wire snapshot reloads, stop actions, and fallback fold toggles to splice cleanly. |
| `crates/app/src/chat_view.rs` | Remove top pinned `SubagentsCard`; render inline `SubagentGroup` and scrollable `SubagentsFallback` rows; hide redundant tool JSON block on prose+subagent messages; add nested depth badge & split-active highlight. |
| `crates/app/src/desktop_ux_view.rs` | Render inline subagent cards and bottom fallback inside `render_secondary_session_split_pane`. |
| `web/src/types.ts` | Add `SpawnedSubagentRef`, `SubagentInfo.parentStepIndex`/`spawnOrder`, `ChatMessage.spawnedSubagents`. |
| `web/src/lib/chatStream.ts` | Implement §5.3 interleaving (`subagent_group`, `subagents_fallback`, `isSubagentLaunchOnlyMessage`, `shouldHideRedundantSubagentToolBlock`). |
| `web/tests/chatStream.test.mjs` | Node 24 unit tests pinning the full §5.3 matrix for `web/src/lib/chatStream.ts`. |
| `web/src/components/SessionDetail.tsx` & `web/src/styles.css` & `web/dist/` | Remove top `<SubagentsCard>`; render `<InlineSubagentGroup>` and fallback `<SubagentsCard>` inside `.chat-scroll`; hide redundant `🛠 Tool:` block; rebuild `web/dist/`. |

---

### Task 1: Core Data Models & Branch Context Guard

**Files:**
- Modify: `crates/core/src/models.rs:367-565`
- Modify: `crates/core/src/branch.rs:24-45`

**Interfaces:**
- Produces:
  - `agent_desk_core::models::SpawnedSubagentRef { pub id: String, pub name: String, pub role: String }`
  - `ChatMessage::spawned_subagents: Vec<SpawnedSubagentRef>` (JSON: `spawnedSubagents`, omitted when empty)
  - `SubagentInfo::parent_step_index: Option<i64>` (JSON: `parentStepIndex`, omitted when `None`)
  - `SubagentInfo::spawn_order: usize` (JSON: `spawnOrder`, omitted when `0`)
  - `branch::normalize_branch_snapshot` clears `spawned_subagents` on branch-context snapshots.

- [ ] **Step 1: Write failing unit tests in `crates/core/src/models.rs` and `crates/core/src/branch.rs`**

Add to `crates/core/src/models.rs` tests:
```rust
#[test]
fn spawned_subagent_ref_and_step_anchor_fields_serde_roundtrip_and_omit_defaults() {
    let plain_sub = SubagentInfo {
        id: "sub-1".into(),
        ..SubagentInfo::default()
    };
    let plain_sub_json = serde_json::to_value(&plain_sub).unwrap();
    assert!(plain_sub_json.get("parentStepIndex").is_none());
    assert!(plain_sub_json.get("spawnOrder").is_none());

    let anchored_sub = SubagentInfo {
        id: "sub-2".into(),
        parent_step_index: Some(12),
        spawn_order: 2,
        ..SubagentInfo::default()
    };
    let anchored_json = serde_json::to_value(&anchored_sub).unwrap();
    assert_eq!(anchored_json["parentStepIndex"], 12);
    assert_eq!(anchored_json["spawnOrder"], 2);
    let roundtrip_sub: SubagentInfo = serde_json::from_value(anchored_json).unwrap();
    assert_eq!(roundtrip_sub, anchored_sub);

    let null_sub: SubagentInfo =
        serde_json::from_str(r#"{"id":"sub-n","parentStepIndex":null,"spawnOrder":null}"#)
            .unwrap();
    assert_eq!(null_sub.parent_step_index, None);
    assert_eq!(null_sub.spawn_order, 0);

    let plain_msg = ChatMessage::default();
    let plain_msg_json = serde_json::to_value(&plain_msg).unwrap();
    assert!(plain_msg_json.get("spawnedSubagents").is_none());

    let with_refs = ChatMessage {
        id: "m-1".into(),
        spawned_subagents: vec![SpawnedSubagentRef {
            id: "sub-2".into(),
            name: "Researcher".into(),
            role: "research".into(),
        }],
        ..ChatMessage::default()
    };
    let with_refs_json = serde_json::to_value(&with_refs).unwrap();
    assert_eq!(with_refs_json["spawnedSubagents"][0]["id"], "sub-2");
    assert_eq!(with_refs_json["spawnedSubagents"][0]["name"], "Researcher");
    assert_eq!(with_refs_json["spawnedSubagents"][0]["role"], "research");
    let roundtrip_msg: ChatMessage = serde_json::from_value(with_refs_json).unwrap();
    assert_eq!(roundtrip_msg, with_refs);

    let null_msg: ChatMessage =
        serde_json::from_str(r#"{"id":"m-n","spawnedSubagents":null}"#).unwrap();
    assert!(null_msg.spawned_subagents.is_empty());
}
```

Add to `crates/core/src/branch.rs` tests:
```rust
#[test]
fn normalize_branch_snapshot_strips_spawned_subagents() {
    let source = vec![ChatMessage {
        id: "src-1".into(),
        session_id: "src".into(),
        step_index: 5,
        role: "assistant".into(),
        content: "Spawning worker".into(),
        spawned_subagents: vec![crate::models::SpawnedSubagentRef {
            id: "sub-from-src".into(),
            name: "Worker".into(),
            role: "research".into(),
        }],
        ..ChatMessage::default()
    }];
    let normalized = normalize_branch_snapshot("branch-1", &source);
    assert_eq!(normalized.len(), 1);
    assert!(normalized[0].is_branch_context);
    assert_eq!(normalized[0].step_index, -1);
    assert!(normalized[0].spawned_subagents.is_empty());
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-core spawned_subagent_ref_and_step_anchor_fields_serde_roundtrip_and_omit_defaults normalize_branch_snapshot_strips_spawned_subagents`
Expected: FAIL to compile (`SpawnedSubagentRef` / fields not found).

- [ ] **Step 3: Implement model fields and branch strip**

- In `crates/core/src/models.rs`:
  - Define `pub struct SpawnedSubagentRef { pub id: String, pub name: String, pub role: String }` with `#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]` and `#[serde(rename_all = "camelCase", default)]`, null-tolerant deserializers, and `skip_serializing_if = "String::is_empty"` on `role`.
  - Add `parent_step_index: Option<i64>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`) and `spawn_order: usize` (`#[serde(default, skip_serializing_if = "is_zero_usize", deserialize_with = "deserialize_null_default")]`) to `SubagentInfo`.
  - Add `spawned_subagents: Vec<SpawnedSubagentRef>` (`#[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "deserialize_null_default")]`) to `ChatMessage`.
  - Add `spawned_subagents: Vec::new()` / `parent_step_index: None, spawn_order: 0` to any struct literals across workspace that do not use `..Default::default()`.
- In `crates/core/src/branch.rs`: inside `normalize_branch_snapshot`, call `normalized.spawned_subagents.clear();`.

- [ ] **Step 4: Run tests and check workspace compilation**

Run: `cargo test -p agent-desk-core spawned_subagent_ref_and_step_anchor_fields_serde_roundtrip_and_omit_defaults normalize_branch_snapshot_strips_spawned_subagents && cargo check --workspace --all-targets`
Expected: PASS, 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/models.rs crates/core/src/branch.rs
git commit -m "feat(core): add subagent timeline anchor fields and strip on branch snapshots"
```

---

### Task 2: Antigravity Transcript Subagent Linkage & Multi-Tool Priority

**Files:**
- Modify: `crates/core/src/antigravity.rs:78-90,535-625,675-970`

**Interfaces:**
- Consumes: `SpawnedSubagentRef`, `ChatMessage.spawned_subagents` (from Task 1).
- Produces:
  - `pub struct SubagentHint { pub name: String, pub role: String, pub step_index: i64, pub spawn_order: usize }`
  - `pub fn is_subagent_launch_tool_call(tool_name: &str, args: Option<&serde_json::Value>) -> bool`
  - `extract_parent_subagent_hints` populates `step_index` and `spawn_order` (including sharded `swarm(action="add")` with `tasks` array or `n > 1` clamped to `64`).
  - `parse_transcript` populates `ChatMessage.spawned_subagents` (ordered by `(spawn_order ASC, id ASC)`) for matched UUIDs only (never emitting empty IDs) and prefers the first non-subagent tool call in `build_chat_message` when a step mixes subagent launch calls with regular tools.

- [ ] **Step 1: Write failing unit tests in `crates/core/src/antigravity.rs`**

Add tests covering:
1. `extract_parent_subagent_hints_records_step_index_spawn_order_and_sharded_swarm`:
   - Step 1 calls two `invoke_subagent` (`Role: "Codebase Researcher", TypeName: "research"` and `Role: "", TypeName: "browser"`) → UUIDs `11111111-...` (`step_index: 1, spawn_order: 0`) and `22222222-...` (`step_index: 1, spawn_order: 1`).
   - Step 4 calls `swarm(action="add", name="audit", tasks=["a","b"])` → UUIDs `33333333-...` (`name: "audit-1", role: "swarm", step_index: 4, spawn_order: 0`) and `44444444-...` (`name: "audit-2", role: "swarm", step_index: 4, spawn_order: 1`).
   - Step 7 calls `swarm(action="add", name="worker", n=2)` → `worker-1` (`step_index: 7, spawn_order: 0`) and `worker-2` (`step_index: 7, spawn_order: 1`).
2. `parse_transcript_attaches_spawned_subagents_prefers_non_subagent_tool_and_skips_unmatched_midflight`:
   - Step 1: `content: ""`, `tool_calls: [invoke_subagent(Researcher), invoke_subagent(Auditor)]`; Step 2 (`GENERIC`): contains two UUIDs (`AAAA...` mixed-case and `bbbb...`) → `msgs[0].step_index == 1`, `msgs[0].tool_name == "invoke_subagent"`, `msgs[0].spawned_subagents` has 2 refs in order (`aaaa...`, `bbbb...`).
   - Step 3: `content: ""`, `tool_calls: [invoke_subagent(Explorer), read_file(Path="/repo/lib.rs")]`; Step 4 (`GENERIC`): contains UUID `cccc...` → `msgs[1].tool_name == "read_file"`, `msgs[1].content == "read_file: lib.rs"`, `msgs[1].spawned_subagents` has `[cccc...]`.
   - Step 5: `content: ""`, `tool_calls: [invoke_subagent(Midflight)]` with NO subsequent UUID step → `msgs[2].tool_name == "invoke_subagent"`, `msgs[2].spawned_subagents.is_empty()` (Review Focus #2 & #3).

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-core extract_parent_subagent_hints_records_step_index_spawn_order_and_sharded_swarm parse_transcript_attaches_spawned_subagents_prefers_non_subagent_tool_and_skips_unmatched_midflight`
Expected: FAIL (`step_index`/`spawn_order` fields missing, `spawned_subagents` empty).

- [ ] **Step 3: Implement linkage and tool-call priority in `crates/core/src/antigravity.rs`**

- Add `pub fn is_subagent_launch_tool_call(tool_name: &str, args: Option<&Value>) -> bool`: true for `invoke_subagent` (case-insensitive) or `swarm` with `clean_tool_arg_str(args, "action").eq_ignore_ascii_case("add")`.
- Add `step_index: i64` and `spawn_order: usize` to `SubagentHint` (update any existing test assertions in `antigravity.rs` that construct `SubagentHint` literals).
- In `extract_parent_subagent_hints`: track `let mut order = 0usize;` per step; for `swarm(action="add")` expand `tasks` (non-empty JSON array length `k`, clamped to `64`) or `n` (`> 1`, clamped to `64`) into `format!("{name}-{idx}")` (`1..=k`) before falling back to single `name`. Record `step_index: effective_step` and `spawn_order: order` (using `saturating_add(1)`).
- In `build_chat_message`: replace `extract_first_tool_call` with a helper `select_primary_tool_call(raw: Option<&Value>)` that scans `extract_all_tool_calls(raw)` and returns the **first call where `!is_subagent_launch_tool_call(&name, args.as_ref())`**, falling back to the first call if all calls are subagent launches.
- In `parse_transcript_internal`: when `!is_subagent`, call `extract_parent_subagent_hints(transcript_path, session_id)`, group matched `(uid, hint)` entries by `hint.step_index`, sort each step's vec by `(hint.spawn_order, uid)`, and populate `msg.spawned_subagents` (as `SpawnedSubagentRef { id: uid, name: hint.name, role: hint.role }`) on matching `by_step` entries.

- [ ] **Step 4: Run `antigravity` tests to verify they pass**

Run: `cargo test -p agent-desk-core antigravity::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/antigravity.rs
git commit -m "feat(core): link parent transcript steps to spawned subagents with tool priority"
```

---

### Task 3: Workspace Subagent Anchoring, Nested Inheritance & Multi-Agent Guard

**Files:**
- Modify: `crates/core/src/workspace.rs:790-865`

**Interfaces:**
- Consumes: `SubagentHint { name, role, step_index, spawn_order }` (Task 2), `SubagentInfo { parent_step_index, spawn_order }` (Task 1).
- Produces: `attach_discovered_subagents` populates `SubagentInfo.parent_step_index` and `SubagentInfo.spawn_order` for single-agent sessions (inheriting ancestor `parent_step_index` for `nesting_depth > 1` with `spawn_order = ancestor.spawn_order.saturating_add(1000).saturating_add(raw.nesting_depth)`), leaves `parent_step_index: None, spawn_order: 0` on `sess.is_multi_agent == true`, and keeps `apply_live_subagent_overlay` synthetic subagents unanchored (`parent_step_index: None`).

- [ ] **Step 1: Write failing unit tests in `crates/core/src/workspace.rs`**

Add test `attach_discovered_subagents_anchors_steps_inherits_nested_and_guards_multi_agent`:
- Create a temp workspace with `conversation_summaries.db` and parent `transcript.jsonl` where root session `"root-single"` launches `"sub-a"` (step 3, order 0) and `"sub-b"` (step 3, order 1), plus `"sub-nested"` (`parent_conversation_id = "sub-a"`, `nesting_depth = 2`) not directly in root transcript.
- Also create a multi-agent root session `"root-multi"` (`is_multi_agent = true` via `state.db` / `handoff` or `hub.db` multi-agent flag) whose transcript launches `"sub-multi"` at step 5.
- Assert:
  - `"sub-a"` has `parent_step_index == Some(3)`, `spawn_order == 0`.
  - `"sub-b"` has `parent_step_index == Some(3)`, `spawn_order == 1`.
  - `"sub-nested"` has `parent_step_index == Some(3)`, `spawn_order == 1002`.
  - `"sub-multi"` on `"root-multi"` resolves `name` from hints, but has `parent_step_index == None` and `spawn_order == 0`.
- Also verify in an overlay test that `apply_live_subagent_overlay` synthetic permission subagent has `parent_step_index == None` and `spawn_order == 0`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p agent-desk-core attach_discovered_subagents_anchors_steps_inherits_nested_and_guards_multi_agent`
Expected: FAIL (`parent_step_index` is `None`).

- [ ] **Step 3: Implement anchoring, nested inheritance & multi-agent guard in `crates/core/src/workspace.rs`**

In `attach_discovered_subagents`:
- Add a helper `resolve_anchored_subagent_hint<'a>(conv_id: &str, parent_links: &HashMap<String, String>, hints: &'a HashMap<String, SubagentHint>) -> Option<(&'a SubagentHint, bool)>` that looks up `conv_id.to_ascii_lowercase()` in `hints` (`is_inherited = false`), else walks `parent_links` up to `MAX_SUBAGENT_LINEAGE_DEPTH` with a `HashSet<&str>` cycle guard until a parent matches `hints` (`is_inherited = true`).
- When `!sess.is_multi_agent`: set `parent_step_index = Some(hint.step_index)` and `spawn_order = if is_inherited { hint.spawn_order.saturating_add(1000).saturating_add(raw.nesting_depth) } else { hint.spawn_order }`.
- When `sess.is_multi_agent`: keep `parent_step_index = None` and `spawn_order = 0`.
- Keep `sort_and_cap_subagents` and `reconcile_parent_subagent_rollup` unchanged.

- [ ] **Step 4: Run all `agent-desk-core` tests**

Run: `cargo test -p agent-desk-core`
Expected: PASS, 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/workspace.rs
git commit -m "feat(core): anchor subagent step index with nested inheritance and multi-agent guard"
```

---

### Task 4: Desktop Pure State (`ChatRow` Chronological Interleaving & Splice Diffing)

**Files:**
- Modify: `crates/app/src/state.rs:95-115,2880-2975,6710-6750`
- Modify: `crates/app/src/view.rs:610-665,3210-3355,3870-3930,9370-9495`

**Interfaces:**
- Consumes: `ChatMessage.spawned_subagents`, `SubagentInfo.parent_step_index`, `SubagentInfo.spawn_order` (Tasks 1–3).
- Produces:
  - `pub struct InlineSubagentEntry { pub id: String, pub fallback_name: String, pub fallback_role: String }` in `crates/app/src/state.rs`.
  - `ChatRow::SubagentGroup { entries: Vec<InlineSubagentEntry> }` and `ChatRow::SubagentsFallback { subagent_ids: Vec<String> }`.
  - `pub fn is_subagent_launch_only_message(msg: &ChatMessage) -> bool`
  - `pub fn should_hide_redundant_subagent_tool_block(msg: &ChatMessage) -> bool`
  - `ChatListSubagentSyncCtx<'a>` (or slice args `prev_subagents`, `next_subagents`, `prev_stopping`, `next_stopping`, `prev_split_sub_ids`, `next_split_sub_ids`) passed to `compute_chat_list_splice`.
  - `AgentDeskView::splice_subagent_rows_preserving_scroll` used on snapshot-only reloads, stop-subagent start/complete, and fallback fold toggles.

- [ ] **Step 1: Write failing unit tests in `crates/app/src/state.rs` and `crates/app/src/view.rs`**

Add to `crates/app/src/state.rs` tests:
1. `build_chat_rows_interleaves_subagents_chronologically_and_handles_edge_cases`:
   - Pure launch step (`tool_name = "invoke_subagent"`, `content = "Tool: invoke_subagent"`, `spawned_subagents = [sub-a, sub-b]` with uppercase `SUB-A` on message vs lowercase `sub-a` in `session.subagents`) → suppresses synthetic message & does NOT enter `ToolGroup`; emits single `ChatRow::SubagentGroup` with `[sub-a, sub-b]` and does NOT duplicate into `SubagentsFallback` (Review Focus #1).
   - Mixed step (`tool_name = "read_file"`, `content = "read_file: a.rs"`, `spawned_subagents = [sub-mix]`) → emits `ChatRow::ToolGroup` for `read_file`, followed immediately by `ChatRow::SubagentGroup` for `sub-mix` (Review Focus #3).
   - Prose + subagent step (`content = "Launching worker"`, `tool_name = "invoke_subagent"`, `spawned_subagents = [sub-prose]`) → emits `ChatRow::Message` (and `should_hide_redundant_subagent_tool_block(msg) == true`), followed by `ChatRow::SubagentGroup`.
   - Mid-flight step (`tool_name = "invoke_subagent"`, `spawned_subagents = []`) → stays in `ToolGroup` (not silently dropped, Review Focus #2).
   - Gap-anchored subagent (`parent_step_index = Some(12)` when visible messages are steps `11` and `14`) → emits `ChatRow::SubagentGroup` between step `11` and step `14` and does NOT duplicate in fallback (Review Focus #4).
   - Branch-context message (`is_branch_context = true`, `step_index = -1`) → ignored for anchoring and `first_visible_step`.
   - `LoadMore` pagination (`hidden_older > 0`):
     - Finished subagent with `parent_step_index = Some(2)` (`< first_visible_step`) is NOT in `SubagentsFallback`; after `load_more_messages`, it appears inline (even if evicted beyond top-10 `session.subagents`, resolved from `msg.spawned_subagents`).
     - Active (`Running` / `WaitingPermission`) subagent with `parent_step_index = Some(2)` (`< first_visible_step`) OR unanchored (`parent_step_index = None`) appears in `ChatRow::SubagentsFallback` before `ChatRow::StreamingTurn`.
   - Empty visible messages + non-empty `session.subagents` → emits `[ChatRow::SubagentsFallback { ... }]`.
   - `ChatViewMode::Subagent` → emits NO `SubagentGroup` and NO `SubagentsFallback`.

Add to `crates/app/src/view.rs` tests:
2. `compute_chat_list_splice_detects_live_subagent_and_stopping_changes` (Review Focus #5):
   - Given identical `ChatRow` slices containing `ChatRow::SubagentGroup` at index 2 and `ChatRow::Message` at index 0..1:
     - When `subagent.activity` or `subagent.status` or `subagent_stopping_ids` changes for the subagent at index 2 → returns `Some((2..len, len - 2))` (does not splice indices 0..1).
     - When nothing changed → returns `None`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-app build_chat_rows_interleaves_subagents_chronologically_and_handles_edge_cases compute_chat_list_splice_detects_live_subagent_and_stopping_changes`
Expected: FAIL to compile (`InlineSubagentEntry` / `ChatRow::SubagentGroup` not defined).

- [ ] **Step 3: Implement `build_chat_rows` algorithm in `crates/app/src/state.rs` and splice diffing in `crates/app/src/view.rs`**

- In `crates/app/src/state.rs`:
  - Define `InlineSubagentEntry`, add `ChatRow::SubagentGroup { entries }` and `ChatRow::SubagentsFallback { subagent_ids }`.
  - Implement `is_subagent_launch_only_message(msg)` (returns `true` iff `!msg.is_branch_context && !msg.spawned_subagents.is_empty() && is_tool_only_message(msg) && matches_subagent_tool_name(&msg.tool_name)`).
  - Implement `should_hide_redundant_subagent_tool_block(msg)` (returns `true` iff `!msg.is_branch_context && !msg.spawned_subagents.is_empty() && matches_subagent_tool_name(&msg.tool_name)`).
  - Implement §5.3 algorithm verbatim in `build_chat_rows(&self)`:
    - Normalize all subagent IDs with `.trim().to_ascii_lowercase()` for `live_by_id` and `rendered_ids`.
    - Compute `first_visible_step` / `last_visible_step` strictly over `!msg.is_branch_context` messages.
    - Handle gap buckets (`first_visible_step <= s < msg.step_index`), exact step merge (`msg.spawned_subagents` + `anchored_by_step[step]`), tail anchored buckets (`s > last_visible_step`), and fallback filtering (`is_subagent_active || parent_step_index.is_none() || first_visible_step.is_none()`).
    - Also add stub match arms in `crates/app/src/chat_view.rs` temporarily if needed for compilation before Task 5 (or keep compilation green by adding minimal arms in `chat_view.rs` during Task 4 if `cargo test -p agent-desk-app` compiles the whole crate — note: `chat_view.rs` is in the same binary crate `agent-desk-app`, so add temporary placeholder `div().into_any_element()` arms in `chat_view.rs` in Step 3 that Task 5 replaces with full UI!).
- In `crates/app/src/view.rs`:
  - Extend `chat_row_unchanged` and `compute_chat_list_splice` to accept `prev_subagents: &[SubagentInfo]`, `next_subagents: &[SubagentInfo]`, `prev_stopping: &HashSet<String>`, `next_stopping: &HashSet<String>`, `prev_split_subs: &HashSet<String>`, `next_split_subs: &HashSet<String>` (group into a small struct `ChatRowDiffSnap<'a>` to keep the signature clean and clippy-happy).
  - Update the reload sites (`3213..3355` and `3873..3925`) to snapshot `prev_subagents` / `prev_stopping` / `prev_split_subs` and use `compute_chat_list_splice` so snapshot-only polls splice live subagent changes in place without resetting scroll.
  - Update `toggle_idle_subagents_card`, `toggle_finished_subagents_fold`, and `handle_stop_subagent` (on start + completion) to splice any affected `ChatRow::SubagentGroup` / `ChatRow::SubagentsFallback` row index in `self.chat_list`.

- [ ] **Step 4: Run `agent-desk-app` tests**

Run: `cargo test -p agent-desk-app`
Expected: PASS, 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/state.rs crates/app/src/view.rs crates/app/src/chat_view.rs
git commit -m "feat(app): interleave subagents chronologically in ChatRow and splice live updates"
```

---

### Task 5: Desktop GPUI Rendering — Primary Chat & Secondary Split Pane

**Files:**
- Modify: `crates/app/src/chat_view.rs:545-865,1955-2390,3510-3525`
- Modify: `crates/app/src/desktop_ux_view.rs:2180-2265`

**Interfaces:**
- Consumes: `ChatRow::SubagentGroup`, `ChatRow::SubagentsFallback`, `InlineSubagentEntry`, `should_hide_redundant_subagent_tool_block` (Task 4).
- Produces: Full GPUI visual rendering for inline subagents + scrollable bottom fallback in primary chat column and secondary split panes; top pinned `SubagentsCard` completely removed.

- [ ] **Step 1: Write failing state/helper test if any new pure helper is introduced (e.g. secondary split pane inline plan helper)**

Add a pure helper in `crates/app/src/state.rs` (or `crates/app/src/desktop_ux_view.rs` `#[cfg(test)]`) if secondary split pane shares the same row builder (`build_secondary_pane_subagent_slots(visible_msgs, subagents)`) so both primary chat and secondary split pane use one DRY helper without duplicating §5.3 logic!
Add unit test `secondary_pane_subagent_slots_match_primary_interleaving` verifying inline placement + fallback deduplication for a secondary split pane's `visible_msgs` slice.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p agent-desk-app secondary_pane_subagent_slots_match_primary_interleaving`
Expected: FAIL (helper not defined).

- [ ] **Step 3: Implement GPUI rendering in `chat_view.rs` and `desktop_ux_view.rs`**

- In `crates/app/src/chat_view.rs`:
  - **Delete** the pinned top `self.render_subagents_card(sess, p, cx)` block in `render_chat_column` (~lines 855-861).
  - Update `ChatRow::SubagentGroup { entries }` match arm in `list(...)` to wrap `view.render_inline_subagent_group(ix, entries, p, view_entity.clone())` in `px(20.0)` / `pb(px(12.0))` / `max_w(px(860.0))` (aligned with `ToolGroup` and `Message`).
    - When `entries.len() == 1`: render a clean single-card container (`rounded(px(8.0))`, `border_1`, `border_color(p.border_hairline)`, `bg(p.bg_card)`) with one `render_subagent_row` (resolved from live `sess.subagents` by case-insensitive ID, or a synthetic idle `SubagentInfo` built from `InlineSubagentEntry { id, fallback_name, fallback_role }` for older history beyond top-10).
    - When `entries.len() >= 2`: render a compact header (`IconName::GitBranch` or `Cpu` + `"{n} subagents"` + active count pill if any active) above stacked `render_subagent_row` rows.
  - Update `ChatRow::SubagentsFallback { subagent_ids }` match arm in `list(...)` to render `view.render_subagents_fallback_row(sess, subagent_ids, p, view_entity.clone())` aligned to `max_w(px(860.0))` inside the scroll stream (reusing the active/collapsed fold logic of the old `render_subagents_card`, with rounded card styling instead of top full-bleed `border_b_1`).
  - Enhance `render_subagent_row`:
    - Add subtle `L{nesting_depth}` badge when `sub.nesting_depth > 1`.
    - Highlight row subtly (`border_color(p.accent_primary)` or raised tint) when `sub.id` is currently open in the active split layout.
  - In `render_message_item` (~line 3515): guard `render_message_tool` with `&& !should_hide_redundant_subagent_tool_block(msg)`.
- In `crates/app/src/desktop_ux_view.rs`:
  - In `render_secondary_session_split_pane`: use the shared interleaving helper over `visible_msgs` and `sess.subagents` to render inline subagent cards at matching turns (suppressing pure launch-only synthetic messages) and a compact fallback block at the bottom of `msg_list` before the streaming turn card; clicking a subagent row calls `handle_open_subagent_in_split`.

- [ ] **Step 4: Run full Rust verification gates**

Run:
```bash
cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --bin agent-desk
```
*(Use `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if needed on macOS.)*
Expected: PASS, 0 errors, 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/state.rs crates/app/src/chat_view.rs crates/app/src/desktop_ux_view.rs
git commit -m "feat(app): render inline chronological subagents in primary chat and split panes"
```

---

### Task 6: Mobile PWA Inline Subagents & `web/dist/` Rebuild

**Files:**
- Modify: `web/src/types.ts:269-281,414-431`
- Modify: `web/src/lib/chatStream.ts:1-180`
- Create: `web/tests/chatStream.test.mjs`
- Modify: `web/src/components/SessionDetail.tsx:300-470,2340-2470`
- Modify: `web/src/styles.css`
- Rebuild: `web/dist/`

**Interfaces:**
- Consumes: Wire JSON fields `SubagentInfo.parentStepIndex`, `SubagentInfo.spawnOrder`, `ChatMessage.spawnedSubagents` (Tasks 1–3).
- Produces:
  - `SpawnedSubagentRef`, `ResolvedInlineSubagent`, `ChatStreamItem` variants `subagent_group` and `subagents_fallback`.
  - `isSubagentLaunchOnlyMessage(msg)`, `shouldHideRedundantSubagentToolBlock(msg)`, `buildChatStreamItems(messages, { hasBranchOrigin?, hasMoreMessages?, subagents?, isSubagentView? })`.
  - Updated `SessionDetail.tsx` with top `<SubagentsCard>` removed and inline + scrollable bottom fallback rendered inside `.chat-scroll`; rebuilt embedded `web/dist/`.

- [ ] **Step 1: Write failing Node 24 unit tests in `web/tests/chatStream.test.mjs`**

Create `web/tests/chatStream.test.mjs` importing `../src/lib/chatStream.ts` and asserting the full §5.3 matrix:
1. Pure `invoke_subagent` step with uppercase/lowercase UUID match → emits `subagent_group` (no synthetic message, no `ToolGroup`), zero duplication in `subagents_fallback` (Review Focus #1).
2. Mixed `read_file` + `spawnedSubagents` step → emits `tool_group` then `subagent_group` (Review Focus #3).
3. Prose + `invoke_subagent` step → emits `message` (with `shouldHideRedundantSubagentToolBlock(msg) === true`) then `subagent_group`.
4. Mid-flight `invoke_subagent` with empty `spawnedSubagents` → stays in `tool_group` (Review Focus #2).
5. Gap-anchored subagent (`parentStepIndex: 12` between steps `11` and `14`) → emits `subagent_group` between `11` and `14`, no fallback duplicate (Review Focus #4).
6. Branch-context message (`isBranchContext: true`, `stepIndex: -1`) → skipped for anchoring & `firstVisibleStep`.
7. Pagination: finished subagent with `parentStepIndex < firstVisibleStep` excluded from `subagents_fallback`; active subagent with `parentStepIndex < firstVisibleStep` or unanchored (`parentStepIndex === undefined`) included in `subagents_fallback`.
8. Empty `messages` + non-empty `subagents` → emits `[subagents_fallback]`.
9. `isSubagentView: true` → emits neither `subagent_group` nor `subagents_fallback`.

- [ ] **Step 2: Run Node test to verify it fails**

Run: `node --test web/tests/chatStream.test.mjs`
Expected: FAIL (`isSubagentLaunchOnlyMessage` / `subagent_group` not implemented).

- [ ] **Step 3: Implement TypeScript types, `chatStream.ts`, `SessionDetail.tsx`, and `styles.css`**

- In `web/src/types.ts`:
  - Add `export interface SpawnedSubagentRef { id: string; name: string; role?: string; }`.
  - Add `parentStepIndex?: number; spawnOrder?: number;` to `SubagentInfo`.
  - Add `spawnedSubagents?: SpawnedSubagentRef[];` to `ChatMessage`.
- In `web/src/lib/chatStream.ts`:
  - Export `ResolvedInlineSubagent`, `isSubagentLaunchOnlyMessage`, `shouldHideRedundantSubagentToolBlock`, and extend `ChatStreamItem` + `buildChatStreamItems` with the exact §5.3 algorithm.
- In `web/src/components/SessionDetail.tsx`:
  - Remove `<SubagentsCard ... />` from above `.chat-scroll-wrap` (~lines 2348-2361).
  - Add `InlineSubagentGroup` component (single card for 1 item; subtle header `"{n} subagents"` + stacked rows for ≥ 2 items; shows status dot, name, role badge, `L{nestingDepth}` badge when `> 1`, live activity/summary, status label, click to call `onOpenSubagent(session.id, item.id)`, `■ Dừng` button when active).
  - Update `SubagentsCard` to accept an explicit `subagents: readonly SubagentInfo[]` prop (instead of reading `session.subagents` directly) so it renders only the filtered `subagents_fallback` items inside `.chat-scroll`.
  - Pass `subagents: session.subagents` to `buildChatStreamItems`; when `messages.length === 0 && !streamingTurn && (session.subagents?.length ?? 0) > 0`, still render stream items (the fallback card) instead of the empty-chat placeholder.
  - On message bubbles (~line 2436): hide `<CollapsibleBlock label="🛠 Tool: ...">` when `shouldHideRedundantSubagentToolBlock(msg)` is `true`.
- In `web/src/styles.css`:
  - Style `.inline-subagents-group`, `.inline-subagents-head`, `.subagent-depth-badge`, and adjust `.subagents-card` spacing/radius for living inside `.chat-scroll`.

- [ ] **Step 4: Run web tests, typecheck, build `web/dist/`, and run full Rust verification gates**

Run:
```bash
node --test web/tests/chatStream.test.mjs && npm --prefix web run typecheck && npm --prefix web run build
```
Then run full Rust gates:
```bash
cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --bin agent-desk
```
Expected: ALL PASS, 0 errors, 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add web/src/types.ts web/src/lib/chatStream.ts web/tests/chatStream.test.mjs web/src/components/SessionDetail.tsx web/src/styles.css web/dist/
git commit -m "feat(web): render inline chronological subagents in PWA chat stream"
```
