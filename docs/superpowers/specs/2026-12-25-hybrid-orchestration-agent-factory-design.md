# Thiết kế Hybrid Orchestration (Agent Factory) gắn với Feature & WorkflowEngine

- **Ngày:** 2026-12-25
- **Repo đích:** `agent-desk-with-rust`
- **Phương án đã chọn:** **Phương án A** — Nâng cấp thẳng `WorkflowEngine` thành bộ máy thực thi DAG + Git Worktree + Supervisor Mức 2 (tách thành các module con gọn, tương thích ngược hoàn toàn).
- **Quy mô:** Dự án lớn (triển khai theo **3 chặng** nối tiếp):
  - **Chặng 1:** Lõi DAG (`depends_on`, `layout`, `fallback_agents`, `execution_policy`), `crates/core/src/workflow/dag.rs`, `crates/core/src/worktree.rs`, chạy song song có `max_concurrency`, gom về 1 Feature Branch và bước `Evaluate Result`.
  - **Chặng 2:** AI Orchestrator (sinh DAG từ yêu cầu Feature hoặc áp từ `WorkflowTemplate`), `supervisor.rs` thực thi tự chủ **Mức 2 (Bounded Autonomy)**, API/WS/Push ở `crates/server`, và giao diện duyệt/theo dõi dạng **Wave/List** trên Desktop GPUI + Mobile PWA.
  - **Chặng 3:** **Node Graph Canvas kéo thả** trên Desktop GPUI (`crates/app`) dùng chung dữ liệu DAG và `layout` từ Chặng 1–2.

---

## 1. Mục tiêu & Lý do (Intent & Why)

Hiện tại `agent-desk` đã có:
- **Đa coding agent:** hỗ trợ 6 agent (Antigravity, Cline, Cursor, Devin, OpenCode, Codex) qua `AgentRuntime`.
- **`WorkflowEngine`** (`crates/core/src/workflow/`): chuỗi bước tuần tự đa agent, pause/resume/retry, checkpoint card, auto-approve động theo run, Web Push, reconcile sau khi khởi động lại.
- **Luồng `Feature → Tasks`** (`crates/core/src/feature/`): brainstorm, AI planner đọc codebase sinh danh sách task, người dùng confirm, rồi chạy tuần tự (`WIP=1`).
- **Hạ tầng phụ trợ:** `WorkflowTemplate` (setup/tái sử dụng workflow), `gitdiff`, `gitforge` (tạo PR/MR), `handoff.rs`.

Tuy nhiên, `FeatureTask` hiện chỉ xếp thứ tự phẳng (`order: usize`) và chạy chung trên **1 thư mục workspace**. Vì vậy một Feature có nhiều phần việc độc lập (ví dụ backend API, frontend UI, viết test) vẫn phải chạy lần lượt từng task rất chậm, và chưa có cơ chế điều phối viên AI (Orchestrator) tự xử lý sự cố kỹ thuật phát sinh trong phạm vi an toàn.

Thiết kế này nâng cấp luồng `Feature` + `WorkflowEngine` thành **Hybrid Orchestration**:
1. Người dùng mô tả mục tiêu (trong **Feature**).
2. **AI Orchestrator** phân tích codebase và đề xuất một **Workflow DAG** (các task có quan hệ phụ thuộc `depends_on`, phân bổ cho các agent phù hợp, có thể dùng một `WorkflowTemplate` làm khung).
3. Người dùng xem, chỉnh sửa (task, phụ thuộc, agent, fallback, chính sách Mức 2) và **phê duyệt**.
4. **`WorkflowEngine`** thực thi các nhánh độc lập **song song** trên các **git worktree cô lập**.
5. **AI Orchestrator (Supervisor)** xử lý tình huống phát sinh ở **Mức 2 (Bounded Autonomy)**.
6. Gom tất cả nhánh vào **1 Feature Branch duy nhất**, chạy **`Evaluate Result`** (build/test/lint + AI review diff tổng hợp), rồi bàn giao **1 Diff tổng hợp** + báo cáo nghiệm thu (kèm nút tùy chọn mở PR qua `gitforge` hoặc merge vào nhánh chính).

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **Tương thích ngược 100%:** Mọi `WorkflowTemplate`, `WorkflowRun` và `Feature` cũ không có `depends_on` vẫn chạy tuần tự y hệt hiện tại.
- **Tái sử dụng bộ máy duy nhất (`WorkflowEngine`):** Không tạo engine song song; giữ trọn cơ chế khóa phiên, pause/resume/retry, checkpoint, auto-approve động, Web Push, `WorkflowTaskHook` và reconcile sau restart.
- **Cô lập file an toàn khi chạy song song:** Mỗi nhánh song song chạy trong một git worktree riêng dưới `.worktrees/` (đã nằm trong danh sách ignore của `workspace_files.rs`), tránh đè file và xung đột git index.
- **Tự chủ Mức 2 (Bounded Autonomy) rõ ràng, kiểm soát được:** Mọi hành động tự sửa/retry/chuyển agent dự phòng/resolve conflict nhỏ đều bị chặn trần (retry count, timeout, scope) và ghi log minh bạch; vượt ngưỡng bắt buộc dừng chờ người dùng.
- **Dùng chung 1 mô hình dữ liệu DAG** cho cả `Feature`, `WorkflowTemplate`, Wave/List UI (Desktop + Mobile PWA), và Node Graph Canvas kéo thả (Chặng 3).
- **Giữ sạch ranh giới kiến trúc Cargo workspace:** `core` không phụ thuộc `gpui`/`axum`; `server` không phụ thuộc `gpui`.

### Non-Goals
- Không triển khai Node Graph Canvas kéo thả trong Chặng 1–2 (dành riêng cho Chặng 3, nhưng model `layout` đã có sẵn từ Chặng 1).
- Không triển khai kéo thả node trên Mobile PWA (`web/`); PWA dùng Wave/List view.
- Không tự động force-push hoặc merge thẳng vào nhánh chính (`main`/base branch) mà không có thao tác người dùng.
- Không xây hệ thống phân tán đa máy; toàn bộ agent và git worktree chạy cục bộ trên máy macOS.

### Anti-Goals (những thứ khiến thiết kế thất bại dù chạy được)
- **Corrupt workspace chính:** Hai agent song song ghi đè file của nhau hoặc làm bẩn working tree của nhánh người dùng đang đứng.
- **Silent scope creep:** Supervisor ở Mức 2 tự ý đổi kiến trúc, thêm/bỏ task nghiệp vụ, hoặc sửa vượt phạm vi Feature mà không hỏi.
- **Vòng lặp vô hạn / đốt quota:** Retry hoặc self-heal không có trần cứng khiến nhiều agent chạy lặp mãi.
- **Phình to `workflow/engine.rs`:** Nhồi toàn bộ DAG scheduler, worktree git command và supervisor logic trực tiếp vào `engine.rs` (~373KB hiện tại) thay vì tách module con rõ trách nhiệm.

---

## 3. Constraints

- **Nền tảng:** Rust Edition `2024`, Cargo Workspace `resolver = "2"`, GPUI trên macOS, React PWA ở `web/`.
- **Dependency:** Ưu tiên **0 dependency ngoài mới** (dùng `git` CLI qua `std::process::Command` cho worktree/merge tương tự `gitdiff`/`gitforge`, dùng `serde` sẵn có cho JSON).
- **Storage:** `~/.agent-manager/hub.db` luôn chỉ đọc; dữ liệu mới lưu trong `~/.agent-desk/state.db` qua `SettingsStore` và store hiện có của `workflow/` + `feature/`.
- **Định dạng dây (wire format):** JSON `camelCase`, field mới đều có `#[serde(default, skip_serializing_if = ...)]` để đọc/ghi tương thích dữ liệu cũ.
- **An toàn test:** Mock server/process trong unit test có timeout rõ ràng; không đụng repo thật ngoài `tempdir`.

---

## 4. Các phương án đã cân nhắc (Approaches)

| Phương án | Mô tả | Ưu / Nhược | Kết quả |
|---|---|---|---|
| **A — Nâng cấp `WorkflowEngine`** | Tách `dag.rs`, `worktree.rs`, `supervisor.rs` nối vào `WorkflowEngine` hiện có. Mở rộng model tương thích ngược. | Tái sử dụng trọn bộ pause/resume/retry, checkpoint, auto-approve, Web Push, reconcile, API/WS. Cần cẩn thận khi sửa scheduler trong `engine.rs`. | **Đã chọn** |
| **B — `FactoryEngine` mới song song** | Viết engine DAG/worktree hoàn toàn mới trong `crates/core/src/factory/`. | Dễ viết lúc đầu nhưng nhân đôi toàn bộ logic vòng đời, auto-approve, checkpoint, reconcile và chia đôi khái niệm Workflow. | Loại |
| **C — Lead Agent tự gọi subagent** | Không làm DAG/worktree trong Rust; chỉ prompt 1 agent gọi subagent. | Nhanh nhưng không review/edit DAG trước khi chạy, không phối hợp chéo 6 agent khác nhau, không cô lập file, không hỗ trợ Node Graph Canvas. | Loại |

---

## 5. Thiết kế chi tiết theo từng phần

### 5.1. Mở rộng Data Models (tương thích ngược)

Tất cả field mới đều optional / default rỗng để không phá dữ liệu cũ:

- **Vị trí node cho Canvas Chặng 3:**
  ```rust
  pub struct WorkflowNodeLayout {
      pub x: i32,
      pub y: i32,
  }
  ```
- **Chính sách tự chủ & thực thi (`ExecutionPolicy`):** dùng trên `WorkflowTemplate`, `WorkflowRun`, và `Feature`:
  - `autonomy_level`: `Conservative | Bounded | High` (mặc định **`Bounded` — Mức 2**).
  - `failure_policy`: `ContinueIndependent | FailFast` (mặc định **`ContinueIndependent`** — xem mục 5.2).
  - `max_concurrency: usize` (mặc định `3`, clamp `1..=6` để không quá tải máy cục bộ).
  - `max_retries_per_step: usize` (mặc định `2`).
  - `max_fix_steps: usize` (mặc định `2` — số bước sửa lỗi cục bộ tối đa Supervisor được phép tự chèn trong 1 run).
  - `fallback_agents: Vec<AgentType>` (danh sách agent dự phòng toàn cục nếu bước không khai báo riêng).
  - `allow_auto_resolve_minor_conflicts: bool` (mặc định `true` ở Mức 2).
  - `evaluate_commands: Vec<String>` (ví dụ `cargo test`, `cargo clippy`, `npm test` — rỗng thì bỏ qua chạy lệnh shell).
  - `enable_ai_review: bool` (mặc định `true` — AI review diff tổng hợp trên `feature_branch` sau khi các lệnh kiểm tra chạy xong).
  - *(Độc lập với `auto_approve: bool` hiện có: `autonomy_level` điều khiển quyền điều phối ở Supervisor, còn `auto_approve` vẫn điều khiển quyền duyệt tool call của agent.)*
- **Mở rộng `WorkflowStepKind`:**
  - Giữ nguyên: `AgentPrompt`, `Checkpoint`, `UpdateTaskStatus`.
  - Thêm mới: `EvaluateResult` (gom diff + chạy `evaluate_commands` + tuỳ chọn AI review tổng hợp).
- **Mở rộng `WorkflowStepSpec`:**
  - `depends_on: Vec<String>` — danh sách `step.id` phải hoàn thành trước khi step này đủ điều kiện chạy. Nếu **mọi** step trong run đều có `depends_on` rỗng → chế độ **Legacy Sequential** (chạy theo thứ tự mảng `steps` như cũ).
  - `fallback_agents: Vec<AgentType>` — agent dự phòng riêng cho step này.
  - `worktree_isolated: bool` — mặc định tự bật cho các step thuộc nhánh song song; có thể tắt nếu step chỉ đọc/đánh giá.
  - `layout: Option<WorkflowNodeLayout>` — lưu tọa độ node cho Chặng 3.
  - `injected_by_supervisor: bool` — đánh dấu các bước sửa lỗi cục bộ do Supervisor chèn vào ở runtime.
- **Mở rộng `FeatureTask`:**
  - `depends_on: Vec<String>` — danh sách `task.id` phụ thuộc.
  - `fallback_agents: Vec<AgentType>` — agent dự phòng riêng.
  - `layout: Option<WorkflowNodeLayout>` — tọa độ cho Canvas.
  - `worktree_branch: String` — tên branch tạm của task (rỗng khi chưa chạy hoặc đã dọn sau khi merge).
- **Mở rộng `Feature`:**
  - `template_id: String` — id `WorkflowTemplate` được chọn làm khung (tuỳ chọn; rỗng nếu AI tự sinh từ đầu).
  - `feature_branch: String` — nhánh tích hợp duy nhất của Feature (vd `feat/<slug>`).
  - `execution_policy: ExecutionPolicy` — mặc định `Bounded` (Mức 2).
  - `evaluation_report: String` — tóm tắt kết quả `Evaluate Result` (lệnh đã chạy, pass/fail, AI review note).
- **Mở rộng `WorkflowTemplate`:**
  - `execution_policy: ExecutionPolicy` — để template lưu sẵn cấu hình song song & Mức 2.
  - Hỗ trợ thao tác **"Lưu Workflow của Feature thành `WorkflowTemplate`"** (strip `task_id` / `session_id` runtime, giữ `depends_on`, `agent_type`, `fallback_agents`, `layout`, `execution_policy`).

### 5.2. `crates/core/src/workflow/dag.rs` — Kiểm tra & Lập lịch DAG

- **Validate trước khi lưu / chạy:**
  - Kiểm tra mọi id trong `depends_on` tồn tại và không tự trỏ chính nó.
  - Phát hiện chu trình (cycle detection bằng Kahn's algorithm) và trả lỗi rõ ràng kèm danh sách node tạo cycle.
- **Tính Wave (layers):** nhóm các node không phụ thuộc lẫn nhau vào cùng `wave` để hiển thị trực quan trên Wave/List UI và dùng cho auto-layout trên Canvas Chặng 3.
- **Tính tập `ready_steps`:** trả về các step `Pending` có mọi `depends_on` đã `Completed` **và đã merge xong vào `feature_branch`** (bỏ qua giới hạn wave cứng để nhánh nào xong sớm thì mở khoá bước sau ngay — **true DAG execution**, không chờ vô ích).
- **Xử lý lỗi & Checkpoint khi chạy song song** *(quyết định mặc định)*:
  - Mặc định **`ContinueIndependent`**: khi 1 nhánh fail hẳn (sau khi Supervisor hết retry/fallback/fix budget), các nhánh độc lập đang chạy vẫn chạy xong và merge sạch; các step phụ thuộc bắc cầu của nhánh lỗi chuyển `Skipped`/`Blocked` và giữ lý do; khi không còn nhánh nào chạy được nữa, `WorkflowRun` chuyển `Paused` chờ người dùng xử lý. Nếu người dùng chọn `FailFast`, gửi huỷ các nhánh đang chạy ngay khi có 1 nhánh fail hẳn.
  - Trong chế độ `FeatureAdvanceMode::Confirm`, khi 1 task chạy xong và chờ `Checkpoint`, **chỉ merge nhánh tạm vào `feature_branch` sau khi người dùng duyệt Checkpoint** (diff xem trực tiếp trên branch tạm của task để code chưa duyệt không làm bẩn base của các nhánh khác).
  - `EvaluateResult` chỉ chạy khi mọi nhánh bắt buộc trước đó đã `Completed` và merge sạch vào `feature_branch`.
- **Chế độ tương thích ngược:** nếu toàn bộ run không có `depends_on` nào, `dag.rs` coi step `i` phụ thuộc ngầm `i-1`, đảm bảo hành vi tuần tự cũ giữ nguyên 100%.

### 5.3. `crates/core/src/worktree.rs` — Quản lý Git Worktree & Merge về Feature Branch

- **Vị trí worktree:** `<workspace_path>/.worktrees/ad-<run_id>-<step_id>` (chặn mọi path traversal ngoài `.worktrees/`).
- **Session isolation** *(quyết định mặc định)*:
  - Mọi step có `worktree_isolated: true` luôn ép `WorkflowSessionMode::New` bên trong thư mục worktree đó (không tái sử dụng session đang gắn với workspace chính); khi retry cùng task, chạy trên chính worktree đó để không mất bối cảnh file.
  - `{{prev_output}}` ở DAG step có nhiều `depends_on` sẽ ghép output của toàn bộ các parent trực tiếp theo tiêu đề từng parent.
- **Nhánh tích hợp & trạng thái workspace chính** *(quyết định mặc định)*:
  - Ghi lại `base_branch` lúc bắt đầu run và tạo (hoặc tái sử dụng nếu resume) nhánh `feat/<slug>-<short_id>` từ `HEAD` hiện tại.
  - Nếu workspace chính đang có uncommitted changes lúc bắt đầu: hiện cảnh báo rõ ràng rằng `feature_branch` rẽ từ `HEAD` (không tự stash để tránh đụng code đang dở của người dùng).
  - Không checkout đổi branch trên working tree chính của người dùng.
- **Vòng đời mỗi nhánh song song:**
  1. `prepare_branch_worktree`: tạo nhánh tạm `ad/<feature_or_run>/<step_id>` từ `feature_branch` hiện tại và `git worktree add`.
  2. Agent thực thi **ngay trong thư mục worktree** đó (không đụng workspace chính).
  3. Khi step hoàn thành, commit thay đổi trên nhánh tạm (nếu agent chưa commit).
  4. *(Nếu ở chế độ `Confirm`, chờ người dùng duyệt Checkpoint trước bước merge.)*
  5. **Merge tuần tự dưới 1 mutex (`merge_lock`):** merge nhánh tạm vào `feature_branch` (thực hiện qua một worktree tích hợp riêng `.worktrees/ad-<run_id>-integration` để không làm bẩn workspace chính).
     - Nếu **không conflict:** fast-forward / merge commit sạch → dọn worktree tạm và nhánh tạm → mở khoá các step `depends_on` phía sau.
     - Nếu **conflict:** giữ nguyên trạng thái conflict để **Supervisor (Mức 2)** xử lý (xem mục 5.4).
- **Khi toàn bộ nhánh đã gom xong:** chạy `EvaluateResult` ngay trên integration worktree của `feature_branch`, ghi `evaluation_report`. Workspace chính của người dùng vẫn sạch nguyên; người dùng mở Diff tổng hợp, xem báo cáo, rồi tự bấm **Merge về nhánh chính** (yêu cầu workspace chính sạch, abort nếu conflict, dọn `.worktrees/ad-*` và `feature_branch` sau khi merge thành công) hoặc **Tạo PR qua `gitforge`**.
- **An toàn `EvaluateResult`** *(quyết định mặc định)*: không bao giờ tự chạy lệnh shell do AI tự bịa mà chưa được người dùng duyệt; nếu `evaluate_commands` rỗng thì bỏ qua bước chạy shell và chỉ chạy AI review nếu `enable_ai_review` bật.
- **Reconcile / dọn dẹp:** khi app khởi động lại hoặc huỷ run, dọn các worktree mồ côi an toàn (chỉ dọn worktree do `agent-desk` tạo có tiền tố `ad-`).

### 5.4. `crates/core/src/workflow/supervisor.rs` — Tự chủ Mức 2 (Bounded Autonomy)

Mọi quyết định của Supervisor được ghi vào nhật ký sự kiện (`supervisor_events`) của run để người dùng luôn kiểm tra lại được.

**Phân biệt nhanh 3 mức trong `ExecutionPolicy`** *(quyết định mặc định)*:
- **`Conservative` (Mức 1):** chỉ tự retry lỗi tạm thời tối đa `max_retries_per_step`; cấm tự đổi agent, cấm chèn fix step, cấm tự resolve merge conflict.
- **`Bounded` (Mức 2 — mặc định):** theo bảng chi tiết bên dưới.
- **`High` (Mức 3):** giống Mức 2 nhưng tăng trần retry/fix gấp đôi, cho phép tự resolve conflict rộng hơn (không bao gồm binary/xoá file) và có thể mở rộng thêm khả năng tái lập kế hoạch ở các đợt sau.

**Ngưỡng "conflict nhỏ" ở Mức 2** *(quyết định mặc định)*: tối đa **3 file văn bản** (không có file binary, không có `delete/modify`), do `default_agent` (hoặc agent của nhánh gặp conflict nếu không đặt `default_agent`) xử lý trên integration worktree, và bắt buộc xác nhận xanh bằng `evaluate_commands` (nếu có).

| Tình huống phát sinh | Hành động tự động ở Mức 2 | Khi nào BẮT BUỘC dừng hỏi người dùng |
|---|---|---|
| Lỗi tạm thời (timeout, CLI crash, lỗi mạng) | Retry lại step đó tối đa `max_retries_per_step`. | Vượt `max_retries_per_step`. |
| Agent hết quota hoặc lỗi lặp lại liên tục | Chuyển sang agent kế tiếp trong `step.fallback_agents` (rồi `policy.fallback_agents`), giữ ngữ cảnh lỗi trước đó. | Đã thử hết agent dự phòng mà vẫn lỗi. |
| Test/build fail trong 1 step hoặc ở `EvaluateResult` | Nếu `fix_steps_used < max_fix_steps`, tự chèn 1 step sửa lỗi cục bộ (`injected_by_supervisor: true`) kèm log lỗi rồi chạy lại bước kiểm tra. | Hết ngân sách `max_fix_steps`, hoặc lỗi lan sang yêu cầu đổi kiến trúc/scope. |
| Merge conflict khi gom nhánh về `feature_branch` | Nếu `allow_auto_resolve_minor_conflicts` bật và conflict nhỏ (`<= 3` file văn bản, không binary/delete-modify), giao 1 step AI resolve trên integration worktree rồi chạy `evaluate_commands` để xác nhận xanh. | Conflict lớn/nhiều file, liên quan binary/xoá file, hoặc test vẫn fail sau khi resolve. |
| Yêu cầu thay đổi nghiệp vụ / thêm bỏ task / sửa file ngoài phạm vi | Không tự thực hiện. | **Luôn dừng** (`WaitingUser` / `Paused`) và tạo checkpoint/notification hỏi người dùng. |

### 5.5. Tích hợp với `Feature` & `WorkflowEngine`

- **Mức chỉnh sửa DAG & lưu Template** *(quyết định mặc định)*:
  - Trong **Feature UI**, người dùng chỉnh DAG ở **mức task** (`FeatureTask.depends_on`), rồi `feature/compiler.rs` tự biên dịch sang các step (`UpdateTaskStatus`, `AgentPrompt`, `Checkpoint`) khi chạy.
  - Trong **Workflows UI** độc lập, người dùng chỉnh DAG ở **mức step** (`WorkflowStepSpec.depends_on`).
  - Khi lưu Workflow của Feature thành `WorkflowTemplate`, hệ thống **lược bỏ** các step bọc tự sinh (`UpdateTaskStatus`, `Checkpoint`) và runtime id (`task_id`, `session_id`), chỉ giữ các node logic kèm `depends_on`, `fallback_agents`, `layout` và `execution_policy`.

- **AI Orchestrator Planner (`feature/planner.rs`):**
  - Mở rộng schema output của planner để sinh thêm `depends_on` (tham chiếu giữa các task trong cùng Feature) và gợi ý `agent_type` phù hợp cho từng task (có thể dựa trên các agent đang bật trong Settings).
  - Nếu người dùng chọn `template_id`, planner dùng cấu trúc DAG của `WorkflowTemplate` đó làm khung để điền chi tiết task.
- **Compiler (`feature/compiler.rs`):**
  - Biên dịch `Feature` đã confirm thành `WorkflowRun` dạng DAG (gắn `depends_on`, `fallback_agents`, `execution_policy`, và tự nối bước cuối `WorkflowStepKind::EvaluateResult` phụ thuộc vào mọi leaf task).
- **Scheduler (`workflow/engine.rs`):**
  - Khi `run` là DAG, thay vì vòng lặp chạy 1 index `current_step`, dùng scheduler loop lấy `ready_steps` từ `dag.rs`, spawn tối đa `max_concurrency` nhánh đồng thời trên worktree riêng.
  - **Không giữ mutex `WorkflowEngine::mu`** khi gọi agent runner, lệnh `git`, hoặc `WorkflowTaskHook`.
  - Khi 1 nhánh fail, các nhánh khác không phụ thuộc vẫn chạy tiếp (hoặc theo cấu hình cancel); khi không còn nhánh nào chạy được, Supervisor quyết định retry/fallback/fix hay dừng `Paused` chờ người dùng.
- **Báo cáo tiến độ:** `WorkflowTaskHook` cập nhật trạng thái từng `FeatureTask` song song (`Doing`, `Review`, `Done`, `Failed`) theo thời gian thực qua WebSocket hiện có.

### 5.6. Giao diện người dùng (3 chặng)

- **Chặng 2 — Wave/List View (Desktop GPUI + Mobile PWA):**
  - Hiển thị các task theo **Wave** (nhóm các task có thể chạy song song) với badge agent, phụ thuộc `depends_on`, trạng thái live và nhánh đang chạy song song.
  - Màn Review/Approve trước khi chạy: cho sửa nhanh `depends_on`, đổi `agent_type` / `fallback_agents`, chọn `ExecutionPolicy` (Mức 1/2/3, `max_concurrency`, `evaluate_commands`), hoặc áp từ / lưu thành `WorkflowTemplate`.
  - Banner/Strip hiển thị hành động gần nhất của Supervisor Mức 2 (ví dụ: *"Đã chuyển Task B sang Codex do Antigravity hết quota"*).
  - Khung kết quả `Evaluate Result` kèm nút **Xem Diff tổng hợp**, **Tạo PR (`gitforge`)**, **Merge về nhánh chính**.
- **Chặng 3 — Node Graph Canvas kéo thả (Desktop GPUI):**
  - Dựng canvas nhẹ trong `crates/app` (`absolute` node cards + dây nối Bezier/orthogonal).
  - Auto-layout tự động từ wave của `dag.rs` khi `layout` rỗng.
  - Kéo thả node (lưu vào `layout`), kéo dây nối để thêm/xoá `depends_on` (có check cycle realtime), pan/zoom cơ bản.
  - Click node mở inspector panel bên phải để sửa agent/model/prompt/fallback.
  - Toggle mượt giữa **Graph View** và **Wave/List View** trên cùng 1 dữ liệu DAG.

---

## 6. Kiểm thử & Rủi ro cần kiểm soát

- **Unit test lõi (`crates/core`):**
  - `dag.rs`: validate cycle, self-loop, missing id, wave grouping, true-DAG `ready_steps`, fallback về sequential khi `depends_on` rỗng.
  - `worktree.rs`: tạo/dọn worktree trên repo git tạm (`tempdir`), chặn path traversal, merge sạch 2 nhánh sửa khác file, phát hiện đúng merge conflict khi sửa cùng dòng.
  - `supervisor.rs`: bảng quyết định Mức 1/2/3, trần `max_retries_per_step` và `max_fix_steps`, thứ tự chọn `fallback_agents`, từ chối auto-resolve khi conflict lớn/binary.
- **Integration test (`workflow/engine.rs`):**
  - Run DAG 3 nhánh (A & B song song → C phụ thuộc A & B → EvaluateResult) xác nhận A & B thực sự chạy đồng thời và C chỉ chạy sau khi cả hai xong.
  - Run tuần tự cũ không có `depends_on` vẫn pass nguyên bộ test hiện có.
- **Rủi ro chính:**
  - `git` merge có thể chạm cùng file config/lockfile khi chạy song song → giảm thiểu bằng cách truyền gợi ý phân vùng file rõ ràng trong prompt từng nhánh + bước Supervisor/EvaluateResult kiểm tra lại sau merge.
  - Quota/rate-limit khi chạy đồng thời nhiều agent → giảm thiểu bằng `max_concurrency` mặc định `3` và `fallback_agents`.

---

## 7. Phần để builder tự quyết (What's left to the builder)

- Tên file/struct chi tiết cho API endpoints REST/WS mới trong `crates/server` (bám theo convention hiện có của `feature` và `workflow`).
- Thuật toán routing dây nối Bezier hay đường gấp khúc (orthogonal) và phím tắt zoom/pan trong Node Graph Canvas (Chặng 3).
- Cách hiển thị compact của Supervisor log (collapsible timeline hay tab riêng) trên Desktop GPUI và Mobile PWA miễn đảm bảo thấy ngay khi có can thiệp tự động hoặc yêu cầu dừng hỏi người dùng.
- Chiến lược định dạng tên `feature_branch` (slugification + chống trùng tên branch).
