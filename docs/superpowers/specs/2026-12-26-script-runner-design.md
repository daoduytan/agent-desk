# Script Runner & Script Library Design

**Date:** 2026-12-26
**Status:** Draft — Pending Approval

## Intent & Why

Agent Desk hiện chỉ có thể chạy tác vụ qua session LLM (`agent_prompt` / `AutomationActionKind::Session`) hoặc lệnh kiểm tra pass/fail gắn cứng vào `WorkflowStepKind::EvaluateResult`. Với các thao tác đơn giản, lặp đi lặp lại (ví dụ: kiểm tra thay đổi chưa commit rồi `git push`, chạy lint/build, dọn nhánh cũ), việc mở chat nhờ model gây lãng phí token và chậm.

Thiết kế này thêm **một lõi chạy script dùng chung (`ScriptRunner`) và thư viện script inline lưu trong `state.db`** để người dùng có thể:
1. Chạy script **thủ công ngay tại dự án** (0 token) và chỉ chuyển log lỗi cho agent khi bấm *"Nhờ agent sửa"*.
2. Gắn script làm **một bước độc lập trong Workflow** (`WorkflowStepKind::RunScript`).
3. Chạy script **tự động trong Automation** (`AutomationActionKind::Script`) mà không mở session LLM.

## Goals, Non-Goals, Anti-Goals

### Goals
- Thực thi shell script (`sh -c`) với **0 token LLM** cho cả trường hợp thành công lẫn thất bại mặc định.
- Một nguồn sự thật duy nhất (`ScriptDefinition`) lưu trong `state.db` (`kv_records`) dùng chung cho chạy tay, Workflow và Automation.
- Hỗ trợ cả **global script** (dùng được ở mọi dự án) và **project-scoped script** (chỉ hiện/gắn với 1 dự án cụ thể).
- Nếu script chạy lỗi (`exit_code != 0` hoặc lỗi spawn/timeout), hiển thị rõ `exit_code`, `stdout`, `stderr` và cung cấp nút **"Nhờ agent sửa"** để chủ động đẩy lệnh + log lỗi vào session chat hiện tại.
- Giữ nguyên hành vi hiện tại của `WorkflowStepKind::EvaluateResult` để không phá vỡ workflow cũ.
- Tôn trọng ranh giới kiến trúc trong `AGENTS.md`: logic thuần ở `agent-desk-core`, UI ở `agent-desk-app`, không thêm crate ngoài nếu chưa cần.

### Non-Goals
- Chưa xây trình soạn thảo code IDE phức tạp (syntax highlighting, debugger, terminal tương tác TTY/stdin).
- Chưa xây cơ chế quét/đồng bộ file script `.sh`/`.py` trên ổ đĩa (vì chạy qua `sh -c`, người dùng vẫn gọi được file sẵn có bằng `./scripts/push.sh`).
- Chưa mở rộng sang giao diện web/PWA từ xa (`web/`) trong đợt đầu; tập trung **Core + Desktop GPUI** (chỉ cập nhật `crates/server` ở mức tương thích enum/bridge để build xanh).
- Chưa hỗ trợ cron/scheduler riêng cho script — dùng lại Automation engine hiện có.

### Anti-Goals
- **Không** chèn output của script thành tin nhắn trong timeline chat mặc định (sẽ làm bẩn context gửi cho LLM ở lượt chat sau và vẫn tốn token).
- **Không** tự động gọi LLM khi script thất bại mà không có thao tác xác nhận của người dùng.
- **Không** bắt người dùng copy-paste cùng một script ở 3 nơi (chạy tay, Workflow, Automation).

## Constraints
- Rust Edition `2024`, workspace dependency boundaries giữ nguyên (`core` không phụ thuộc `gpui`/`axum`).
- Lưu trữ dùng lại `SettingsStore` và bảng `kv_records (bucket, id, payload)` trong `state.db`.
- Mọi lệnh chạy subprocess phải có **timeout** và **giới hạn dung lượng output** (`stdout`/`stderr`) để tránh treo UI hoặc tràn bộ nhớ.
- Dựa trên `run_evaluate_commands` ở `crates/core/src/workflow/engine.rs` nhưng không dùng chung state khóa mutex khi đang chạy subprocess.
- Tất cả enum mới (`WorkflowStepKind::RunScript`, `AutomationActionKind::Script`) phải dùng `serde(rename_all = "snake_case")` và tương thích ngược với dữ liệu JSON cũ trong DB.

## Approaches Considered

### Hướng A — Lõi `ScriptRunner` + Thư viện Script trong `state.db` *(Đã chọn)*
- Tạo module mới `crates/core/src/scripts/` chứa model, store (`kv_records`), và runner (`sh -c` có timeout, env, tách stdout/stderr, cắt đuôi output).
- Gắn cùng lõi đó vào 3 điểm: chạy tay trên GPUI app, `WorkflowStepKind::RunScript`, và `AutomationActionKind::Script`.
- *Trade-off:* Thêm một module nhỏ trong `core` nhưng không nhân đôi script giữa các luồng, dễ bảo trì và mở rộng sang PWA sau này.

### Hướng B — Lệnh inline rời rạc (mở rộng tối thiểu từ `EvaluateResult`)
- Không có thư viện script dùng chung; chỉ thêm field lệnh riêng ở Workflow step, Automation action và quick action.
- *Trade-off:* Code ít hơn ở bước đầu nhưng buộc người dùng copy-paste cùng một script (ví dụ "push code") ở nhiều nơi.

### Hướng C — Slash command `/run` trong khung Chat
- Chạy script ngay trong timeline chat và ghi output như message.
- *Trade-off:* Làm bẩn context LLM cho các lượt chat tiếp theo (đi ngược mục tiêu tiết kiệm token) và không giải quyết tự nhiên cho Automation không có session.

## Design

### 1. Core Module: `crates/core/src/scripts/`
Xuất `pub mod scripts;` trong `crates/core/src/lib.rs`:

- **`models.rs`:**
  - `ScriptScope`: `Global` | `Project { workspace_path: String }` *(hoặc field `project_path: String`, rỗng = Global, nhất quán với convention của `automation/models.rs` — dùng `workspace_path: String` rỗng là global).*
  - `ScriptDefinition`:
    - `id: String`
    - `name: String` (ví dụ: `"Check & Push"`)
    - `description: String`
    - `command: String` (nội dung shell script inline, chạy qua `sh -c`)
    - `workspace_path: String` (rỗng = global, có giá trị = gắn riêng project)
    - `timeout_secs: u64` (mặc định `60`, clamp trong khoảng `1..=3600`)
    - `env: BTreeMap<String, String>` (tuỳ chọn)
    - `created_at: String`, `updated_at: String`
  - `ScriptRunRequest`:
    - `script_id: Option<String>` (nếu chạy từ thư viện)
    - `command_override: Option<String>` (nếu chạy inline trong Workflow/Automation)
    - `cwd: PathBuf`
    - `timeout_secs: u64`
    - `extra_env: BTreeMap<String, String>`
  - `ScriptRunStatus`: `Succeeded` | `Failed` | `TimedOut` | `SpawnError`
  - `ScriptRunResult`:
    - `script_id: String`
    - `command: String`
    - `cwd: String`
    - `status: ScriptRunStatus`
    - `exit_code: Option<i32>`
    - `stdout: String` (đã giới hạn kích thước, giữ phần đuôi `tail_chars`)
    - `stderr: String` (đã giới hạn kích thước, giữ phần đuôi `tail_chars`)
    - `truncated: bool`
    - `duration_ms: u64`
    - `started_at: String`, `finished_at: String`
    - Helper `is_success(&self) -> bool` và `format_agent_handoff_prompt(&self, script_name: &str) -> String` (tạo prompt gọn chứa tên script, `cwd`, `exit_code`, `stdout`/`stderr` khi người dùng bấm *"Nhờ agent sửa"*).
- **`store.rs`:**
  - Lưu trong `kv_records` với bucket `"script_definitions"` (id = `script.id`, payload = JSON).
  - Các hàm CRUD: `list_scripts`, `list_scripts_for_workspace` (trả global + script của workspace), `get_script`, `upsert_script`, `delete_script`.
  - Giới hạn số bản ghi lịch sử chạy gần nhất (nếu lưu lịch sử chạy gần đây trong bucket `"script_runs"`): giữ tối đa N lần chạy gần nhất per-script hoặc per-workspace để DB không phình to. *(Quyết định chi tiết: builder có thể chỉ lưu lịch sử in-memory cho chạy tay ở v1, hoặc ring buffer trong `kv_records` nếu cần xem lại sau restart.)*
- **`runner.rs`:**
  - `run_script(req: &ScriptRunRequest) -> ScriptRunResult` (chạy đồng bộ trên background thread, không giữ mutex toàn cục).
  - Spawn `Command::new("sh").arg("-c").arg(&command).current_dir(&req.cwd)`.
  - Thiết lập env an toàn (kế thừa `shell_env` nếu có + `req.extra_env`).
  - Poll `child.try_wait()` kèm deadline timeout; khi quá hạn thì `child.kill()` + `child.wait()` và trả `ScriptRunStatus::TimedOut`.
  - Đọc `stdout`/`stderr` không gây deadlock (spawn reader threads hoặc pipe bounded buffer), cắt giữ tối đa 32 KiB mỗi luồng và đặt `truncated = true` nếu vượt.

### 2. Tích hợp Workflow (`crates/core/src/workflow/`)
- Thêm variant `RunScript` vào `WorkflowStepKind` (`as_str() -> "run_script"`).
- Bổ sung vào `WorkflowStepSpec`:
  - `script_id: String` (tham chiếu tới `ScriptDefinition` trong thư viện; rỗng nếu dùng inline)
  - `script_command: String` (lệnh inline tuỳ chọn nếu không chọn từ thư viện)
  - `script_timeout_secs: Option<u64>`
- Validation (`normalize` / `validate`): yêu cầu ít nhất một trong `script_id` hoặc `script_command` không rỗng.
- Thực thi trong `crates/core/src/workflow/engine.rs`:
  - Resolve `ScriptDefinition` (nếu có `script_id`) hoặc dùng `script_command`, chạy qua `scripts::run_script(...)` trên background worker (sau khi nhả mutex).
  - Thành công (`exit_code == 0`): đánh dấu step `Succeeded`, lưu `stdout`/`stderr` tóm tắt vào output của step để các step sau tham chiếu được.
  - Thất bại / Timeout / SpawnError: đánh dấu step `Failed` với log `exit_code` + `stderr` rõ ràng (không tự gọi LLM).

### 3. Tích hợp Automation (`crates/core/src/automation/`)
- Thêm variant `Script` vào `AutomationActionKind` (`as_str() -> "script"`).
- Bổ sung vào `AutomationAction`:
  - `script_id: String` (tham chiếu `ScriptDefinition`)
  - `script_command: String` (lệnh inline dự phòng)
  - `script_timeout_secs: Option<u64>`
- Thực thi trong `crates/core/src/automation/engine.rs`:
  - Resolve `cwd` từ `action.workspace_path`, chạy qua `scripts::run_script(...)` không tạo session LLM.
  - Ghi kết quả (`Succeeded` / `Failed` + tóm tắt `stdout`/`stderr` + `exit_code`) vào `AutomationRun` để xem lại trên UI Automation.

### 4. Tương thích `crates/server/`
- Cập nhật các `match` exhaustive trên `WorkflowStepKind` và `AutomationActionKind` trong `crates/server/src/workflow_bridge.rs`, `crates/server/src/feature_routes.rs`, `crates/server/src/runtime.rs` để serialize/display đúng `"run_script"` / `"script"` và không gây lỗi biên dịch.
- Không thêm route HTTP mới cho PWA ở đợt này.

### 5. Giao diện GPUI (`crates/app/`)
- Tách state thuần khỏi `Render` theo quy tắc `AGENTS.md`:
  - `crates/app/src/scripts_state.rs`: quản lý danh sách script, form tạo/sửa/xoá, trạng thái đang chạy, kết quả chạy gần nhất (`ScriptRunResult`), filter theo project hiện tại.
  - `crates/app/src/scripts_view.rs`:
    - Mở được từ thanh điều hướng / quick action / Spotlight của project hiện tại.
    - Hiển thị danh sách script (Global + của project đang chọn) với nút **Chạy**, **Sửa**, **Xoá**, **Tạo mới**.
    - Khu vực kết quả chạy hiển thị badge trạng thái (`PASS` / `FAIL` / `TIMEOUT`), `exit_code`, `duration_ms`, `stdout`, `stderr`.
    - Khi lỗi (`!result.is_success()`): hiện nút **"Nhờ agent sửa"**, gọi `format_agent_handoff_prompt` và điền/gửi vào session chat hiện tại (người dùng chủ động kiểm soát token).
- Cập nhật `workflow_state.rs` / `workflow_view.rs` / `dag_canvas_state.rs`:
  - Cho phép chọn step kind `RunScript` với dropdown chọn script từ thư viện hoặc nhập inline command.
- Cập nhật `automation_state.rs` / `automation_view.rs`:
  - Cho phép chọn action kind `Script` với dropdown chọn script từ thư viện hoặc nhập inline command.

## Testing & Verification Strategy
- **TDD cho `crates/core/src/scripts/`:**
  - Unit test CRUD trong `SettingsStore` tạm (global vs project filter, upsert, delete).
  - Unit test `run_script`: exit 0 (`stdout`), exit != 0 (`stderr`, `exit_code`), timeout giết process treo (`sleep 10` với timeout 1s), output lớn bị cắt `truncated = true`, lỗi spawn command, `format_agent_handoff_prompt`.
- **Unit test Workflow & Automation:**
  - Serde round-trip cho `WorkflowStepKind::RunScript` và `AutomationActionKind::Script`.
  - Tương thích ngược với payload JSON cũ không có field mới.
  - Engine test chạy step `RunScript` thành công/thất bại và Automation `Script` thành công/thất bại mà không gọi runner LLM.
- **Unit test state thuần ở `crates/app/src/scripts_state.rs`:**
  - Lọc theo workspace, trạng thái form, chuyển log lỗi thành handoff prompt.
- **Cổng kiểm tra trước khi hoàn tất:**
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo build --bin agent-desk`

## Decisions Made (Builder Calls)
- **Lưu trữ mặc định là `inline` trong `state.db` (`kv_records`):** giữ sự đồng nhất với Workflow/Automation và không làm bẩn git của repo; file script có sẵn vẫn gọi được bằng `./path/to/script.sh`.
- **Scope:** một field `workspace_path: String` (rỗng = global, có giá trị = project-scoped) cho khớp convention của `AutomationAction`.
- **Timeout mặc định:** `60` giây, clamp `1..=3600`.
- **Output cap:** `32 KiB` mỗi luồng `stdout`/`stderr`, giữ phần đuôi để dễ thấy lỗi cuối cùng.
- **Điểm truy cập UI chi tiết** (tab/drawer hay modal) và việc lưu lịch sử chạy gần nhất in-memory hay ring buffer SQLite để mở cho bước lập kế hoạch / triển khai theo UI hiện có của `crates/app/`.
