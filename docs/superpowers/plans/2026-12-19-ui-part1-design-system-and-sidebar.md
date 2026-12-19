# UI Part 1 — Design System + Khung 3 cột & Sidebar Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Xây nền Design System (8 bảng màu × Dark/Light, icon SVG nhúng, UI kit) và dựng lại Sidebar + khung 3 cột kéo giãn + modal Settings thống nhất bằng tiếng Anh trong `crates/app`, bám sát bản Go.

**Architecture:** Toàn bộ mã mới nằm trong `crates/app` (không đụng `core`/`server`/`web`). Năm module mới — `theme.rs` (token màu + persistence), `icons.rs` (SVG nhúng qua `AssetSource`), `ui_kit.rs` (widget GPUI trên token), `shell_layout.rs` (kích thước cột + persistence), `sidebar_view.rs` (Sidebar Cột 1 + helper thuần) — được nối vào `state.rs`, `view.rs`, `main.rs`, `remote_access_{state,view}.rs`.

**Tech Stack:** Rust Edition 2024, `gpui 0.2.2`, `serde`/`serde_json` (đã có), `agent_desk_core::settings_store::SettingsStore` (`get_kv`/`set_kv`, bucket `"setting"`).

**Spec:** `docs/superpowers/specs/2026-12-19-ui-part1-design-system-and-sidebar-design.md` — đọc toàn bộ trước khi code; plan này chỉ chốt file/signature/test, mọi giá trị token/icon/metric lấy nguyên từ spec mục 4.2–4.8 và file Go tham chiếu.

## Global Constraints

- Không thêm dependency Cargo nào; không sửa `crates/core`, `crates/server`, `web/`, `../agent-manager`.
- Code mới của Phần 1 **không hardcode hex** — mọi màu lấy từ `theme::palette(scheme, mode)` trả `&'static ThemeTokens`.
- Persistence luôn qua `SettingsStore` bucket `"setting"`; mọi `load_*` fallback mặc định + `eprintln!` khi lỗi, không panic; `save_*` trả `Result<(), String>`, lỗi ghi không làm app dừng.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` phải 0 error/0 warning trước mỗi commit cuối task và ở Task 10. Trên macOS đặt `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`.
- Icon SVG: `viewBox="0 0 24 24"`, `fill="none"`, `stroke="currentColor"`, `stroke-width="1.5"`, `stroke-linecap="round"`, `stroke-linejoin="round"`, port nguyên hình học từ `../agent-manager/web/src/components/Icon.tsx`.
- TDD bắt buộc: test đỏ trước, implement tối thiểu, xanh rồi commit.

## Review Focus

1. **`state.db` chứa JSON hỏng/thiếu field/giá trị lạ** (theme, shell layout, project appearance) → mọi loader phải fallback mặc định, không panic, có `eprintln!` — test ở Task 1/4/5.
2. **Popover menu dự án bị cắt hoặc nằm sau modal** → render ở root overlay ngoài vùng cuộn + clamp viewport; test `clamp_menu_position` (Task 3) và smoke test Task 10.
3. **Kéo cột kẹt khi nhả chuột ngoài cửa sổ / double-click** → chốt drag ở cả `on_mouse_up` lẫn `on_mouse_up_out`; test `resize_drag`/reset (Task 4) + smoke Task 10.
4. **Đổi `ActiveModal::RemoteAccess` → `Settings` sót match/guard PIN** → compiler + `cargo test --workspace` bắt; kiểm tra 4 guard ở `view.rs` ~2551–2594 (Task 7).
5. **`Recently finished` lệch giờ hệ thống** → cửa sổ 10 phút + skew 60s đúng `sessions.ts`; test biên `now−599_999/600_000/+60_000/+60_001` (Task 6).
6. **Titlebar trong suốt không kéo được cửa sổ trên macOS** (`start_window_move` no-op ở gpui 0.2.2) → smoke test đầu Task 10; phương án dự phòng spec 4.5 (bỏ `appears_transparent`).

---

### Task 1: `theme.rs` — Design tokens, 16 palette, persistence

**Files:**
- Create: `crates/app/src/theme.rs`
- Modify: `crates/app/src/main.rs` (thêm `mod theme;` — giữ thứ tự alphabet, trước `view`)
- Test: trong `theme.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Produces (mọi task sau dùng):
  - `pub enum ColorSchemeId { Default, Gruvbox, Catppuccin, RosePine, TokyoNight, Nord, Everforest, Solarized }` + `pub const ALL: [Self; 8]`, `as_id() -> &'static str`, `from_id(&str) -> Option<Self>` (trim + lowercase).
  - `pub enum ThemeMode { #[default] Dark, Light }`, `pub struct ThemeSelection { pub scheme, pub mode }` (`Default` = Default/Dark), `toggle_mode()`, `set_scheme()`.
  - `pub struct ThemeTokens` — 62 field `pub ... : Rgba` đúng bảng spec 4.2 (Surfaces/ Borders/ Text/ Buttons/ Accent/ Status+/Status−/ Message/ Code-Link/ Diff/ Menu/ Lifecycle).
  - `pub fn palette(scheme: ColorSchemeId, mode: ThemeMode) -> &'static ThemeTokens`.
  - `pub struct VariantMeta { pub flavor_label: &'static str, pub swatches: [u32; 4] }`, `pub struct ColorSchemeMeta { pub id, pub label, pub dark: VariantMeta, pub light: VariantMeta }`, `pub const COLOR_SCHEME_META: [ColorSchemeMeta; 8]` — giá trị chép nguyên bảng spec 4.2.
  - `pub fn opaque_over(fg: Rgba, bg: Rgba) -> Rgba`.
  - `pub fn load_theme(store: Option<&SettingsStore>) -> ThemeSelection`, `pub fn save_theme(store: Option<&SettingsStore>, sel: &ThemeSelection) -> Result<(), String>`; khoá `"desktop_theme_v1"`, JSON `{"schema":1,"mode":"dark","color_scheme":"default"}`.
- Consumes: `agent_desk_core::settings_store::SettingsStore`, `gpui::Rgba`.

- [ ] **Step 0:** Commit spec + plan đang untracked: `git add docs/superpowers/specs/2026-12-19-ui-part1-design-system-and-sidebar-design.md docs/superpowers/plans/2026-12-19-ui-part1-design-system-and-sidebar.md && git commit -m "docs: add UI Part 1 design system and sidebar spec and plan"`.
- [ ] **Step 1: Viết test đỏ** theo spec 4.9 (`theme.rs`): `all_sixteen_palettes_exist_and_are_distinct`, `default_palette_matches_go_design_tokens` (`bg_deep=#08090c`, `bg_session_list=#13161e`, `accent_primary=#60a5fa`, `status_positive=#34d399` dark; `bg_deep=#ebedf2`, `text_primary=#0f172a`, `accent_primary=#2563eb` light), `gruvbox_and_catppuccin_light_tokens_match_go`, `alpha_tokens_preserve_alpha` (border_hairline dark ≈0.14, focus_ring ≈0.40), `color_scheme_ids_roundtrip_and_normalize_unknown_to_default`, `opaque_over_composites_alpha_over_background`, `theme_selection_load_save_roundtrip_with_settings_store` (mẫu `SettingsStore::open(dir.path().join("state.db"))` như `split_layout.rs:~1096`), `toggle_mode_flips_dark_light`.
- [ ] **Step 2:** `cargo test -p agent-desk-app theme::` → FAIL (chưa có module).
- [ ] **Step 3: Implement `theme.rs`.** Palette dựng qua `std::sync::LazyLock`/const — mỗi `ThemeTokens` là hằng `0xRRGGBBAA` (6 chữ số = alpha FF), `palette()` trả `&'static`. `menu_bg` theme light dùng `color-mix` → tính sẵn giá trị pha trộn opaque; giá trị lấy từ `../agent-manager/web/src/themes.css` + block `:root`/`:root[data-theme="light"]` của `styles.css` (default). Giữ comment tên biến CSS cạnh mỗi bảng.
- [ ] **Step 4:** `cargo test -p agent-desk-app theme::` → PASS; `cargo fmt --all -- --check` sạch.
- [ ] **Step 5: Commit** `feat(app): add theme tokens, 16 color palettes, and theme persistence`.

### Task 2: `icons.rs` + SVG assets + `with_assets`

**Files:**
- Create: `crates/app/src/icons.rs`, `crates/app/assets/icons/*.svg` (~45 file)
- Modify: `crates/app/src/main.rs` (`mod icons;` + `.with_assets(...)`)
- Test: trong `icons.rs`

**Interfaces:**
- Produces:
  - `pub enum IconName` — đúng danh sách spec 4.3 (nav/chrome, tools, project menu, lifecycle, 16 project icons, settings modal icons; tên variant `PascalCase`, `asset_path()` → `"icons/<kebab>.svg"`).
  - `pub struct AgentDeskAssets;` impl `gpui::AssetSource` (`load` → `Ok(Some(Cow::Borrowed(include_bytes!(...))))` qua `match`, path lạ → `Ok(None)`; `list("icons")` → đủ `SharedString`, khác → `Ok(vec![])`).
  - `pub fn icon(name: IconName, color: Rgba, size: Pixels) -> Svg` = `svg().path(name.asset_path()).w(size).h(size).text_color(color)`.
- Consumes: `gpui::{svg, AssetSource, Svg, Rgba, Pixels, SharedString}`, `std::borrow::Cow`.

- [ ] **Step 1: Viết test đỏ** `agent_desk_assets_loads_every_icon_name_and_lists_them` (mọi `IconName` → `load` trả `Some` bytes bắt đầu `<svg` chứa `viewBox="0 0 24 24"`; `list("icons")` đủ; path lạ `None`; `list("other")` rỗng) và `icon_names_are_unique_and_kebab_case`.
- [ ] **Step 2:** `cargo test -p agent-desk-app icons::` → FAIL.
- [ ] **Step 3: Port icon.** Với mỗi icon trong danh sách spec 4.3, tạo `crates/app/assets/icons/<kebab>.svg` chép hình học JSX từ `ICON_SHAPES` trong `../agent-manager/web/src/components/Icon.tsx` (chuyển thuộc tính React sang SVG attr). Viết `icons.rs` với `IconName`, bảng `include_bytes!`, `AgentDeskAssets`, `icon()`. Trong `main.rs`: `mod icons;` và `Application::new().with_assets(crate::icons::AgentDeskAssets)` tại dòng ~335.
- [ ] **Step 4:** `cargo test -p agent-desk-app icons::` → PASS.
- [ ] **Step 5: Commit** `feat(app): embed SVG icon set via AgentDeskAssets AssetSource`.

### Task 3: `ui_kit.rs` — Widget & helper thuần trên token

**Files:**
- Create: `crates/app/src/ui_kit.rs`
- Modify: `crates/app/src/main.rs` (`mod ui_kit;`)
- Test: trong `ui_kit.rs`

**Interfaces:**
- Consumes: `crate::theme::ThemeTokens`, `crate::icons::{icon, IconName}`.
- Produces (Task 9 sidebar + Task 7/8 modal dùng):
  - Pure helpers: `pub fn sidebar_row_bg(active: bool, hovered: bool, p: &ThemeTokens) -> Rgba` (active phủ `text_primary` 10%, hover 5%, idle trong suốt→`transparent`/`rgba(0)`); `pub fn clamp_menu_position(anchor: Point<Pixels>, window: Size<Pixels>, menu: Size<Pixels>) -> (Pixels, Pixels)` (cách mép ≥8px, lật lên nếu tràn đáy); `pub fn popover_menu_bg(p: &ThemeTokens) -> Rgba` = `opaque_over(p.menu_bg, p.bg_deep)`.
  - Widgets (metric spec 4.4): `pub fn status_dot(color: Rgba, size: Pixels) -> Div`; `pub fn icon_button(id: impl Into<ElementId>, icon: IconName, px_size: Pixels, icon_px: Pixels, active: bool, p: &ThemeTokens) -> Stateful<Div>`; `pub fn sidebar_row(...) -> Stateful<Div>`; `pub fn section_header(...) -> Stateful<Div>`; `pub fn kbd_chip(label: &'static str, p: &ThemeTokens) -> Div`; `pub fn toggle_switch(id, checked: bool, p) -> Stateful<Div>`; `pub fn column_resize_handle(id, active: bool, p) -> Stateful<Div>`; `pub fn menu_item_row(...) -> Stateful<Div>` + `pub fn menu_divider(p) -> Div` cho popover.
- Exact signatures widget được linh hoạt miễn giữ tên/metric spec; helper thuần phải đúng tên trên để test.

- [ ] **Step 1: Viết test đỏ** cho helper thuần: `sidebar_row_bg_active_hover_idle_distinct`, `clamp_menu_position_keeps_menu_inside_viewport` (anchor gần mép phải/dưới, menu 254×N → kết quả trong viewport, cách mép ≥8px; đủ chỗ → giữ anchor).
- [ ] **Step 2:** `cargo test -p agent-desk-app ui_kit::` → FAIL.
- [ ] **Step 3: Implement `ui_kit.rs`** theo bảng metric spec 4.4 (hover dùng alpha phủ từ `text_primary`/`bg_raised` qua `rgba()`/`opaque_over`; ID kebab-case ổn định).
- [ ] **Step 4:** `cargo test -p agent-desk-app ui_kit::` PASS; `cargo clippy -p agent-desk-app --all-targets` sạch.
- [ ] **Step 5: Commit** `feat(app): add UI kit widgets and pure layout helpers on theme tokens`.

### Task 4: `shell_layout.rs` — Kích thước cột + persistence

**Files:**
- Create: `crates/app/src/shell_layout.rs`
- Modify: `crates/app/src/main.rs` (`mod shell_layout;`)
- Test: trong `shell_layout.rs`

**Interfaces:**
- Produces (spec 4.5):
  - `pub const SIDEBAR_DEFAULT_WIDTH: f32 = 272.0`, `SIDEBAR_MIN_WIDTH = 200.0`, `SIDEBAR_MAX_WIDTH = 460.0`, `INBOX_DEFAULT_WIDTH = 348.0`, `INBOX_MIN_WIDTH = 240.0`, `INBOX_MAX_WIDTH = 560.0`, `HANDLE_WIDTH = 6.0`, `MIN_CHAT_WIDTH = 360.0`, `WINDOW_MIN_WIDTH = 880.0`, `WINDOW_MIN_HEIGHT = 560.0`, `TITLEBAR_BAND_HEIGHT = 38.0`, `TRAFFIC_LIGHT_RESERVED_WIDTH = 84.0`.
  - `pub enum SidebarSection { Projects, Status, Labels }` (+ `fn index(self) -> usize`).
  - `pub struct ShellLayout { pub sidebar_width: f32, pub inbox_width: f32, pub collapsed_sections: [bool; 3] }` (`Default` = 272/348/false×3).
  - `pub enum ResizeColumn { Sidebar, Inbox }`, `pub struct ColumnResizeDrag { pub column: ResizeColumn, pub start_x: f32, pub start_width: f32 }`.
  - `impl ShellLayout`: `clamp_sidebar_width(f32)->f32`, `clamp_inbox_width(f32)->f32` (NaN→default), `effective_widths(&self, window_w: f32) -> (f32, f32, f32)` (sidebar thu gọn → sidebar_w=0, chat_w=max(0, w−inbox−6); ngược lại chat_w=max(0, w−sb−ib−12), co inbox tới min trước rồi sidebar), `apply_resize_drag(&self, drag, current_x) -> ShellLayout`, `reset_width(&mut self, ResizeColumn)`, `is_section_collapsed`/`toggle_section(SidebarSection)`.
  - Free fns thống nhất chữ ký với theme/appearance: `pub fn load_shell_layout(store: Option<&SettingsStore>) -> ShellLayout`, `pub fn save_shell_layout(store: Option<&SettingsStore>, layout: &ShellLayout) -> Result<(), String>` — khoá `"desktop_shell_layout_v1"`, JSON schema 1 (kẹp biên, sanitize mảng collapsed sai độ dài → mặc định).
- Consumes: `SettingsStore`.

- [ ] **Step 1: Viết test đỏ** theo spec 4.9: `defaults_match_design` (1280 → (272,348,648)), `clamp_enforces_min_max_and_rejects_nan`, `effective_widths_shrinks_inbox_then_sidebar_to_keep_chat_min`, `resize_drag_delta_and_clamp_for_both_columns` (Inbox: start + (x−start_x), kẹp), `double_click_resets_width_to_default`, `shell_layout_load_save_roundtrip_and_sanitizes_invalid_json`, `collapsed_sections_toggle_and_persist`.
- [ ] **Step 2:** `cargo test -p agent-desk-app shell_layout::` → FAIL.
- [ ] **Step 3: Implement `shell_layout.rs`** theo spec 4.5.
- [ ] **Step 4:** PASS + fmt/clippy sạch.
- [ ] **Step 5: Commit** `feat(app): add resizable 3-column shell layout state with persistence`.

### Task 5: `sidebar_view.rs` — Helper thuần + `ProjectAppearance`

**Files:**
- Create: `crates/app/src/sidebar_view.rs` (Task này chỉ phần pure/data; `impl AgentDeskView` render thêm ở Task 9)
- Modify: `crates/app/src/main.rs` (`mod sidebar_view;`)
- Test: trong `sidebar_view.rs`

**Interfaces:**
- Produces:
  - `pub struct ProjectAppearance { pub colors: HashMap<String, String>, pub icons: HashMap<String, String> }` (`Default` rỗng); `normalize_project_key(&str) -> String` (trim + lowercase); `pub fn load_project_appearance(store: Option<&SettingsStore>) -> ProjectAppearance`, `pub fn save_project_appearance(store: Option<&SettingsStore>, app: &ProjectAppearance) -> Result<(), String>` — khoá `"desktop_project_appearance_v1"`, chỉ nhận 8 màu label hợp lệ + 16 icon hợp lệ, còn lại bỏ.
  - `pub enum SettingsIndicator { None, Active, Danger }` + `pub fn settings_indicator(server_running: bool, server_failed: bool, keep_awake: bool, auto_approve_global: bool, tunnel_running: bool) -> SettingsIndicator` (Failed→Danger; keep_awake||auto_approve||tunnel→Active; else None).
  - `pub enum ProjectMenuItem` (các biến thể đủ cho spec 4.6.4: `Action`, `Divider`, `ColorRow`, `IconGrid`, `Note`) + `pub fn project_menu_model(has_workspace: bool, has_editor: bool, has_project_id: bool, auto_approve_enabled: bool) -> Vec<ProjectMenuItem>` — ẩn Open in Editor/Finder khi không workspace, ẩn Groups… khi không project id, Auto-Approve kèm cờ check.
  - `pub struct LifecycleMeta { pub label: &'static str, pub icon: IconName, pub color_key: LifecycleColor }` + `pub fn lifecycle_meta_en(state: SessionLifecycleState) -> LifecycleMeta` (Active/On Hold/Complete/Dropped → `circle_dot`/`pause_circle`/`check_circle`/`x_circle` + 4 token lifecycle; `LifecycleColor` enum map sang field `ThemeTokens` tương ứng).
  - `pub fn footer_node_label(node_name: &str, port: u16) -> String` (node rỗng→`Local`, format `name:port`).
  - `pub fn project_icon_name(appearance: &ProjectAppearance, project_name: &str) -> IconName` + `pub fn project_color_name(...) -> Option<&'static str>` (tra bảng 8 màu label hiện có `label_color_rgb` — giữ helper cũ ở `view.rs`, hàm này chỉ trả key).
- Consumes: `SessionLifecycleState` (từ `agent_desk_core`/`state.rs` re-export — kiểm tra import path thực tế), `IconName`, `SettingsStore`.

- [ ] **Step 1: Viết test đỏ**: `settings_indicator_reports_danger_active_none` (4 nhánh), `project_menu_model_hides_editor_and_finder_without_workspace_and_shows_check_when_auto_approve_on`, `project_appearance_normalizes_keys_and_ignores_invalid_colors_icons` + roundtrip store (tempdir), `lifecycle_meta_en_maps_all_four_states_to_icons_and_tokens`, `footer_node_label_defaults_local`.
- [ ] **Step 2:** `cargo test -p agent-desk-app sidebar_view::` → FAIL.
- [ ] **Step 3: Implement các helper + data trong `sidebar_view.rs`.**
- [ ] **Step 4:** PASS + fmt/clippy.
- [ ] **Step 5: Commit** `feat(app): add sidebar pure helpers, project appearance persistence, and menu models`.

### Task 6: `state.rs` — Theme/layout/appearance fields + Recently finished & status filter

**Files:**
- Modify: `crates/app/src/state.rs` (WorkspaceState fields ~573–658, `empty_with` ~679, `ActiveModal` enum ~252, filter fns ~1315/1477/1627/1899–1978)
- Test: trong `state.rs`

**Interfaces:**
- Produces (Task 9 dùng):
  - `WorkspaceState` thêm `pub theme: ThemeSelection`, `pub shell_layout: ShellLayout`, `pub project_appearance: ProjectAppearance`, `pub finished_only: bool` (default trong `empty_with`).
  - `pub enum SessionStatusFilter { All, Running, RecentlyFinished }` + `pub fn status_filter(&self) -> SessionStatusFilter`, `pub fn set_status_filter(&mut self, SessionStatusFilter)` (đặt `only_active`/`finished_only` loại trừ nhau + `select_default_session()`).
  - `pub const RECENTLY_FINISHED_WINDOW_MS: i64 = 600_000`, `RECENTLY_FINISHED_CLOCK_SKEW_MS: i64 = 60_000`, `pub fn is_recently_finished_session(sess: &Session, now_ms: i64) -> bool` (free fn hoặc method — chọn method trên `WorkspaceState` nếu cần snapshot, nhưng spec định nghĩa trên `&Session` → để free fn `pub fn`), `pub fn recently_finished_count(&self, now_ms: i64) -> usize`, `pub fn running_session_count(&self) -> usize`.
  - `filtered_sessions` giữ chữ ký cũ `(&self)`; thêm `pub fn filtered_sessions_at(&self, now_ms: i64) -> Vec<&Session>` chứa logic; `filtered_sessions()` gọi `_at(now_epoch_ms())` với `fn now_epoch_ms()` private mới trong state.rs (mẫu `view.rs:861`). Điều kiện `finished_only` bỏ qua `only_active`, kết hợp các filter khác.
  - `toggle_finished_only(&mut self)` (bật → tắt `only_active`, và ngược lại trong `toggle_only_active`), `has_active_filters` thêm `|| finished_only`, `clear_filters` reset cả hai, mọi `select_*`/`select_*_from_spotlight` reset `finished_only = false`.
- Consumes: `crate::theme::ThemeSelection`, `crate::shell_layout::ShellLayout`, `crate::sidebar_view::ProjectAppearance`, `Session.last_completed_at_ms` (`models.rs:475`), `SessionStatus::Idle`, `is_status_active`/`effective_session_status` sẵn có.

- [ ] **Step 1: Viết test đỏ**: `recently_finished_window_boundaries` (599_999→true, 600_000→false, +60_000→true, +60_001→false, Running→false, thiếu ts→false), `status_filter_flags_are_mutually_exclusive_and_roundtrip`, `filtered_sessions_respects_recently_finished_and_other_filters`, `has_active_filters_and_clear_filters_cover_finished_only`.
- [ ] **Step 2:** `cargo test -p agent-desk-app state::` → FAIL.
- [ ] **Step 3: Implement** trong `state.rs`.
- [ ] **Step 4:** PASS toàn `state::` + `cargo test -p agent-desk-app` (test cũ không vỡ).
- [ ] **Step 5: Commit** `feat(app): add theme/layout/appearance state, Recently finished and status filters`.

### Task 7: Modal Settings — rename `ActiveModal::Settings`, `SettingsTab`, shell + dịch tiếng Anh

**Files:**
- Modify: `crates/app/src/state.rs` (`ActiveModal::RemoteAccess` → `Settings` ~279), `crates/app/src/remote_access_state.rs` (`RemoteAccessTab`→`SettingsTab { Appearance, RemoteAccess, Server }`, default `Appearance`; `RemoteAccessModalState.active_tab` kiểu mới; `parse_form_to_settings` và mọi message lỗi → tiếng Anh), `crates/app/src/remote_access_view.rs` (`render_remote_access_modal`→`render_settings_modal`, vỏ modal Settings tiêu đề **Settings** + nút `x` + 3 tab pill, dịch toàn bộ chuỗi sang tiếng Anh, restyle theo `ThemeTokens`), `crates/app/src/view.rs` (4 guard `ActiveModal::RemoteAccess` ~2558–2594, `render_active_modal` arm ~18126, call sites `open_remote_access_modal` ~3974/9589), `crates/app/src/main.rs` nếu có match.
- Test: `remote_access_state.rs` tests + compile toàn crate.

**Interfaces:**
- Produces:
  - `pub enum SettingsTab { Appearance, RemoteAccess, Server }` (ánh xạ Connect→RemoteAccess, Settings→Server; `SettingsTab::ALL` + `label()` → `"Appearance & General"`, `"Remote Access & QR"`, `"Server & Hooks"`).
  - `pub fn open_settings_modal(&mut self, tab: SettingsTab, window: &mut Window, cx: &mut Context<Self>)` trên `AgentDeskView` (trong `remote_access_view.rs`); `open_remote_access_modal(window, cx)` giữ chữ ký → gọi `open_settings_modal(SettingsTab::RemoteAccess, ...)`.
  - `ActiveModal::Settings` thay `RemoteAccess` ở mọi match.
- Consumes: `ThemeTokens` (qua `self.state.theme` → `theme::palette`), `ui_kit::toggle_switch`/`icon_button` cho tab Appearance (Task 8 dùng tiếp).

- [ ] **Step 1: Đổi tên + tab.** `RemoteAccessTab`→`SettingsTab` 3 biến thể; `ActiveModal::RemoteAccess`→`Settings`; cập nhật mọi match/guard; `open_settings_modal` mới + wrapper `open_remote_access_modal`. `cargo check -p agent-desk-app` sạch về match.
- [ ] **Step 2: Viết/cập nhật test đỏ** trong `remote_access_state.rs`: `settings_tab_defaults_and_labels_cover_three_tabs`; sửa test cũ assert chuỗi tiếng Việt → tiếng Anh.
- [ ] **Step 3: `render_settings_modal`** — vỏ modal: backdrop + card rộng ~720px (max 92% window), tiêu đề **Settings**, nút đóng `x`, 3 tab pill (active `accent_primary`), thân scroll ~70vh; nội dung tab `RemoteAccess`/`Server` = chuyển nguyên logic 2 tab cũ (QR, URL, PIN, cổng, roots, hooks...) chỉ restyle token + dịch chuỗi Anh; tab `Appearance` tạm render placeholder rỗng hợp lệ (Task 8 fill).
- [ ] **Step 4:** `cargo test -p agent-desk-app` PASS; `cargo clippy --workspace --all-targets -- -D warnings` sạch; `cargo fmt --all -- --check` sạch.
- [ ] **Step 5: Commit** `feat(app): unify Settings modal with Appearance/Remote/Server tabs in English`.

### Task 8: Tab `Appearance & General`

**Files:**
- Modify: `crates/app/src/remote_access_view.rs` (nội dung tab Appearance), `crates/app/src/view.rs` hoặc `remote_access_view.rs` (handlers `set_theme_mode`/`toggle_theme_mode`/`set_color_scheme`/`toggle_keep_awake`/`toggle_auto_approve` — `toggle_*` đã có sẵn ~3294/3338, chỉ thêm theme handlers + project appearance handlers nếu chưa có)
- Test: unit test helper render-model nếu tách; chủ yếu compile + smoke.

**Interfaces:**
- Consumes: `state.theme`, `theme::{palette, COLOR_SCHEME_META, ThemeMode, ColorSchemeId}`, `theme::{load_theme, save_theme}`, `ui_kit::{toggle_switch, icon_button}`, `settings_indicator` (Task 5), handlers `toggle_keep_awake(cx)`, `toggle_auto_approve(AutoApproveScope, Option<&str>, bool, cx)` sẵn có.
- Produces: `fn set_theme_mode(&mut self, mode: ThemeMode, cx)`, `fn toggle_theme_mode(&mut self, cx)`, `fn set_color_scheme(&mut self, scheme: ColorSchemeId, cx)` (sửa `state.theme`, `save_theme(self.settings_store.as_deref(), ...)`, lỗi→`eprintln!`, `cx.notify()`); `fn set_project_color(&mut self, name: &str, Option<String>, cx)`, `fn set_project_icon(&mut self, name: &str, String, cx)` (Task 9 menu dùng — có thể đặt ở đây hoặc Task 9; chọn Task 9 vì gắn `sidebar_view`).

- [ ] **Step 1: Tab Appearance UI** theo spec 4.7: mục **Theme** — segmented `Dark`/`Light` (binding `state.theme.mode`) + lưới 4×2 thẻ scheme từ `COLOR_SCHEME_META` (4 swatch theo mode hiện tại, `label` + `flavor_label`, thẻ chọn viền `accent_primary` + icon `check`); mục **General** — 2 `toggle_switch`: Keep Awake (`keep_awake_enabled`, click `toggle_keep_awake`), Global Auto-Approve (`state.auto_approve.global`, click `toggle_auto_approve(AutoApproveScope::Global, None, !enabled, cx)`).
- [ ] **Step 2:** `cargo test -p agent-desk-app` + clippy + fmt sạch.
- [ ] **Step 3: Commit** `feat(app): add Appearance & General settings tab with theme picker and switches`.

### Task 9: `view.rs` + `main.rs` — Root 3 cột, Sidebar mới, kéo cột, popover, titlebar

**Files:**
- Modify: `crates/app/src/view.rs` (root `Render` ~20185, `render_inbox` ~10057, `render_sidebar*` 9136–10056 xoá, `sidebar_filter_row`/`section_heading` 1198/1267 xoá, `on_root_key_down` ~4903, `on_root_mouse_move`/`on_root_mouse_up` ~20185, `AgentDeskView` fields + `new`), `crates/app/src/sidebar_view.rs` (`impl AgentDeskView` render methods), `crates/app/src/main.rs` (`WindowOptions` ~453), `crates/app/src/desktop_ux_view.rs` nếu cần hook collapse.
- Test: compile + test thuần đã có; smoke tay ở Task 10.

**Interfaces:**
- Consumes: tất cả task trước — `theme::palette`, `shell_layout::{ShellLayout, ColumnResizeDrag, ResizeColumn, effective_widths, ...}`, `ui_kit::*`, `sidebar_view` helpers, `state.{theme, shell_layout, project_appearance, finished_only, status_filter, set_status_filter, recently_finished_count, running_session_count}`, handlers sẵn có (`open_spotlight_modal`, `handle_open_workflows`, `open_extensions_view`, `open_pull_requests_view`, `handle_open_project_in_editor`, `handle_open_folder`, `open_project_manager_modal`, `open_group_manager_modal`, `open_label_manager_modal`, `open_shortcuts_modal`, `open_settings_modal`, `toggle_theme_mode`, `set_project_color/icon`, `close_active_modal`).
- Produces:
  - `AgentDeskView` fields mới: `sidebar_popover: Option<SidebarPopoverState>` (`struct SidebarPopoverState { project_name: String, position: Point<Pixels> }`), `column_drag: Option<ColumnResizeDrag>`.
  - `AgentDeskView::render` root: `let p = theme::palette(self.state.theme.scheme, self.state.theme.mode);` → `div().size_full().flex().flex_row().bg(p.bg_deep).text_color(p.text_primary)`; children theo spec 4.5 (Sidebar `w(sidebar_w)` + `border_r` `p.border_hairline` khi không thu gọn; `column_resize_handle` 6px; Inbox `w(inbox_w)` `bg(p.bg_session_list)`; handle; wrapper Cột 3 `flex_1 min_w(0) bg(p.bg_session_detail)`); overlay `sidebar_popover` trước modal/lightbox; popover đóng khi click overlay/Esc.
  - `render_sidebar(&self, cx) -> Div` trong `sidebar_view.rs` đúng thứ tự spec 4.6 (titlebar band 38px `window_control_area(WindowControlArea::Drag)` → header Agent Desk + ⚙️ có chấm `settings_indicator` → nav Search/All/Running/Recently finished → Projects/Status/Labels thu gọn → divider → Workflows/Extensions/Merge-PR → footer 1 dòng `node:port` + Shortcuts + theme toggle).
  - `render_inbox` đổi chữ ký nhận `inbox_width: f32` + `&ThemeTokens` cho container (nội dung giữ nguyên); khi `sidebar_collapsed` thêm titlebar band 38px `bg_deep` `padding_left(TRAFFIC_LIGHT_RESERVED_WIDTH)` drag area.
  - Drag: `on_mouse_down` handle (click_count≥2 → `reset_width` + `save_shell_layout`; else `column_drag = Some(...)`); `on_root_mouse_move` ưu tiên `column_drag` trước split-pane resize (`apply_resize_drag` + `cx.notify()`); `on_root_mouse_up`/`on_mouse_up_out` chốt + `save_shell_layout` + clear.
  - `Esc` trong `on_root_key_down`: `sidebar_popover.is_some()` → đóng + return (trước đóng modal).
  - `WindowOptions` main.rs: `titlebar: Some(TitlebarOptions { title: Some(app_info.name.into()), appears_transparent: true, traffic_light_position: Some(point(px(14.0), px(2.0))) })`, `window_min_size: Some(size(px(WINDOW_MIN_WIDTH), px(WINDOW_MIN_HEIGHT)))` — import `point`.
  - Load trong `AgentDeskView::new` (sau khi có `settings_store`, ~dòng 2764–2823): `state.theme = theme::load_theme(settings_store.as_deref());`, `state.shell_layout = shell_layout::load_shell_layout(settings_store.as_deref());`, `state.project_appearance = sidebar_view::load_project_appearance(settings_store.as_deref());`.
  - `render_inbox` có 3 call site (~20235/20238/20241) — cập nhật cả 3 khi đổi chữ ký.
  - Xoá `render_sidebar`, `render_sidebar_server_status`, `render_sidebar_header`, `render_sidebar_projects`, `render_sidebar_lifecycles`, `render_sidebar_labels`, `sidebar_filter_row`, `section_heading`; giữ `header_button`, `rgb_alpha`, `label_color_rgb`, `lifecycle_label`.

- [ ] **Step 1:** Implement `impl AgentDeskView` trong `sidebar_view.rs` (render + handlers popover/menu/theme) — file này được phép `use crate::view::AgentDeskView` (kiểm tra visibility `pub(crate)`/`pub`).
- [ ] **Step 2:** Sửa `view.rs`: fields, `new`, root render, `render_inbox` signature + call site, xoá sidebar cũ, mouse/key handlers, `render_active_modal` arm `Settings`.
- [ ] **Step 3:** `main.rs` WindowOptions + import.
- [ ] **Step 4:** `cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --bin agent-desk` → 0 error/0 warning.
- [ ] **Step 5: Commit** `feat(app): rebuild 3-column shell with resizable sidebar, new English sidebar, and Settings modal`.

### Task 10: Verification gate, roadmap, smoke test

**Files:**
- Modify: `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md` (đánh dấu Phần 1 UI xong / mở Phần 2), có thể thêm checklist kết quả smoke vào plan hoặc spec.

- [ ] **Step 1:** Chạy đủ cổng: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` (kèm `DEVELOPER_DIR`), xác nhận 0 error/0 warning.
- [ ] **Step 2:** Smoke test tay checklist spec 4.9 mục 1–8 (titlebar drag, thu gọn `Cmd+B`, kéo cột + double-click reset + persistence, 8 theme × 2 mode, footer `node:port`/`⌘`/sun-moon, menu `…` dự án, Recently finished, regression Chặng 0–5). Nếu titlebar không kéo được → phương án dự phòng spec 4.5 + ghi chú.
- [ ] **Step 3:** Cập nhật roadmap spec; commit `docs: mark UI Part 1 complete and open Part 2`.
