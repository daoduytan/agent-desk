# Hybrid Orchestration (Chặng 3: Node Graph Canvas kéo thả trên Desktop GPUI) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Dựng **Node Graph Canvas kéo thả** trên Desktop GPUI (`crates/app`) dùng chung 100% dữ liệu DAG (`depends_on`, `layout`, `execution_policy`) từ Chặng 1–2, cho phép chuyển đổi mượt giữa **Wave/List View** và **Graph View**, kéo thả vị trí node, kéo nối/xoá dây tạo `depends_on` (có check cycle realtime), pan/zoom cơ bản, và chọn node mở inspector bên phải.

**Architecture:** Tách hoàn toàn toán học bố cục/tọa độ/hit-testing/kéo thả/pan/zoom ra struct Rust thuần `DagCanvasState` (`crates/app/src/dag_canvas_state.rs`) để unit test chạy nhanh không cần GPU. Lớp dựng GPUI (`crates/app/src/dag_canvas_view.rs`) chỉ render node cards (`absolute`), vẽ dây nối Bezier bằng `canvas`/`paint_path`, bắt pointer events và phát action sang `FeatureManager`. Thêm một method lưu tọa độ gọn `update_feature_task_layout` trong `crates/core/src/feature/manager.rs` (0 dependency mới).

**Tech Stack:** Rust Edition `2024`, `gpui` (có sẵn), `agent_desk_core::workflow::{WorkflowNodeLayout, compute_waves, validate_dag}`, 0 dependency ngoài mới.

**Spec:** [2026-12-25-hybrid-orchestration-agent-factory-design.md](../specs/2026-12-25-hybrid-orchestration-agent-factory-design.md)

## Global Constraints

- **0 dependency ngoài mới:** Không thêm crate vào `Cargo.toml`/`Cargo.lock`.
- **Tách State thuần khỏi GPUI `Render`:** Toàn bộ logic auto-layout, hit-testing, pan/zoom clamp, drag node, wire connect/delete, cycle preview nằm trong `crates/app/src/dag_canvas_state.rs`.
- **Dùng chung 1 mô hình dữ liệu DAG:** Graph View và Wave/List View đọc/ghi trực tiếp `FeatureTask.{depends_on, fallback_agents, layout}` qua `FeatureManager`.
- **Không động file ngoài phạm vi:** Giữ nguyên các file dirty không liên quan (`crates/app/src/desktop_ux_view.rs`, `crates/app/src/markdown.rs`, `crates/app/src/view.rs`, `crates/app/src/state.rs`, `reply_suggestions.rs`).
- **Cổng kiểm tra cuối chặng:** `cargo test -p agent-desk-core feature::manager::tests`, `cargo test -p agent-desk-app dag_canvas_state feature_state`, và `cargo build --bin agent-desk` đều 0 error, 0 warning.

## Review Focus

- **Cycle khi kéo dây nối:** Kéo dây từ output của node A vào input của node B khi B đã là tổ tiên của A (hoặc A == B) phải bị chặn ngay ở preview + commit, hiện lý do rõ ràng, không làm hỏng `depends_on`.
- **Zoom & Pan coordinates:** Chuyển đổi qua lại `screen_to_canvas` ↔ `canvas_to_screen` phải chính xác ở mọi mức zoom (`0.5..=2.0`) để kéo node không bị lệch con trỏ.
- **Auto-layout determinstic khi `layout` rỗng:** Node chưa có tọa độ tự xếp theo wave (`dag::compute_waves`) với khoảng cách đều không chồng đè; node đã có tọa độ giữ nguyên vị trí người dùng kéo.
- **Xoá dây nối dễ dùng:** Click trực tiếp lên dây nối (hit-test Bezier sample) hoặc bấm `x` trên chip `depends_on` trong Inspector đều xoá được cạnh và cập nhật ngay.
- **Bảo vệ trạng thái chạy:** Khi task đang `Doing` hoặc Feature đang `Running`, cho phép pan/zoom/kéo vị trí node để dễ quan sát, nhưng khóa thêm/xoá `depends_on` kèm thông báo ngắn gọn.

---

### Task 1: Thêm `update_feature_task_layout` vào `crates/core/src/feature/manager.rs`

**Files:**
- Modify: `crates/core/src/feature/manager.rs`

**Interfaces:**
- Produces:
  - `pub fn update_feature_task_layout(&self, feature_id: &str, task_id: &str, layout: Option<WorkflowNodeLayout>) -> Result<Feature, FeatureError>` (lưu tọa độ `layout` xuống `state.db`; vẫn cho phép cập nhật ngay cả khi task đang chạy vì chỉ đổi hiển thị).
  - `pub fn reset_feature_task_layouts(&self, feature_id: &str) -> Result<Feature, FeatureError>` (đặt `layout = None` cho mọi task để nút **Auto Layout** xếp lại sạch).

- [ ] **Step 1: Write failing unit tests** (`test_update_feature_task_layout_persists_even_while_running`, `test_reset_feature_task_layouts_clears_all`)
- [ ] **Step 2: Run tests to verify RED**
- [ ] **Step 3: Implement both methods in `crates/core/src/feature/manager.rs`**
- [ ] **Step 4: Run `cargo test -p agent-desk-core feature::manager::tests` to verify GREEN**
- [ ] **Step 5: Commit**
  `git add crates/core/src/feature/manager.rs && git commit -m "feat(core): persist DAG task node layout coordinates in FeatureManager"`

---

### Task 2: `crates/app/src/dag_canvas_state.rs` — State thuần, Auto-layout, Drag, Wire & Hit-testing

**Files:**
- Create: `crates/app/src/dag_canvas_state.rs`
- Modify: `crates/app/src/main.rs` (hoặc `lib.rs` — thêm `mod dag_canvas_state;`)

**Interfaces:**
- Produces:
  - Constants: `NODE_WIDTH: f32 = 220.0`, `NODE_HEIGHT: f32 = 88.0`, `WAVE_GAP_X: f32 = 280.0`, `NODE_GAP_Y: f32 = 124.0`, `MIN_ZOOM: f32 = 0.5`, `MAX_ZOOM: f32 = 2.0`.
  - `pub struct DagCanvasNode { pub task_id: String, pub title: String, pub status: FeatureTaskStatus, pub agent_label: String, pub wave_index: usize, pub x: f32, pub y: f32, pub depends_on: Vec<String> }`
  - `pub struct DagCanvasEdge { pub from_id: String, pub to_id: String, pub from_x: f32, pub from_y: f32, pub to_x: f32, pub to_y: f32 }`
  - `pub struct DagCanvasState { pub nodes: Vec<DagCanvasNode>, pub edges: Vec<DagCanvasEdge>, pub pan_x: f32, pub pan_y: f32, pub zoom: f32, pub selected_task_id: Option<String>, pub dragging_node: Option<DragNodeState>, pub connecting_wire: Option<WireDragState>, pub selected_edge: Option<(String, String)>, pub error_banner: Option<String> }`
  - Pure methods:
    - `from_feature(feature: &Feature) -> Self` (auto-layout theo `compute_waves` cho node chưa có `layout`, giữ nguyên tọa độ node đã có `layout`)
    - `screen_to_canvas(&self, sx: f32, sy: f32) -> (f32, f32)` / `canvas_to_screen(&self, cx: f32, cy: f32) -> (f32, f32)`
    - `set_zoom_around(&mut self, next_zoom: f32, anchor_sx: f32, anchor_sy: f32)` (clamp `MIN_ZOOM..=MAX_ZOOM`)
    - `begin_node_drag` / `update_node_drag` / `finish_node_drag -> Option<(String, WorkflowNodeLayout)>`
    - `begin_wire_drag` / `update_wire_drag` / `can_connect_wire(&self, from_id: &str, to_id: &str) -> Result<(), String>` (check self-loop & cycle) / `finish_wire_drag -> Option<Result<(String, String), String>>`
    - `hit_test_edge(&self, cx: f32, cy: f32, tolerance: f32) -> Option<(String, String)>` (sample cubic Bezier points)
    - `auto_layout(&mut self, feature: &Feature)`
    - `bezier_points(edge: &DagCanvasEdge, segments: usize) -> Vec<(f32, f32)>`

- [ ] **Step 1: Write failing unit tests in `crates/app/src/dag_canvas_state.rs`**
  - `test_auto_layout_positions_parallel_waves_without_overlap`
  - `test_from_feature_preserves_saved_layout_coordinates`
  - `test_screen_canvas_round_trip_with_zoom_and_pan`
  - `test_can_connect_wire_blocks_self_loop_and_cycle`
  - `test_hit_test_edge_selects_curve_midpoint_and_misses_far_point`
  - `test_node_drag_updates_coordinates_and_emits_layout`
- [ ] **Step 2: Run tests to verify RED**
- [ ] **Step 3: Implement `crates/app/src/dag_canvas_state.rs` and declare module**
- [ ] **Step 4: Run `cargo test -p agent-desk-app dag_canvas_state` to verify GREEN**
- [ ] **Step 5: Commit**
  `git add crates/app/src/dag_canvas_state.rs crates/app/src/main.rs && git commit -m "feat(app): add pure DagCanvasState with auto-layout, drag, wire cycle check, and hit testing"`

---

### Task 3: `crates/app/src/dag_canvas_view.rs` — GPUI Node Graph Canvas & Inspector

**Files:**
- Create: `crates/app/src/dag_canvas_view.rs`
- Modify: `crates/app/src/main.rs` (thêm `mod dag_canvas_view;`)

**Interfaces:**
- Consumes: `DagCanvasState`, `bezier_points`, `NODE_WIDTH`, `NODE_HEIGHT`
- Produces:
  - Render helpers cho:
    - Nền chấm grid nhẹ + toolbar nhỏ (`Auto Layout`, `Zoom -`, `100%`, `Zoom +`, `Reset Pan`, `Wave/List`)
    - Lớp vẽ dây nối Bezier (bằng GPUI `canvas` + `PathBuilder::stroke`) + dây đang kéo live (màu xanh khi hợp lệ, đỏ khi tạo cycle) + mũi tên đầu vào
    - Các node card đặt `absolute` theo `canvas_to_screen`, hiện status dot, title, agent badge, wave badge, port tròn input (trái) và output (phải)
    - Panel **Inspector** bên phải khi chọn 1 node: hiển thị title/description, agent/model, `fallback_agents`, danh sách chip `depends_on` (kèm nút `×` xoá nhanh cạnh), và nút **Open Session / Run Task**
    - Banner lỗi nhỏ khi cố nối tạo cycle hoặc sửa edge lúc Feature đang chạy

- [ ] **Step 1: Implement `crates/app/src/dag_canvas_view.rs` cleanly with zero `unwrap()`/`expect()`**
- [ ] **Step 2: Verify compilation**
  Run: `cargo build --bin agent-desk`
- [ ] **Step 3: Commit**
  `git add crates/app/src/dag_canvas_view.rs crates/app/src/main.rs && git commit -m "feat(app): add GPUI node graph canvas renderer and node inspector panel"`

---

### Task 4: Gắn Toggle **Wave/List ↔ Graph View** vào `feature_state.rs` & `feature_view.rs` + Verify

**Files:**
- Modify: `crates/app/src/feature_state.rs`
- Modify: `crates/app/src/feature_view.rs`

**Interfaces:**
- Consumes: `DagCanvasState`, `dag_canvas_view`, `FeatureManager::{update_feature_task_layout, reset_feature_task_layouts, update_feature_task_dag}`
- Produces:
  - `pub enum FeatureTasksViewMode { WaveList, Graph }` (mặc định `WaveList`) trong `FeatureUiState`.
  - Toggle button **List | Graph** trên header khu vực Tasks trong `feature_view.rs`.
  - Gắn callback khi:
    - Kéo thả node kết thúc → lưu tọa độ bằng `update_feature_task_layout` trên background thread.
    - Nối dây thành công → gọi `update_feature_task_dag` (append `from_id` vào `to_id.depends_on`).
    - Xoá dây (click dây + Delete/button hoặc `×` trong Inspector) → gọi `update_feature_task_dag`.
    - Bấm **Auto Layout** → gọi `reset_feature_task_layouts` và chạy `canvas.auto_layout`.
  - Đồng bộ lại `canvas` khi `features` list refresh từ live updates (nhưng không giật tọa độ node đang kéo).

- [ ] **Step 1: Write failing unit test in `feature_state.rs` for view mode toggle & canvas resync guard while dragging**
- [ ] **Step 2: Run tests to verify RED**
- [ ] **Step 3: Wire `FeatureTasksViewMode`, `DagCanvasState`, and callbacks into `feature_state.rs` & `feature_view.rs`**
- [ ] **Step 4: Run verification gate**
  Run: `cargo test -p agent-desk-core feature::manager::tests && cargo test -p agent-desk-app dag_canvas_state feature_state && cargo build --bin agent-desk`
- [ ] **Step 5: Commit**
  `git add crates/app/src/feature_state.rs crates/app/src/feature_view.rs && git commit -m "feat(app): wire Graph View toggle and persisted DAG canvas actions into Features view"`
