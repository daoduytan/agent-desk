# Session Status Spinner UI — Design Spec

**Date:** 2026-12-21  
**Size:** Small change (cross-surface UI refresh: Desktop GPUI + Web PWA)  
**Reference:** `../agent-manager/web/src/components/StatusBadge.tsx`, `../agent-manager/web/src/styles.css` (`.status-spinner*`)

---

## 1. Intent & Why

Hiện tại trạng thái Session (`Running`, `Subagents`, `Approval`, `Error`) trong `agent-desk-with-rust` đang hiển thị bằng pill **Badge có chữ**, chiếm nhiều chiều ngang và thiếu cảm giác "đang hoạt động trực tiếp". Mục tiêu là thay thế các badge trạng thái session bằng **Spinner xoay phân màu** giống bản Go tham chiếu (`agent-manager`), áp dụng đồng bộ trên toàn bộ giao diện Desktop GPUI và Web PWA.

---

## 2. Goals, Non-goals & Anti-goals

### Goals
- Hiển thị trạng thái session đang hoạt động bằng vòng **spinner xoay 14px** (viền 2px, track mờ 20% alpha + cung 180° sáng xoay liên tục `750ms` linear), phân màu rõ ràng theo trạng thái:
  - `Running` → xanh lá (`status_positive`)
  - `Running` + `waiting_subagents` → xanh accent (`accent_primary`)
  - `WaitingPermission` → vàng amber (`accent_amber`)
- Giữ nguyên badge đỏ **`• Error`** cho trạng thái `Error` để lỗi luôn nổi bật (đúng như bản Go).
- Ẩn indicator khi `Idle` (riêng trên card Inbox chưa đọc giữ nguyên chip `Just now`).
- Áp dụng thống nhất trên **tất cả** bề mặt hiển thị trạng thái session / subagent ở cả **Desktop GPUI** và **Web PWA**.
- Tách logic xác định loại indicator (`SessionStatusIndicator`: `Spinner(SpinnerTone)` / `ErrorBadge` / `None`) thành hàm thuần Rust để unit test nhanh không cần GPU.

### Non-goals
- Không thay đổi state machine trạng thái session trong `agent-desk-core` hay API/WebSocket protocol.
- Không đổi các chấm trạng thái nhỏ (`status-dot`) ở sidebar nav, project row, activity line, hay workflow/PR/settings badges không phải trạng thái session.
- Không đổi badge `Just now` (unread completed) hoặc chip `pending` count.

### Anti-goals
- Không tạo cảm giác giật/khựng hoặc lệch tâm khi spinner xoay (phải xoay bằng GPU transform quanh tâm).
- Không trùng lặp logic vẽ spinner rải rác ở từng màn hình.
- Không làm gãy hoặc quên rebuild `web/dist/` (vì `agent-desk-server` nhúng `web/dist/` bằng `rust-embed`).

---

## 3. Constraints

- **GPUI `0.2.2`:** Không có CSS `border-top-color` riêng từng cạnh, nhưng hỗ trợ `Svg::with_transformation(Transformation::rotate(radians(...)))` kết hợp `AnimationExt::with_animation` xoay quanh `bounds.center()` trên GPU, và `resvg` giữ nguyên per-pixel alpha từ `stroke-opacity` khi rasterize alpha mask.
- **Dependency boundaries (`AGENTS.md`):** Toàn bộ thay đổi chỉ nằm trong `crates/app` và `web/`; không đụng `crates/core` hay `../agent-manager`.
- **Accessibility (Web PWA):** Spinner phải có `role="status"`, `aria-label`, `title` tương ứng với trạng thái và hỗ trợ `@media (prefers-reduced-motion: reduce)`.
- **Theme parity:** Màu spinner lấy từ `ThemeTokens` (`p.status_positive`, `p.accent_primary`, `p.accent_amber`) trên GPUI và CSS variables (`--status-positive`, `--accent-primary`, `--accent-amber`) trên Web PWA — hoạt động đúng trên mọi theme sáng/tối.

---

## 4. Approaches Considered

| Approach | Description | Trade-offs |
|---|---|---|
| **Hướng A (Selected)** | **Thuần Spinner giống bản Go ở mọi nơi:** Tất cả bề mặt (Inbox cha/con, Chat Header, Split Pane, Subagent row/header ở cả GPUI & Web) đều dùng vòng spinner phân màu cho `Running` / `Subagents` / `Approval`, badge đỏ cho `Error`, ẩn khi `Idle`. | Gọn tối đa, 1 component/helper dùng chung duy nhất, đồng bộ 100% visual với Go. Đánh đổi: không có chữ cạnh spinner (phân biệt bằng màu + `title` tooltip trên Web). |
| **Hướng B** | **Hybrid:** Thuần spinner ở danh sách session & subagent row; spinner + nhãn chữ ngắn ở Chat Header / Split Pane / Subagent Header. | Đọc ngay được chữ ở header nhưng thiếu đồng nhất hình thức giữa list và header, chiếm thêm chiều ngang trên header hẹp. |

**Lựa chọn:** Người dùng chọn **Hướng A** để giữ giao diện gọn và đồng bộ hoàn toàn theo phong cách spinner của bản Go.

---

## 5. Design Details

### 5.1. Status Mapping (Pure Logic — Shared Semantics)

| Trạng thái | `waiting_subagents` | Indicator | Màu (GPUI / Web CSS) | Nhãn ngữ nghĩa (`aria-label` / `title`) |
|---|---|---|---|---|
| `WaitingPermission` | bất kỳ | `Spinner(Warn)` | `p.accent_amber` / `--accent-amber` | `Needs approval` (Web VI: `Cần duyệt`) |
| `Running` | `true` | `Spinner(Subagent)` | `p.accent_primary` / `--accent-primary` | `Waiting for subagent` (Web VI: `Chờ subagent`) |
| `Running` | `false` | `Spinner(Running)` | `p.status_positive` / `--status-positive` | `Running` (Web VI: `Đang chạy`) |
| `Error` | bất kỳ | `ErrorBadge` | `p.status_negative_*` / `--status-negative-*` | `Error` (Web VI: `Lỗi`) |
| `Idle` | bất kỳ | `None` *(ẩn)* | — | — |

### 5.2. Desktop GPUI (`crates/app`)

1. **Asset SVG mới:** `crates/app/assets/icons/status-spinner.svg` (viewBox `0 0 24 24`, `<circle cx="12" cy="12" r="9" stroke="currentColor" stroke-width="3.2" stroke-opacity="0.2" fill="none"/>` + `<path d="M12 3a9 9 0 0 1 9 9" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" fill="none"/>` hoặc cung 180° `M12 3a9 9 0 0 1 0 18` tương đương `border-top` + `border-right` của bản Go). Khai báo `IconName::StatusSpinner` trong `crates/app/src/icons.rs`.
2. **Motion token (`crates/app/src/motion.rs`):**
   - `pub const SPINNER_MS: u64 = 750;`
   - `pub fn spinner_rotation_radians(delta: f32) -> f32` (hàm thuần map `delta ∈ [0, 1]` → `[0, TAU]`, dễ unit test).
   - `pub fn spinner_rotation_animation() -> Animation` (`Duration::from_millis(SPINNER_MS)`, `.repeat()`, linear easing).
3. **UI Kit primitives (`crates/app/src/ui_kit.rs`):**
   - Pure enum & resolver:
     - `pub enum StatusSpinnerTone { Running, Subagent, Warn }`
     - `pub enum SessionStatusIndicator { Spinner(StatusSpinnerTone), ErrorBadge, Hidden }`
     - `pub fn resolve_session_status_indicator(status: SessionStatus, waiting_subagents: bool) -> SessionStatusIndicator`
     - `pub fn resolve_subagent_status_indicator(sub: &SubagentInfo, has_live_perm: bool) -> SessionStatusIndicator`
     - `pub fn status_spinner_color(tone: StatusSpinnerTone, p: &ThemeTokens) -> Rgba`
   - GPUI builders:
     - `pub fn status_spinner(id: impl Into<ElementId>, tone: StatusSpinnerTone, size: Pixels, p: &ThemeTokens) -> AnyElement`
     - `pub fn session_status_indicator(id: impl Into<ElementId>, indicator: SessionStatusIndicator, spinner_size: Pixels, compact_error: bool, p: &ThemeTokens) -> Option<AnyElement>` (trả về `Some(spinner)` cho 3 tone, `Some(error_badge)` với dot đỏ + `"Error"` cho `ErrorBadge`, `None` cho `Hidden`).
4. **Các bề mặt GPUI cần thay thế:**
   - **Inbox parent session card** ([inbox_view.rs](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/crates/app/src/inbox_view.rs)): thay pill badge ở `meta_trailing` bằng `session_status_indicator(..., px(14.0), false, p)`; giữ nguyên `Just now` khi `Idle && is_unread`.
   - **Inbox child/sub-session card** ([inbox_view.rs](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/crates/app/src/inbox_view.rs)): thay pill badge ở `meta_trailing` bằng `session_status_indicator(..., px(13.0), true, p)`; giữ nguyên `Just now` khi `Idle && is_unread`.
   - **Main Chat Header** ([chat_view.rs](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/crates/app/src/chat_view.rs)): thay pill badge session (tính kèm `waiting_subagents = self.state.effective_waiting_subagents(sess)`) và pill badge Subagent view header bằng `session_status_indicator(..., px(14.0), false, p)`.
   - **Subagent Row trong Chat** ([chat_view.rs](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/crates/app/src/chat_view.rs)): thay pill badge trên từng subagent row bằng `session_status_indicator(..., px(13.0), true, p)`.
   - **Split Secondary Session Pane & Subagent Split Pane Header** ([desktop_ux_view.rs](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/crates/app/src/desktop_ux_view.rs)): thay pill badge ở header hai split pane bằng `session_status_indicator(..., px(13.0), true, p)`.

### 5.3. Web PWA (`web/`)

1. **CSS (`web/src/styles.css`):**
   - Port trọn bộ `.status-spinner`, `.status-spinner-run`, `.status-spinner-subagent`, `.status-spinner-warn`, `@keyframes session-status-spin` và `@media (prefers-reduced-motion: reduce)` từ `../agent-manager/web/src/styles.css`.
   - Gộp rule `.status-spinner.status-spinner-run` hiện đang nằm ở vùng composer attachment upload để dùng chung 1 định nghĩa duy nhất.
2. **Component dùng chung (`web/src/components/StatusSpinner.tsx`):**
   - Nhận `status: SessionStatus`, `waitingSubagents?: boolean`, `size?: "sm" | "md"`.
   - Render `<span className="status-spinner status-spinner-..." role="status" aria-label="..." title="..." />` cho `running` / `waiting_permission`, badge đỏ `status-pill--error` cho `error`, và `null` cho `idle`.
3. **Các bề mặt Web PWA cần thay thế:**
   - **Session list (`web/src/components/SessionInbox.tsx`):** thay `<span className="status-pill ...">` bằng `<StatusSpinner status={st} waitingSubagents={isWaitingSubagent} />`.
   - **Session detail header (`web/src/components/SessionDetail.tsx`):** thay chữ trạng thái trong header bằng `<StatusSpinner>` (giữ nguyên project name ở subtitle; khi `idle` không hiện spinner).
   - **Subagent detail header (`web/src/components/SubagentDetail.tsx`):** thay `<span className="status-pill status-pill--${effectiveStatus}">` bằng `<StatusSpinner status={effectiveStatus} />`.
4. **Build lại Web bundle:** chạy `npm run typecheck && npm run build` trong `web/` để cập nhật `web/dist/` được nhúng bởi `agent-desk-server`.

---

## 6. Left to the Builder

- Điều chỉnh chi tiết góc cung SVG (180° giống `border-top + border-right` CSS của Go) và độ dày nét (`stroke-width`) sao cho sắc nét ở kích thước `13px–14px` trên màn hình Retina macOS.
- Bảo toàn hoặc dọn dẹp các helper `status_badge_meta` / `inbox_status_badge_meta` / `subagent_status_badge_meta` nếu còn test hoặc chỗ khác dùng (tránh `dead_code` warning với `-D warnings`).
- Viết đầy đủ unit test TDD cho `spinner_rotation_radians`, `resolve_session_status_indicator`, `resolve_subagent_status_indicator`, `status_spinner_color`, và `IconName::StatusSpinner` asset check.
