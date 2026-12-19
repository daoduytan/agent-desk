# Thiết kế Phần 1 — Nền Design System + Khung 3 cột & Sidebar

- **Ngày:** 2026-12-19
- **Repo đích:** `agent-desk-with-rust` (nhánh đề xuất `feat/ui-part1-design-system-sidebar`, tách từ `main` sau khi Chặng 5D-1 merge; không đụng thay đổi đang dang dở của `feat/stage5d1-voice-mobile-and-desktop-tts`)
- **Dự án tham chiếu:** `../agent-manager/web/src/{styles.css,themes.css,lib/theme.ts,lib/sessionLifecycle.ts,lib/sessions.ts,lib/projectColors.ts,lib/projectIcons.ts,components/DesktopSidebar.tsx,components/Icon.tsx}`
- **Phạm vi:** **Phần 1 / 5** của đợt làm mới giao diện desktop GPUI theo bản Go (đồng bộ **tiếng Anh**): nền Design System (Theme tokens, bộ icon SVG nhúng, UI kit), khung 3 cột phân tầng + kéo giãn cột, Sidebar (Cột 1) mới, và vỏ modal Settings thống nhất + tab Appearance & General.

---

## 1. Mục tiêu & Lý do (Intent & Why)

Sau Chặng 0–5, `crates/app` đã phủ gần đủ tính năng nhưng giao diện GPUI còn lệch bản Go và khó mở rộng:

- Màu sắc là hàng trăm hằng hex hardcode rải rác trong `view.rs` (~22.800 dòng) và các view khác; đổi giao diện hay thêm màn hình mới phải chép lại mã màu.
- Chưa có theme: không có 8 bảng màu Go, không Dark/Light toggle, không lưu lựa chọn vào `~/.agent-desk/state.db`.
- Sidebar đang trộn tiếng Việt, thiếu nhóm điều hướng đầu trang (Search / All sessions / Running sessions / Recently finished), footer chiếm nhiều dòng với nút chữ (`Tải lại`, `QR & Cài đặt`, `Giữ thức`, `Tự duyệt`, `Link`, `Copy`), và các hành động dự án bày sẵn thành hàng nút.
- Ba cột có bề rộng cố định (`240px` / `320px`), không kéo giãn được; nền 3 cột chưa phân tầng theo token; cửa sổ dùng thanh tiêu đề xám rời của macOS.
- Chưa có modal **Settings** thống nhất: Keep-Awake, Global Auto-Approve, Remote/QR và Server/Hooks nằm rải rác ở footer Sidebar và modal Remote Access.

**Phần 1** đặt nền móng dùng chung cho cả 4 phần sau (Inbox, Chat, Composer/Diff, Modals còn lại): token màu chuẩn theo Go, icon vector sắc nét, widget nguyên thủy (`sidebar_row`, `icon_button`, `popover_menu`, `toggle_switch`, `column_resize_handle`), khung 3 cột và Sidebar hoàn chỉnh bằng tiếng Anh, cùng modal Settings có tab chọn theme.

---

## 2. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 (Đã chọn):** Design System thuần `gpui 0.2.2`, tách module riêng + SVG nhúng qua `AssetSource` | Thêm các module `theme.rs`, `icons.rs`, `ui_kit.rs`, `shell_layout.rs`, `sidebar_view.rs` trong `crates/app`; giữ nguyên dependency hiện có; port bộ icon SVG từ `Icon.tsx` vào `crates/app/assets/icons/` và nhúng bằng `include_bytes!`. | Tự viết vài widget nhỏ (popover menu, toggle switch, thanh kéo cột), nhưng kiểm soát chuẩn từng pixel theo Go, không rủi ro breaking thay đổi trên ~1,8 MB code GPUI hiện có, state thuần dễ unit-test và tạo nền sạch cho Phần 2–5. |
| **Cách 2:** Nâng cấp GPUI lên bản mới hơn + kéo `gpui-component` | Dùng sẵn `Theme`, `Icon`, `Resizable`, `PopoverMenu`, `Switch` của hệ sinh thái Zed. | Phá vỡ tương thích `gpui 0.2.2` trên toàn bộ view hiện có (chat, composer, diff, split panes, workflows, gitforge, extensions); build nặng hơn; vẫn phải override style mặc định kiểu shadcn để giống bản Go. |
| **Cách 3:** Sửa màu trực tiếp trong `view.rs` + ký tự Unicode thay SVG | Thay hex tại chỗ, dùng ký tự `⚙`, `🔍`, `☀`, `🌙`, `⋯`. | Nhanh ở Phần 1 nhưng icon lệch nét/cỡ theo font hệ thống, `view.rs` tiếp tục phình to, không có nền dùng chung cho Phần 2–5. |

**Lựa chọn của bạn:** **Cách 1** — bám sát bản Go, giữ an toàn tuyệt đối cho toàn bộ tính năng đã chạy, không thêm crate ngoài.

---

## 3. Goals, Non-Goals & Anti-Goals

### Goals
- **Không thêm dependency:** giữ nguyên `Cargo.toml` workspace và `crates/app/Cargo.toml` (`gpui 0.2.2`, `serde`, `serde_json`, `agent-desk-core`, `agent-desk-server` đã có sẵn).
- **`theme.rs`:** đủ **8 bảng màu × 2 chế độ (Dark/Light) = 16 palette** đúng giá trị token từ `themes.css` + `styles.css`; lưu bền vào `state.db`; helper chuyển đổi theme/màu dùng chung.
- **`icons.rs` + `crates/app/assets/icons/*.svg`:** port bộ icon nét mảnh 24×24 (stroke 1.5, round) từ `Icon.tsx`; nhúng qua `AssetSource` tĩnh; render bằng `gpui::svg()` + `text_color`.
- **`ui_kit.rs`:** nguyên thủy giao diện dùng chung: `icon_button`, `sidebar_row`, `section_header`, `popover_menu`, `toggle_switch`, `column_resize_handle`, `kbd_chip`, `status_dot`; metric lấy theo CSS bản Go.
- **`shell_layout.rs`:** khung 3 cột nền phân tầng (`bg_deep` / `bg_session_list` / `bg_session_detail`) + viền hairline; Cột 1 kéo giãn `272px` mặc định (`200–460px`), Cột 2 `348px` mặc định (`240–560px`, double-click reset); lưu bền vào `state.db`; cửa sổ có kích thước tối thiểu.
- **`sidebar_view.rs`:** Sidebar mới bằng **tiếng Anh** đúng thứ tự bản Go: Header (`Agent Desk` + ⚙️ Settings có chấm báo) → nav đầu trang (`Search ⌘K`, `All sessions`, `Running sessions`, `Recently finished`) → 3 mục thu gọn được (`Projects` với `+` và menu `…` gồm Open in Editor / Open in Finder / Groups / Auto-Approve / Color & Icon / Hide; `Status` với icon màu theo vòng đời; `Labels` với chấm màu + `Manage`) → divider → `Workflows`, `Extensions`, `Merge / Pull Request` → footer đúng 1 dòng (dot + tên máy:cổng bên trái; nút Shortcuts `⌘` và Toggle Dark/Light bên phải).
- **Lọc `Recently finished`:** bổ sung bộ lọc thuần state (idle + `last_completed_at_ms` trong cửa sổ 10 phút, chịu sai lệch đồng hồ 60 giây) khớp Go.
- **Modal Settings thống nhất:** mở rộng modal Remote Access hiện tại thành **Settings** 3 tab: `Appearance & General` (chọn 8 bảng màu, toggle Dark/Light, switch Keep Awake, switch Global Auto-Approve), `Remote Access & QR`, `Server & Hooks`; toàn bộ chuỗi hiển thị trong modal chuyển sang tiếng Anh; mở từ nút ⚙️ (tab Appearance) hoặc từ tên máy:cổng ở footer (tab Remote Access).
- **Titlebar macOS hòa vào giao diện:** `TitlebarOptions { appears_transparent: true, traffic_light_position: Some(...) }`; đèn giao thông nằm trên dải trên cùng nền `bg_deep` của Sidebar (khi Sidebar thu gọn thì dải đầu Cột 2 chừa chỗ + nền `bg_deep` cho đèn).
- **Theme áp dụng ngay:** đổi bảng màu/chế độ cập nhật tức thì Sidebar, dải titlebar, nền vỏ 3 cột (chế độ Dark), thanh kéo cột, popover menu, modal Settings và footer. Ở chế độ Light Phần 1, nền Cột 2/Cột 3 giữ màu tối hiện tại để không xen nền sáng với nội dung Inbox/Chat còn tối (xem quy tắc `content_surfaces` mục 4.5).

### Non-Goals
- Không sửa `crates/core`, `crates/server`, `web/`; không đổi schema `~/.agent-manager/hub.db` (giữ read-only) hay định dạng bảng khác trong `~/.agent-desk/state.db`.
- Không làm lại nội dung bên trong Cột 2 (Inbox: header nút lọc, session card, nhóm, màu chữ nội bộ) và Cột 3 (Chat, Composer, Diff, Workflows, Extensions, GitForge, Voice, các modal khác) — việc đó thuộc Phần 2–5. Ở Phần 1 các phần này chỉ được bọc nền/viền/độ rộng mới; các chi tiết bên trong vẫn giữ màu/chuỗi hiện tại. **Hệ quả chấp nhận:** chế độ Light Phần 1 chỉ làm sáng Sidebar/dải titlebar/thanh kéo/Settings; Cột 2 & Cột 3 giữ nền tối hiện tại (`0x111113` / `0x09090b`), chữ mặc định gốc vẫn tối-trên-tối như hiện nay; Phần 2–3 sẽ chuyển nốt Cột 2/3 sang token và bỏ ngoại lệ.
- Không làm chế độ theme `System` (theo OS); chỉ `Dark`/`Light`.
- Không làm Tasks/Kanban, Error logs (không tồn tại trong app Rust); không thêm tính năng mới ngoài các hành động đã có.
- Không làm submenu chọn nhiều editor trong menu dự án; `Open in Editor` mở editor mặc định như nút `Editor` hiện tại.
- Không làm animation/chuyển cảnh phức tạp; không làm i18n đa ngôn ngữ.

### Anti-Goals
- Không hardcode mã màu hex mới trong code mới của Phần 1 (mọi màu lấy từ `ThemeTokens`).
- Không bắt app panic vì thiếu/hỏng dữ liệu theme/layout trong `state.db` (luôn fallback mặc định, log cảnh báo ra stderr).
- Không để popover menu dự án bị cắt bởi vùng cuộn của Sidebar hoặc nằm sau lớp modal.
- Không làm mất trạng thái kéo cột khi nhả chuột ngoài cửa sổ (luôn kết thúc drag ở `on_root_mouse_up` / `on_mouse_up_out` trong `desktop_ux_view.rs`).
- Không nuốt phím tắt khi người dùng đang gõ trong ô nhập liệu.

---

## 4. Thiết kế chi tiết

### 4.1. Cấu trúc module & file

**File mới (trong `crates/app/`):**

| File | Vai trò |
| :--- | :--- |
| `crates/app/src/theme.rs` | Enum `ColorSchemeId`, `ThemeMode`, `ThemeSelection`; struct `ThemeTokens` (62 token màu); bảng 16 palette; `palette(scheme, mode) -> &'static ThemeTokens`; load/save `state.db`; helper trộn màu (`opaque_over`). |
| `crates/app/src/icons.rs` | Enum `IconName`; `AgentDeskAssets` implement `gpui::AssetSource`; `icon(name, color, size) -> gpui::Svg`; bảng `include_bytes!` cho `assets/icons/*.svg`. |
| `crates/app/assets/icons/*.svg` | Bộ icon SVG 24×24 port từ `Icon.tsx` (stroke 1.5, round caps/joins, `currentColor`), ~45 file dùng trong Phần 1. |
| `crates/app/src/ui_kit.rs` | Nguyên thủy widget GPUI dùng token: `icon_button`, `sidebar_row`, `section_header`, `popover_menu`, `toggle_switch`, `column_resize_handle`, `kbd_chip`, `status_dot`; các struct dữ liệu menu/item thuần. |
| `crates/app/src/shell_layout.rs` | Hằng số kích thước cột; struct `ShellLayout` (width cột + trạng thái thu gọn mục), `ColumnResizeDrag`; hàm clamp/effective widths/drag; load/save `state.db`; `SidebarSection`. |
| `crates/app/src/sidebar_view.rs` | Render Sidebar (Cột 1) bằng token/ui_kit; mô hình menu dự án, dải titlebar, footer 1 dòng; helper thuần (footer model, settings indicator, lifecycle meta tiếng Anh, project menu model). |

**File sửa:**

| File | Thay đổi chính |
| :--- | :--- |
| `crates/app/src/main.rs` | Khai báo 5 module mới; `Application::new().with_assets(icons::AgentDeskAssets)`; `WindowOptions` trong suốt titlebar + `traffic_light_position` + `window_min_size`; import `point`. |
| `crates/app/src/state.rs` | Thêm `theme`, `shell_layout`, `project_appearance`, `finished_only`; enum `SessionStatusFilter`; helper lọc Recently finished; cập nhật `has_active_filters`, `clear_filters`, `filtered_sessions`, các `select_*_from_spotlight`. |
| `crates/app/src/view.rs` | Root render 3 cột theo token (nền Cột 2/3 theo `content_surfaces`), thanh kéo cột, overlay popover Sidebar; gọi Sidebar mới; xóa `render_sidebar*`, `sidebar_filter_row`, `section_heading` cũ; bọc/đổi nền Cột 2 & Cột 3; thay arm `ActiveModal::RemoteAccess` → `ActiveModal::Settings`; đóng popover khi `Esc`; handler đổi theme/project appearance; chỉnh tối thiểu header Inbox theo `status_filter()`. |
| `crates/app/src/desktop_ux_view.rs` | `on_root_mouse_move` / `on_root_mouse_up` (đang ở file này) ưu tiên xử lý `column_drag` trước split-pane drag; `compute_split_axis_span_px` nhận bề rộng sidebar/inbox hiệu lực thay cho hằng `SIDEBAR_WIDTH_PX`/`INBOX_WIDTH_PX` cũ (và trừ 2 gutter 6px); cập nhật call site + test split axis span (~dòng 2490). |
| `crates/app/src/remote_access_state.rs` | `RemoteAccessTab` → `SettingsTab { Appearance, RemoteAccess, Server }`; thêm tab Appearance mặc định; giữ nguyên `RemoteAccessModalState` (hoặc đổi tên thành `SettingsModalState` nếu đồng bộ gọn — quyết định khi triển khai, ưu tiên đổi tên rõ nghĩa). |
| `crates/app/src/remote_access_view.rs` | Đổi `render_remote_access_modal` thành `render_settings_modal`: vỏ modal Settings bằng token, 3 tab, nội dung tab Appearance & General mới; dịch toàn bộ chuỗi hiển thị sang tiếng Anh; thêm `open_settings_modal(tab, window, cx)`, giữ `open_remote_access_modal` làm wrapper mở tab RemoteAccess. |

Không đổi ranh giới crate trong `AGENTS.md`: toàn bộ mã mới nằm trong `crates/app`, không import `gpui` ở `core`/`server`.

---

### 4.2. Design tokens & bảng màu (`theme.rs`)

**Enum & metadata:**

- `ColorSchemeId` (`Copy, Clone, PartialEq, Eq, Debug`): `Default`, `Gruvbox`, `Catppuccin`, `RosePine`, `TokyoNight`, `Nord`, `Everforest`, `Solarized`; `ALL: [Self; 8]`; `as_id() -> &'static str` (`"default"`, `"gruvbox"`, `"catppuccin"`, `"rose-pine"`, `"tokyo-night"`, `"nord"`, `"everforest"`, `"solarized"`) và `from_id(&str) -> Option<Self>` (chấp nhận đúng id, không phân biệt hoa/thường sau khi trim).
- `ThemeMode`: `Dark`, `Light`; `#[default] Dark`.
- `ThemeSelection { pub scheme: ColorSchemeId, pub mode: ThemeMode }`, `Default = (Default, Dark)`; `toggle_mode()`, `set_scheme()`.
- Metadata cho UI chọn theme (`ColorSchemeMeta`): `id`, `label`, `dark: VariantMeta { flavor_label, swatches: [u32; 4] }`, `light: VariantMeta` — port nguyên từ `lib/theme.ts`:

| id | label | Dark flavor + 4 swatch | Light flavor + 4 swatch |
| :--- | :--- | :--- | :--- |
| `default` | Default | Slate · `#0e1015 #171a22 #60a5fa #f8fafc` | Slate · `#f4f5f7 #ffffff #2563eb #0f172a` |
| `gruvbox` | Gruvbox | Dark · `#282828 #32302f #fabd2f #ebdbb2` | Light · `#fbf1c7 #f2e5bc #b57614 #3c3836` |
| `catppuccin` | Catppuccin | Mocha · `#1e1e2e #242438 #cba6f7 #cdd6f4` | Latte · `#eff1f5 #ffffff #8839ef #4c4f69` |
| `rose-pine` | Rosé Pine | Main · `#191724 #1f1d2e #ebbcba #e0def4` | Dawn · `#faf4ed #fffaf3 #d7827e #575279` |
| `tokyo-night` | Tokyo Night | Night · `#1a1b26 #24283b #7aa2f7 #c0caf5` | Day · `#e1e2e7 #f0f1f5 #2e7de9 #3760bf` |
| `nord` | Nord | Polar Night · `#2e3440 #3b4252 #88c0d0 #eceff4` | Snow Storm · `#eceff4 #f8fafc #5e81ac #2e3440` |
| `everforest` | Everforest | Dark · `#2d353b #343f44 #a7c080 #d3c6aa` | Light · `#fdf6e3 #f4f0d9 #8da101 #5c6a72` |
| `solarized` | Solarized | Dark · `#002b36 #073642 #268bd2 #93a1a1` | Light · `#fdf6e3 #eee8d5 #268bd2 #586e75` |

**`ThemeTokens` — 62 token màu, nhóm theo CSS bản Go** (mọi giá trị chép từ `themes.css`; riêng `default` lấy từ block `:root` và `:root[data-theme="light"]` trong `styles.css`):

| Nhóm | Token Rust (`snake_case`) | Số lượng |
| :--- | :--- | :---: |
| Surfaces | `bg_deep`, `bg_page`, `bg_session_list`, `bg_session_hover`, `bg_session_detail`, `bg_card`, `bg_raised`, `bg_hover` | 8 |
| Borders | `border_hairline`, `border_strong`, `card_last_border`, `focus_ring` | 4 |
| Text | `text_primary`, `text_secondary`, `text_muted` | 3 |
| Primary buttons / chips | `btn_primary_bg`, `btn_primary_hover`, `btn_primary_ink`, `btn_primary_highlight`, `chip_active_count` | 5 |
| Accent | `accent_primary`, `accent_amber`, `accent_amber_ink`, `accent_amber_surface`, `accent_amber_hover`, `accent_amber_border`, `accent_amber_border_hover`, `option_check_ink` | 8 |
| Status positive | `status_positive`, `status_positive_ink`, `status_positive_surface`, `status_positive_hover`, `status_positive_border`, `status_positive_border_hover` | 6 |
| Status negative | `status_negative`, `status_negative_ink`, `status_negative_surface`, `status_negative_border` | 4 |
| Message user | `msg_user_bg`, `msg_user_border`, `msg_user_ink` | 3 |
| Code / Link | `code_inline_ink`, `link_ink`, `link_underline` | 3 |
| Diff | `diff_add_bg`, `diff_add_gutter_bg`, `diff_add_ink`, `diff_del_bg`, `diff_del_gutter_bg`, `diff_del_ink`, `diff_hunk_bg`, `diff_hunk_ink`, `diff_renamed_ink` | 9 |
| Menu | `menu_bg`, `menu_border`, `menu_hover_bg`, `menu_active_bg`, `menu_divider` | 5 |
| Lifecycle | `lifecycle_active_ink`, `lifecycle_on_hold_ink`, `lifecycle_complete_ink`, `lifecycle_dropped_ink` | 4 |

- **Kiểu lưu trữ:** mỗi bảng palette là một mảng hằng số hex 8 chữ số `0xRRGGBBAA` (hoặc 6 chữ số = alpha `FF`), dựng thành `ThemeTokens` có field `Rgba` một lần duy nhất qua `std::sync::LazyLock` → `palette(scheme, mode)` trả `&'static ThemeTokens` (không cấp phát mỗi frame). Alpha 0–1 lấy đúng từ `rgba(...)` trong CSS.
- **`menu_bg` cho theme dùng `color-mix(in srgb, var(--bg-card) 92%, var(--bg-raised))`:** tính sẵn giá trị sRGB pha trộn tương ứng (opaque) trong bảng palette. Với các theme light ghi đè `--menu-bg: rgba(card, 0.96)`, khi render popover dùng `opaque_over(p.menu_bg, p.bg_deep)` để nền đặc, tránh lộ nội dung phía sau (GPUI không có backdrop blur).
- **Token CSS chỉ dành cho web, không đưa vào `ThemeTokens` Phần 1:** `--select-chevron`, `--shadow-card`, `--shadow-popover`, `--font-sans`, `--font-mono`, `--scrollbar-*`, `--ease-*`. Modal/popover dùng viền `border_hairline`/`menu_border` + nền `bg_card`/`menu_bg`.
- **Quy tắc dùng:** code mới của Phần 1 chỉ lấy `let p = theme::palette(sel.scheme, sel.mode);` rồi dùng `p.bg_deep`, `p.text_muted`, ... Không thêm `rgb(0x...)` mới. Các hex cũ trong Inbox/Chat/Composer được giữ nguyên cho tới Phần 2–5.
- **Persistence:** bucket `"setting"`, khoá `"desktop_theme_v1"`, JSON `{"schema":1,"mode":"dark","color_scheme":"default"}`. `load_theme(store: Option<&SettingsStore>) -> ThemeSelection` (thiếu store/lỗi/JSON hỏng/id lạ → mặc định, có `eprintln!` cảnh báo khi lỗi đọc); `save_theme(store: Option<&SettingsStore>, sel: &ThemeSelection) -> Result<(), String>` (lỗi ghi không làm app dừng).

---

### 4.3. Icon SVG & `AssetSource` (`icons.rs`, `crates/app/assets/icons/`)

- **Định dạng file:** mỗi icon một file `<name>.svg` (tên kebab-case đúng như `Icon.tsx`), khung `viewBox="0 0 24 24"`, `fill="none"`, `stroke="currentColor"`, `stroke-width="1.5"`, `stroke-linecap="round"`, `stroke-linejoin="round"`, chép nguyên hình học JSX từ `ICON_SHAPES` (chuyển `strokeWidth`/`strokeLinecap` của React sang thuộc tính SVG). Ghi chú nguồn gốc Lucide (ISC) ở đầu `icons.rs`.
- **Cách GPUI 0.2.2 tô màu SVG (đã kiểm chứng trong mã nguồn crate):** `window.paint_svg` raster hoá SVG thành **alpha mask** rồi tô bằng `style.text.color`; màu viết trong file SVG không ảnh hưởng kết quả. Vì vậy chỉ cần một file/icon cho mọi theme và màu truyền qua `.text_color(color)`:
  ```rust
  pub fn icon(name: IconName, color: Rgba, size: Pixels) -> Svg {
      svg().path(name.asset_path()).w(size).h(size).text_color(color)
  }
  ```
- **`AgentDeskAssets`:** struct rỗng `pub struct AgentDeskAssets;` implement `gpui::AssetSource` (`'static + Send + Sync`):
  - `load("icons/<name>.svg")` → `Ok(Some(Cow::Borrowed(include_bytes!(...))))` qua bảng `match`; path lạ → `Ok(None)`.
  - `list("icons")` → danh sách `SharedString` của mọi icon (dùng cho test kiểm tra đủ file); thư mục khác → `Ok(vec![])`.
  - `main.rs`: `Application::new().with_assets(icons::AgentDeskAssets)`.
- **`IconName` enum danh sách Phần 1** (gồm cả các icon phục vụ hiển thị/chỉ báo trong Sidebar, menu dự án, lưới chọn icon dự án, lifecycle, modal Settings):
  - Điều hướng/Chrome: `terminal`, `settings`, `search`, `message_square`, `activity`, `clock`, `chevron_right`, `chevron_down`, `plus`, `more_horizontal`, `command`, `sun`, `moon`, `x`, `check`.
  - Công cụ: `workflow`, `blocks`, `git_pull_request`.
  - Menu dự án: `external_link`, `folder_open`, `layers`, `shield_check`, `trash`, `tag`, `image`.
  - Lifecycle: `circle_dot`, `pause_circle`, `check_circle`, `x_circle`.
  - Lưới icon dự án (16, đúng `PROJECT_ICON_ORDER`): `folder`, `code`, `terminal`, `globe`, `smartphone`, `database`, `server`, `package`, `bot`, `cpu`, `rocket`, `zap`, `layers`, `layout`, `git_branch`, `book`.
  - Modal Settings: `copy`, `link`, `bell`, `refresh_cw`, `alert_triangle`, `download`, `globe`, `smartphone`, `server`, `check`.
  - Icon mới cho Phần 2–5 sẽ thêm vào cùng enum/file theo đúng mẫu; không cần port trước các icon chưa dùng.

---

### 4.4. UI Kit (`ui_kit.rs`)

Tất cả widget nhận `&ThemeTokens` (hoặc `Rgba` màu đã lấy từ token) để không gọi lại theme rải rác; metric bám CSS bản Go. ID phần tử đặt theo tên ổn định (kebab-case) để dễ debug.

| Nguyên thủy | Metric & màu token | Ghi chú tương tác |
| :--- | :--- | :--- |
| `status_dot(color, size)` | Hình tròn `rounded_full`; 7px cho footer, 6px cho chấm báo ⚙️/nav, 8px cho dot label nhóm. | Không tương tác. |
| `icon_button(id, IconName, size, active, p)` | `size` 32 (⚙️ header), 28 (footer, nút `…`, `+`), 22 (nút mục nhỏ); `rounded(8/6)`; nền trong suốt, hover phủ `text_primary` ~7% (dùng `opaque_over`/`rgba` từ token `text_primary` với alpha 0,07), icon đổi `text_muted` → `text_primary`; `active` dùng nền `text_primary` ~10% + `text_primary`. Icon 16px (14–15px cho nút nhỏ). | `cursor_pointer`; không có tooltip native → dùng `title` khái niệm trong code/ID; tooltip GPUI nếu cần để Phần 5. |
| `sidebar_row(id, icon, label, count, active, accent, p)` | `min-height 32px`, `px(10) py(4)`, `rounded(7px)`, gap 9px giữa icon–label; icon 16px `text_muted` (hover/active: `text_primary`; nếu `accent` lifecycle thì icon mang màu lifecycle); label 13px/18px, weight 450 → active 550, `text_secondary` → active `text_primary`; count 11.5px `text_muted` → active `text_secondary`, tabular; nền hover phủ `text_primary` 5%, active 10% (`sidebar_row_bg` thuần, test được). | `truncate` label; count `flex_shrink_0`; trailing tuỳ chọn (dot, kbd chip, nút `…`). |
| `section_header(id, label, collapsed, meta, action, p)` | Nhãn 11px weight 500 `text_muted`; chevron 14px (`chevron_right` khi thu gọn, `chevron_down` khi mở); nút action chữ 11px (`Manage`/`Clear`) hoặc `icon_button` 22px (`+`); chiều cao ~28px, lề trái 10px. | Click phần nhãn để thu gọn/mở; action tách listener (`cx.stop_propagation()` nếu cần). |
| `kbd_chip(label, p)` | 11px `text_muted`, nền phủ `bg_raised`, viền `border_hairline`, `rounded(4px)`, `px(5) py(1)`. | Dùng cho `⌘K`. |
| `popover_menu` | Overlay ở root `.absolute()` tại `(x, y)` từ click; rộng 254px; nền `opaque_over(menu_bg, bg_deep)`; viền 1px `menu_border`; `rounded(10px)`; `p(4px)`; item cao 30px `px(8)` gap 8px, icon 15px `text_muted`, chữ 12.5px `text_secondary`; hover nền `menu_hover_bg` + chữ `text_primary`; item nguy hiểm chữ `status_negative_ink`; divider 1px `menu_divider`; item bật có `check` bên phải; nhóm ghi chú tiêu đề 11px `text_muted`. | Vị trí clamp trong `window.viewport_size()` (cách mép ≥ 8px, ước lượng chiều cao menu để lật lên nếu tràn đáy). Đóng khi click lớp phủ trong suốt toàn cửa sổ bên dưới, `Esc`, hoặc chọn item. Chỉ 1 popover Sidebar mở tại một thời điểm. |
| `toggle_switch(id, checked, p)` | Track 36×20 `rounded_full`, bật `status_positive`, tắt `bg_hover`; knob 16px tròn, bật `btn_primary_ink` (hoặc `bg_page`), tắt `text_muted`/`bg_raised`; vị trí knob trái 2px / phải 2px. | Click đổi trạng thái; dùng trong Settings (Keep Awake, Global Auto-Approve). |
| `column_resize_handle(id, active, p)` | Rộng 6px, cao full; hover/drag tô vạch giữa 1px `focus_ring` (rảnh), nghỉ `border_hairline`; con trỏ kéo ngang. | `on_mouse_down` bắt đầu drag (hoặc reset nếu `click_count == 2`); là nửa trái/phải của gutter 6px giữa các cột. |
| `form_row` / `segmented_control` (nhẹ, nội bộ modal) | Nhãn + mô tả 12px `text_secondary`/`text_muted`; segmented Dark/Light dùng nền `bg_raised`, viền `border_hairline`, mục chọn nền `btn_primary_bg` chữ `btn_primary_ink`. | Dùng cho tab Appearance; giữ trong `remote_access_view.rs`/ui_kit nếu tái dùng. |

- **Hàm thuần tách khỏi render:** ví dụ `sidebar_row_bg(active, hovered, p) -> Rgba`, `clamp_menu_position(anchor, window_size, menu_size) -> (f32, f32)` đặt trong `ui_kit.rs` để unit-test không cần GPU.

---

### 4.5. Khung 3 cột, kéo giãn & titlebar (`shell_layout.rs`, `view.rs`, `main.rs`)

**Hằng số:**

- `SIDEBAR_DEFAULT_WIDTH = 272.0`, `SIDEBAR_MIN_WIDTH = 200.0`, `SIDEBAR_MAX_WIDTH = 460.0`
- `INBOX_DEFAULT_WIDTH = 348.0`, `INBOX_MIN_WIDTH = 240.0`, `INBOX_MAX_WIDTH = 560.0`
- `HANDLE_WIDTH = 6.0` (2 gutter giữa 3 cột = 12px), `MIN_CHAT_WIDTH = 360.0`
- `WINDOW_MIN_WIDTH = 880.0`, `WINDOW_MIN_HEIGHT = 560.0` (đủ chỗ `200 + 240 + 12 + 360 = 812 < 880`)
- `TITLEBAR_BAND_HEIGHT = 38.0`; `TRAFFIC_LIGHT_RESERVED_WIDTH = 84.0` (khi Sidebar thu gọn)

**State & hàm thuần:**

```rust
pub enum SidebarSection { Projects, Status, Labels }

pub struct ShellLayout {
    pub sidebar_width: f32,   // 272 mặc định
    pub inbox_width: f32,     // 348 mặc định
    pub collapsed_sections: [bool; 3], // false = mở
}

pub enum ResizeColumn { Sidebar, Inbox }
pub struct ColumnResizeDrag {
    pub column: ResizeColumn,
    pub start_x: f32,
    pub start_width: f32,
}
```

- `clamp_sidebar_width(f32) -> f32`, `clamp_inbox_width(f32) -> f32` (kẹp biên, xử lý NaN → mặc định).
- `effective_widths(layout: &ShellLayout, window_w: f32) -> (f32, f32, f32)` trả `(sidebar_w, inbox_w, chat_w)`: kẹp preferred; đảm bảo `chat_w >= MIN_CHAT_WIDTH` bằng cách co `inbox_w` trước (tới `INBOX_MIN_WIDTH`), rồi co `sidebar_w` (tới `SIDEBAR_MIN_WIDTH`); `chat_w = max(0, window_w - sidebar_w - inbox_w - 12)`. Khi Sidebar thu gọn: `sidebar_w = 0`, `chat_w = max(0, window_w - inbox_w - 6)`.
- `column3_width(layout: &ShellLayout, window_w: f32, sidebar_collapsed: bool) -> f32` trả `chat_w` từ `effective_widths` (dùng chung cho Cột 3 và `compute_split_axis_span_px` của split pane, thay cho hằng 240/320 cũ).
- `resize_drag(layout, drag, current_x) -> ShellLayout` (Sidebar: `start_width + (current_x - start_x)`; Inbox: `start_width + (current_x - start_x)`; kẹp biên, giữ width đã lưu); handle Inbox nằm bên phải Cột 2 nên kéo sang phải tăng Cột 2.
- `on_handle_click(layout, column, click_count)`: `click_count >= 2` → trả width mặc định (`272`/`348`), ngược lại không đổi.
- **Persistence:** bucket `"setting"`, khoá `"desktop_shell_layout_v1"`, JSON `{"schema":1,"sidebar_width":272.0,"inbox_width":348.0,"collapsed_sections":{"projects":false,"status":false,"labels":false}}`. `load_shell_layout(store) -> ShellLayout` sanitize (hữu hạn, kẹp biên, thiếu field → mặc định); `save_shell_layout(store, &layout) -> Result<(), String>`.

**Bố cục render root (`AgentDeskView::render`):**

```
root (bg_deep, text_primary, size_full, relative, flex_row)
 ├─ [nếu !sidebar_collapsed] Sidebar (w = sidebar_w, bg_deep, border_r hairline)
 ├─ [nếu !sidebar_collapsed] column_resize_handle(Sidebar)   // 6px
 ├─ Inbox (w = inbox_w, bg_session_list, border_r hairline)  // render_inbox nhận width + palette
 ├─ column_resize_handle(Inbox)                              // 6px
 └─ Wrapper Cột 3 (flex_1, min_w(0), h_full, bg_session_detail, flex_col) ─ chat/workflows/prs/extensions/split grid
 [overlay popover Sidebar nếu mở] [modal nếu có] [image lightbox nếu có]
```

- `render_inbox` đổi phần tử gốc `inbox_col` từ `.w(px(320.0)).bg(rgb(0x111113)).border_r_1().border_color(rgb(0x27272a))` sang tham số `inbox_width: f32` + màu từ `theme::content_surfaces(sel.mode, p)`: Dark → `p.bg_session_list` / `p.border_hairline`; Light → giữ `0x111113` / `0x27272a` (nền tối). Toàn bộ nội dung bên trong giữ nguyên.
- **Nền nội dung Cột 2/Cột 3 (`content_surfaces`, hàm thuần trong `theme.rs`, test được):**
  ```rust
  pub struct ContentSurfaces { pub root_bg: Rgba, pub col2_bg: Rgba, pub col2_border: Rgba, pub col3_bg: Rgba }
  pub fn content_surfaces(mode: ThemeMode, p: &'static ThemeTokens) -> ContentSurfaces
  ```
  - `ThemeMode::Dark`: `root_bg = p.bg_deep`, `col2_bg = p.bg_session_list`, `col2_border = p.border_hairline`, `col3_bg = p.bg_session_detail` (đổi palette Dark nào cũng đổi cả 3 cột).
  - `ThemeMode::Light`: `root_bg = col3_bg = rgb(0x09090b)`, `col2_bg = rgb(0x111113)`, `col2_border = rgb(0x27272a)` (giữ khối nội dung tối như hiện tại; Sidebar/dải titlebar/thanh kéo/popover/Settings vẫn dùng token sáng).
  - Root giữ `.text_color(rgb(0xf4f4f5))` (mặc định chữ tối-nền cho nội dung chưa chuyển); Sidebar, popover và modal Settings tự đặt `text_color` theo token nên không bị ảnh hưởng.
- Sidebar cũ dùng `.w(px(240.0)).bg(rgb(0x18181b))` được thay hoàn toàn bằng `sidebar_view`.
- **Drag tương tác:** `AgentDeskView` thêm field `column_drag: Option<ColumnResizeDrag>`. Trong `on_mouse_down` của handle: nếu `event.click_count >= 2` → reset width về mặc định + lưu `state.db`; nếu click 1 → lưu `ColumnResizeDrag`. `on_root_mouse_move` / `on_root_mouse_up` nằm ở `desktop_ux_view.rs` (không phải `view.rs`): khi đang có `column_drag` thì ưu tiên xử lý trước split-pane drag — tính `current_x` từ `MouseMoveEvent.position.x` → cập nhật `state.shell_layout` + `cx.notify()`; khi nhả chuột (`on_root_mouse_up`/`on_mouse_up_out` đều gọi hàm này) → chốt, lưu `state.db`, xoá drag, `cx.notify()`. Không bắt đầu drag mới khi đang có `column_drag`; khi `active_split_drag` đang chạy thì bỏ qua nhánh `column_drag` (hai drag loại trừ nhau).
- **Split pane Chặng 4E dùng bề rộng cột mới:** `desktop_ux_view.rs` đang hardcode `SIDEBAR_WIDTH_PX = 240.0`, `INBOX_WIDTH_PX = 320.0` trong `compute_split_axis_span_px` (test ~dòng 2490). Đổi hàm nhận `sidebar_w`/`inbox_w` hiệu lực (từ `shell_layout::effective_widths`, `sidebar_w = 0` khi thu gọn) và trừ 2 gutter 6px; call site (~dòng 1796) truyền từ `state.shell_layout` + viewport; cập nhật test span tương ứng. Không đổi hành vi kéo split pane ngoài phép tính span đúng theo cột mới.
- **Titlebar macOS:**
  - `WindowOptions`: `titlebar: Some(TitlebarOptions { title: Some(app_info.name.into()), appears_transparent: true, traffic_light_position: Some(point(px(14.0), px(2.0))) })`, `window_min_size: Some(size(px(880.0), px(560.0)))`. Ghi chú công thức GPUI 0.2.2: top của đèn = `titlebar_height - traffic_light_position.y - button_height` (≈28 − 2 − 14 = 12) → đèn canh giữa dải 38px; tinh chỉnh mắt thường khi chạy thử.
  - Sidebar render dải trên cùng cao `TITLEBAR_BAND_HEIGHT = 38px`, nền `bg_deep`, `window_control_area(WindowControlArea::Drag)` để kéo cửa sổ. Header `Agent Desk + ⚙️` nằm ngay dưới dải này (đèn giao thông trùng nền `bg_deep` của Sidebar, không có thanh xám OS).
  - Khi Sidebar thu gọn (`sidebar_collapsed`): đầu Cột 2 (Inbox) thêm dải trên cao `TITLEBAR_BAND_HEIGHT`, nền `bg_deep`, `padding_left(TRAFFIC_LIGHT_RESERVED_WIDTH)`, `window_control_area(Drag)` để đèn giao thông và vùng kéo cửa sổ không đè lên nút lọc Inbox.
  - **Rủi ro cần xác minh sớm khi code:** `gpui 0.2.2` trên macOS không cài đặt `on_hit_test_window_control` và `start_window_move` là no-op; nếu AppKit không tự cho kéo cửa sổ ở dải trong suốt, phương án dự phòng là bỏ `appears_transparent: true` (quay lại thanh tiêu đề native có tiêu đề "Agent Desk") nhưng vẫn giữ nguyên bố cục, theme và Sidebar mới. Quyết định sau bước smoke test đầu tiên và ghi chú lại.

---

### 4.6. Sidebar mới (`sidebar_view.rs`) — toàn bộ tiếng Anh

Thứ tự từ trên xuống (đúng bản Go, đã lược các mục không tồn tại trong app Rust như Tasks / Error logs):

1. **Titlebar band** (38px, `bg_deep`, drag area) — như mục 4.5.
2. **Header** (`min-height 40px`, `px(12–16)`, `bg_deep`):
   - Trái: nút brand (icon `terminal` 16px trong ô 28×28 `rounded(8) bg_card border border_strong` + chữ **Agent Desk** 15px semibold `text_primary`) → click = xem tất cả phiên (như `All sessions`).
   - Phải: `icon_button` ⚙️ (`settings`, 32×32) mở **Settings** (tab `Appearance & General`); có chấm báo 6px ở góc trên-phải theo `settings_indicator` (thuần, test được):
     - `Danger` (chấm `status_negative`): `server_status` là `Failed(_)`.
     - `Active` (chấm `status_positive`): `keep_awake_enabled` hoặc `state.auto_approve.global` hoặc `tunnel_state` đang `Running`.
     - `None`: còn lại.
     - Khi modal Settings đang mở, nút ⚙️ có nền active (`text_primary` 10%).
3. **Nav chính** (vùng cuộn dọc `flex_1 min_h(0) overflow_y_scroll`, padding ngang 10px):
   - `Search` — icon `search`, trailing `kbd_chip("⌘K")` → `open_spotlight_modal(window, cx)`.
   - `All sessions` — icon `message_square`, count = `state.snapshot.sessions.len()`; active khi `status_filter == All`, không có lọc project/group/lifecycle/label và `chat_view_mode == Chat`; click: về chế độ Chat (nếu đang ở Workflows/PR/Extensions), xoá mọi bộ lọc (project/group/lifecycle/label) + `status_filter = All` + `select_default_session`.
   - `Running sessions` — icon `activity`, count = số phiên có `effective_session_status` là `Running | WaitingPermission` (cùng định nghĩa với bộ lọc `only_active`, qua helper thuần `running_session_count(&self) -> usize`, test được); trailing dot màu `accent_amber` nếu có phiên `effective_session_status == WaitingPermission`, ngược lại `status_positive` khi count > 0; active khi `state.only_active` (xem `status_filter()`) và không có lọc project/group/lifecycle/label; click đặt `status_filter = Running` (tắt `finished_only`).
   - `Recently finished` — icon `clock`, count = số phiên có **`effective_session_status` là `Idle`** (để không trùng với Running khi còn turn/permission đang chạy) và `last_completed_at_ms = Some(ts)` thoả `ts <= now + 60_000` và `now - ts < 600_000`; active khi `state.finished_only` (xem `status_filter()`) và không có lọc project/group/lifecycle/label; click đặt `status_filter = RecentlyFinished`.
4. **Mục `Projects`** (thu gọn được, lưu `collapsed_sections.projects`):
   - Header: nút toggle (chevron + nhãn `Projects` + meta số dự án khi đang thu gọn) + `+` `icon_button` mở modal thêm dự án (`open_project_manager_modal(ProjectManagerTab::ImportLocal, window, cx)`).
   - Body: danh sách dự án (`state.project_entries()`), mỗi dòng:
     - Icon dự án (icon tuỳ chỉnh nếu có, mặc định `folder`), tô màu project color nếu có (8 màu label hiện có qua `label_color_rgb`) else `text_muted`.
     - Tên dự án + count; row active khi `selected_project` khớp.
     - Trailing `…` `icon_button` (`more_horizontal`) mở **project menu** (popover overlay ở root). Click `…` không chọn dòng (`cx.stop_propagation()`).
   - **Project menu** (rộng 254px, dựng từ hàm thuần `project_menu_model(project, editors, auto_approve, p) -> Vec<ProjectMenuItem>`):
     - `Open in Editor` (icon `external_link`) — chỉ có khi workspace path không rỗng và có editor khả dụng; gọi `handle_open_project_in_editor(ws, None, cx)` (editor mặc định).
     - `Open in Finder` (icon `folder_open`) — chỉ có khi workspace path không rỗng; gọi `handle_open_folder(ws, cx)`.
     - `Groups…` (icon `layers`) — mở `open_group_manager_modal(resolved_project_id, window, cx)` (nếu có project id; ẩn nếu không có).
     - `Auto-Approve` (icon `shield_check`, trailing `check` khi bật) — gọi `toggle_auto_approve(AutoApproveScope::Project, Some(project_name), !enabled, cx)`.
     - Divider.
     - `Color` — hàng 8 chấm màu (blue, red, purple, amber, green, teal, pink, slate) + `None` để xoá; chấm đang chọn có viền `accent_primary`; click lưu `project_appearance.colors`.
     - `Icon` — lưới 4×4 hoặc 8×2 gồm 16 icon dự án; icon đang chọn có nền/viền active; click lưu `project_appearance.icons`.
     - Divider.
     - `Hide` (icon `trash`, màu `status_negative_ink`) — giữ luồng hiện tại: mở Project Manager và đặt `project_manager.confirm_hide_project = Some(ProjectDeleteTarget { name, path, project_id })`.
   - Dưới dự án đang chọn: nhóm của dự án đó (giữ hành vi hiện tại): sub-header `Groups` + danh sách nhóm (dot `accent_primary`, tên, count, click chọn nhóm) hoặc dòng `No groups` khi rỗng. Bỏ sub-header cũ có nút `Quản lý` (đã gom vào menu `Groups…`).
5. **Mục `Status`** (thu gọn được, lưu `collapsed_sections.status`):
   - Header: chevron + `Status`; meta số lifecycle đang lọc khi thu gọn; nút chữ `Clear` (11px) khi `selected_lifecycle.is_some()` để bỏ lọc.
   - Body: 4 dòng theo thứ tự Active, On Hold, Complete, Dropped (meta thuần `lifecycle_meta_en`: label, `IconName`, token màu):
     - Active → `circle_dot`, `lifecycle_active_ink`
     - On Hold → `pause_circle`, `lifecycle_on_hold_ink`
     - Complete → `check_circle`, `lifecycle_complete_ink`
     - Dropped → `x_circle`, `lifecycle_dropped_ink`
     - Count từ `state.lifecycle_counts()`; active khi `selected_lifecycle == Some(lc)`; click `toggle_lifecycle(lc)` (qua `update_selection_and_notify`).
6. **Mục `Labels`** (thu gọn được, lưu `collapsed_sections.labels`; luôn hiển thị kể cả khi chưa có nhãn):
   - Header: chevron + `Labels` + nút chữ `Manage` → `open_label_manager_modal(window, cx)`.
   - Body: mỗi nhãn một dòng `sidebar_row` với dot màu `label_color_rgb(label.color)`, tên, count; active khi `selected_label_id` khớp; click `toggle_label(id)`. Rỗng → dòng mờ `No labels` 12px `text_muted`.
7. **Divider** 1px `border_hairline`, margin `10px 10px 6px`.
8. **Nhóm công cụ** (không tiêu đề):
   - `Workflows` — icon `workflow`, count = `state.active_workflow_runs_count()`, dot trạng thái giữ logic hiện tại nhưng đổi màu sang token (`text_muted` khi offline, `accent_amber` khi có checkpoint chờ, `status_positive` khi có run hoạt động); active khi `chat_view_mode == Workflows`; click `handle_open_workflows(WorkflowTab::Runs, None, window, cx)`.
   - `Extensions` — icon `blocks`, count = `extensions.total_badge_count()`, dot `accent_primary` khi count > 0; active khi `chat_view_mode == Extensions`; click `open_extensions_view(extensions.active_tab, false, cx)`.
   - `Merge / Pull Request` — icon `git_pull_request`, count = `gitforge.open_pr_count` (hiển thị `99+` nếu > 99); active khi `chat_view_mode == PullRequests`; click `open_pull_requests_view(true, cx)`.
9. **Footer 1 dòng** (`min-height 46px`, viền trên `border_hairline`, nền `bg_deep`, `px(12–16)`):
   - Trái (nút `flex_1 min_w(0)`, ID `sidebar-settings-node`): chấm 7px (server `Running` → `status_positive`; `Failed` → `accent_amber`; khác → `text_muted`) + nhãn `node:port` (lấy `node_name` từ live server settings, rỗng thì `Local`; cổng = cổng server đang chạy, mặc định `7420`; ví dụ `macbook:7420`) 12px `text_secondary` truncate; click mở **Settings** tại tab `Remote Access & QR`.
   - Phải: `icon_button` 28×28 `command` (Shortcuts) → `open_shortcuts_modal(ShortcutsModalTab::Help, window, cx)`; `icon_button` 28×28 đổi theme: đang `Dark` hiện icon `sun`, đang `Light` hiện icon `moon` (đúng bản Go) → `toggle_theme_mode(cx)` (đổi mode, lưu `state.db`, `cx.notify()`).

**Loại bỏ khỏi Sidebar cũ:** nút chữ `Tải lại` (đã có `Cmd+R`), nút thu gọn `«` (thu gọn vẫn bằng `Cmd+B` và nút `»` ở header Inbox hiện có), toàn bộ footer nhiều dòng (Copy URL, badge, Keep-Awake, Auto-Approve, `QR & Cài đặt`, `Link`), các hàng nút nhanh `Editor`/`Finder`/`Ẩn` dưới dự án đang chọn, các nút `+ Thêm`/`Quản lý`/`Quản lý` của Nhóm/Labels cũ (thay bằng `+`, `…`, `Manage`). Các hàm `render_sidebar*`, `sidebar_filter_row`, `section_heading` trong `view.rs` bị xoá khỏi `view.rs` (chuyển logic sang `sidebar_view.rs`). `header_button` giữ nguyên cho Inbox/Chat tới Phần 2–3.

**Project Appearance persistence:** `state.project_appearance { colors: HashMap<String, String>, icons: HashMap<String, String> }` (key = tên dự án chuẩn hoá `trim().to_lowercase()`); bucket `"setting"`, khoá `"desktop_project_appearance_v1"`, JSON `{"schema":1,"colors":{...},"icons":{...}}`; chỉ nhận màu trong 8 tên label và icon trong 16 tên hợp lệ, còn lại bỏ qua; icon mặc định `folder`; load/save tương tự theme (lỗi → cảnh báo, không panic).

---

### 4.7. Modal Settings thống nhất (`remote_access_state.rs`, `remote_access_view.rs`)

- **State:**
  - `SettingsTab { Appearance, RemoteAccess, Server }` (thay `RemoteAccessTab { Connect, Settings }`; có `#[default] Appearance` nếu dùng Default, nhưng khi mở từ đường dẫn cũ sẽ đặt tab tương ứng). Ánh xạ: `Connect` → `RemoteAccess`, `Settings` → `Server`.
  - `RemoteAccessModalState` giữ nguyên các field hiện có (`embed_token_in_qr`, `show_pin`, các draft, `saving`, `tunnel_busy`, `hooks_*`, `error`, `notice`, `port_restart_pending`), thêm/đổi `active_tab: SettingsTab`.
  - `ActiveModal::RemoteAccess` đổi tên thành `ActiveModal::Settings` (cập nhật mọi match trong `view.rs`, gồm 4 chỗ kiểm tra guard nhập PIN ở `view.rs:2551–2587`).
  - `open_settings_modal(&mut self, tab: SettingsTab, window: &mut Window, cx: &mut Context<Self>)`: lưu focus cũ (`capture_previous_focus`), đặt `state.remote_access.active_tab = tab`, `state.remote_access.error = None`, `state.remote_access.notice = None`, mở `ActiveModal::Settings`, focus root, `cx.notify()`.
  - `open_remote_access_modal` giữ chữ ký cũ, thân gọi `open_settings_modal(SettingsTab::RemoteAccess, window, cx)` để các call site hiện tại (chat header, v.v.) vẫn mở đúng tab QR.
- **Vỏ modal:** tiêu đề **Settings** + nút đóng `x`; hàng 3 tab pill (`Appearance & General`, `Remote Access & QR`, `Server & Hooks`); thân cuộn max-height ~70vh; rộng ~720px (tối đa ~92% cửa sổ); nền `bg_page`/`bg_card`, viền `border_strong`, chữ `text_primary`/`text_secondary`, pill active `accent_primary` + nền phủ accent — tất cả lấy từ `ThemeTokens` để đổi theme cập nhật ngay khi modal đang mở. Backdrop và phím `Esc` đóng modal giữ nguyên hành vi hiện có (`close_active_modal`).
- **Tab `Appearance & General` (mặc định khi mở từ ⚙️):**
  - Mục **Theme**: segmented `Dark` / `Light` (binding `state.theme.mode`) + lưới 4×2 thẻ bảng màu từ `ColorSchemeMeta`: mỗi thẻ hiển thị 4 ô màu swatch (theo mode đang chọn), tên `label`, phụ đề `flavor_label`; thẻ đang chọn có viền `accent_primary` + icon `check`. Click thẻ → `set_color_scheme(scheme, cx)` (cập nhật `state.theme.scheme`, lưu `state.db`, `cx.notify()`). Toggle Dark/Light → `set_theme_mode(mode, cx)`.
  - Mục **General**: hai dòng dùng `toggle_switch`:
    - `Keep Awake` — phụ đề `Keep this Mac awake while Agent Desk is running`; trạng thái `self.keep_awake_enabled`; click gọi `toggle_keep_awake(cx)` (đã có, cập nhật `keep_awake_enabled`, có thể có nhãn chờ nếu cần).
    - `Global Auto-Approve` — phụ đề `Auto-approve permission prompts for all projects`; trạng thái `state.auto_approve.global`; click gọi `toggle_auto_approve(AutoApproveScope::Global, None, !enabled, cx)` (đã có, tôn trọng `auto_approve_pending`).
- **Tab `Remote Access & QR`:** chuyển nguyên nội dung tab Connect hiện tại (QR, URL điện thoại, chọn endpoint, Copy, hiện/ẩn PIN, lưu cấu hình kết nối...). Chỉ đổi bề mặt/viền/nút theo token và dịch chuỗi tiếng Việt sang tiếng Anh.
- **Tab `Server & Hooks`:** chuyển nguyên nội dung tab Settings hiện tại (cổng, tên máy, roots, PIN, auto-start tunnel, cài/gỡ hooks Antigravity, thông báo khởi động lại server...). Đổi bề mặt theo token + dịch chuỗi sang tiếng Anh.
- **Ngôn ngữ:** toàn bộ chuỗi do `crates/app` sở hữu và hiển thị trong modal (tiêu đề tab, nhãn form, placeholder, nút, thông báo lỗi/thành công) chuyển sang tiếng Anh; các kiểm tra trong `remote_access_state.rs` (ví dụ `parse_form_to_settings` trả lỗi tiếng Việt) đổi thông điệp lỗi sang tiếng Anh; cập nhật test tương ứng nếu đang assert chuỗi cũ. Không đổi logic nghiệp vụ.
- **Ngoại lệ chuỗi lỗi từ `core`/`server`:** một số lỗi hiển thị trong field `error` đến từ `RemoteServerSettings::validate_and_normalize` (`crates/core/src/settings_store.rs:69+`), `crates/core/src/tunnel.rs:282,382,405` và `crates/server/src/runtime.rs:199,210...` (hiện là tiếng Việt). Phần 1 **không sửa** `core`/`server` cho việc này: giữ nguyên chuỗi lỗi hạ tầng đó (chấp nhận còn tiếng Việt ở thông báo lỗi validate/tunnel; ghi chú là nợ kỹ thuật cho phần sau). Các thông điệp lỗi do `crates/app` tạo (parse form, thiếu trường, kiểm tra phía UI, thành công/lưu cấu hình) đều tiếng Anh.
- **Chấm báo ⚙️** (mục 4.6) và hành vi bấm vào dòng node ở footer được nối với `open_settings_modal`.

---

### 4.8. State, lọc Recently finished & wiring (`state.rs`, `view.rs`, `main.rs`)

**`state.rs`:**

- Thêm vào `WorkspaceState`: `pub theme: ThemeSelection`, `pub shell_layout: ShellLayout`, `pub project_appearance: ProjectAppearance`, `pub finished_only: bool` (tất cả có `Default`; khởi tạo trong `WorkspaceState::new`/`Default` hiện có).
- Enum `SessionStatusFilter { All, Running, RecentlyFinished }` (thuần, dùng cho active state UI + test):
  - `pub fn status_filter(&self) -> SessionStatusFilter` (từ `only_active`/`finished_only`; bất biến: hai cờ không bao giờ cùng `true`).
  - `pub fn set_status_filter(&mut self, filter: SessionStatusFilter)` đặt 2 cờ tương ứng và gọi `select_default_session()`.
- Hàm thuần:
  - `pub const RECENTLY_FINISHED_WINDOW_MS: i64 = 10 * 60 * 1000;`
  - `pub const RECENTLY_FINISHED_CLOCK_SKEW_MS: i64 = 60 * 1000;`
  - `pub fn is_recently_finished_session(effective_status: SessionStatus, last_completed_at_ms: Option<i64>, now_ms: i64) -> bool`: `effective_status == SessionStatus::Idle` && `Some(ts)` && `ts <= now_ms + RECENTLY_FINISHED_CLOCK_SKEW_MS` && `now_ms - ts < RECENTLY_FINISHED_WINDOW_MS`.
  - `pub fn recently_finished_count(&self, now_ms: i64) -> usize`: đếm trên `snapshot.sessions` dùng `effective_session_status(sess)` + `is_recently_finished_session` (khớp chính xác với danh sách `finished_only`).
  - `pub fn running_session_count(&self) -> usize`: đếm trên `snapshot.sessions` dùng `is_status_active(self.effective_session_status(sess))` (cùng định nghĩa với nhánh `only_active` trong `filtered_sessions`).
- `filtered_sessions`: thêm điều kiện khi `finished_only` (chỉ giữ phiên thoả `is_recently_finished_session(self.effective_session_status(sess), sess.last_completed_at_ms, now_ms)` — thêm tham số `now_ms` hoặc dùng `now_epoch_ms` cạnh đó; giữ chữ ký các nơi gọi đồng bộ, ưu tiên biến thể nhận `now_ms` để test thuần). Khi `finished_only`, bỏ qua `only_active` (đã loại trừ lẫn nhau).
- `has_active_filters`: thêm `|| self.finished_only`.
- `clear_filters`: đặt cả `only_active = false`, `finished_only = false`.
- Các hàm `select_*_from_spotlight...` và `select_*` đang reset `only_active = false` cũng reset `finished_only = false`.
- Thụt lùi nhỏ về UI state: khi bật `Recently finished`, nếu phiên đang chọn không còn trong danh sách, `select_default_session()` chọn phiên đầu phù hợp hoặc bỏ chọn (hành vi sẵn có của `select_default_session`).
- Giữ các field/method cũ (`only_active`, `toggle_only_active`) để Inbox header hiện tại tiếp tục hoạt động; `toggle_only_active` khi bật sẽ tự tắt `finished_only`; thêm `toggle_finished_only` tương tự. Chỉnh tối thiểu header Inbox trong `render_inbox` (`view.rs:10067–10086`) theo `state.status_filter()`: pill `Tất cả` active khi `All`, click luôn `clear_filters()`/đặt `All` (kể cả khi đang `finished_only`); pill `Đang chạy` active khi `Running`, click đặt `Running`; khi `RecentlyFinished` cả hai pill tắt (nhãn tiếng Việt của header Inbox giữ nguyên tới Phần 2).

**`view.rs`:**

- Thêm field `sidebar_popover: Option<SidebarPopoverState>` (chứa tên dự án + `Point<Pixels>` neo popover) và `column_drag: Option<ColumnResizeDrag>` vào `AgentDeskView`; khởi tạo `None` trong `AgentDeskView::new`.
- Trong `AgentDeskView::new`, sau khi có `settings_store`: `state.theme = theme::load_theme(settings_store.as_deref());`, `state.shell_layout = shell_layout::load_shell_layout(settings_store.as_deref());`, `state.project_appearance = load_project_appearance(settings_store.as_deref());`.
- Handler mới:
  - `set_theme_mode(mode, cx)`, `toggle_theme_mode(cx)`, `set_color_scheme(scheme, cx)`: sửa `state.theme`, gọi `theme::save_theme(self.settings_store.as_deref(), &self.state.theme)` (lỗi → `eprintln!`), `cx.notify()`.
  - `set_project_color(project_name, Option<String>, cx)`, `set_project_icon(project_name, String, cx)`: cập nhật `state.project_appearance` + lưu `desktop_project_appearance_v1` + `cx.notify()`.
  - `open_settings_modal(tab, window, cx)` (xem 4.7), `open_sidebar_project_menu(project_name, position, cx)` / `close_sidebar_popover(cx)`.
- Root render: như mô tả 4.5; đọc `let p = theme::palette(self.state.theme.scheme, self.state.theme.mode);` một lần; Sidebar render gọi `self.render_sidebar(cx)` mới (nằm trong `sidebar_view.rs` impl `AgentDeskView`); chèn thanh kéo + wrapper nền Cột 2/3; render `sidebar_popover` overlay ở root (trước modal/lightbox) gồm lớp phủ trong suốt toàn cửa sổ bắt click để đóng + menu card.
- `on_root_key_down` (Esc): nếu `sidebar_popover.is_some()` → đóng popover và return (ưu tiên trước đóng modal như hiện tại). Các phím tắt khác giữ nguyên.
- `on_root_mouse_move` / `on_root_mouse_up` / `on_mouse_up_out` (handler ở `desktop_ux_view.rs`): bổ sung nhánh xử lý `column_drag` trước logic split-pane resize hiện có (không làm hỏng drag split panes của Chặng 4E); cập nhật `compute_split_axis_span_px` + call site (~1796) sang bề rộng hiệu lực.
- `render_active_modal`: arm `ActiveModal::Settings => ("settings-backdrop", self.render_settings_modal(cx))`; xoá nhánh `render_remote_access_modal` cũ (đổi tên hàm trong `remote_access_view.rs`).
- Xoá `render_sidebar`, `render_sidebar_server_status`, `render_sidebar_header`, `render_sidebar_projects`, `render_sidebar_lifecycles`, `render_sidebar_labels`, `sidebar_filter_row`, `section_heading` khỏi `view.rs`; giữ `header_button`, `rgb_alpha`, `label_color_rgb`, `lifecycle_label` (cho các màn hình cũ tới khi Phần 2–5 dọn).
- `render_inbox`: thêm tham số width + `ContentSurfaces` cho container ngoài; khi `sidebar_collapsed` thêm dải titlebar band đầu Cột 2 (cao 38px, nền `bg_deep`, padding trái 84px, drag area).
- Chú ý thứ tự `cx.notify()` và các listener `cx.listener(...)` giữ style hiện có.

**`main.rs`:**

- Khai báo module: `mod theme; mod icons; mod ui_kit; mod shell_layout; mod sidebar_view;` (giữ sắp xếp alphabet hiện có).
- `Application::new().with_assets(crate::icons::AgentDeskAssets).run(...)` (hoặc gọi `.with_assets` tại chỗ tạo `Application`, đúng vị trí dòng 335).
- `WindowOptions`: `appears_transparent: true`, `traffic_light_position: Some(point(px(14.0), px(2.0)))`, `window_min_size: Some(size(px(880.0), px(560.0)))`; import `point` từ `gpui`.

---

### 4.9. Kế hoạch kiểm thử (TDD — viết test đỏ trước)

**Unit test thuần (không GPU):**

- `theme.rs`:
  - `all_sixteen_palettes_exist_and_are_distinct` — 8 scheme × 2 mode, palette dark ≠ light cho từng scheme.
  - `default_palette_matches_go_design_tokens` — kiểm tra mẫu giá trị: `bg_deep = #08090c`, `bg_session_list = #13161e`, `accent_primary = #60a5fa`, `status_positive = #34d399` (dark) và `bg_deep = #ebedf2`, `text_primary = #0f172a`, `accent_primary = #2563eb` (light).
  - `gruvbox_and_catppuccin_light_tokens_match_go` — kiểm tra chéo một số token light của 2 bảng khác.
  - `alpha_tokens_preserve_alpha` — `border_hairline` của default dark có alpha ≈ 0.14; `focus_ring` ≈ 0.40.
  - `color_scheme_ids_roundtrip_and_normalize_unknown_to_default`.
  - `opaque_over_composites_alpha_over_background` — kết quả có alpha = 1.0 và trộn đúng.
  - `content_surfaces_dark_follows_palette_and_light_keeps_dark_content` — Dark dùng `bg_deep`/`bg_session_list`/`bg_session_detail`/`border_hairline`; Light trả `root=col3=0x09090b`, `col2=0x111113`, `col2_border=0x27272a` cho mọi palette.
  - `theme_selection_load_save_roundtrip_with_settings_store` (dùng thư mục tạm + `SettingsStore::open` như `split_layout.rs:1096`); JSON hỏng/id lạ/mode lạ → fallback mặc định; store `None` không panic.
  - `toggle_mode_flips_dark_light`.
- `icons.rs`:
  - `agent_desk_assets_loads_every_icon_name_and_lists_them` — với mọi `IconName`, `load(name.asset_path())` trả `Some(bytes)`, nội dung bắt đầu bằng `<svg` và chứa `viewBox="0 0 24 24"`; `list("icons")` chứa đủ tên; path lạ trả `None`; `list("other")` rỗng.
  - `icon_names_are_unique_and_kebab_case`.
- `shell_layout.rs`:
  - `defaults_match_design` — 272/348; `effective_widths` với cửa sổ 1280 trả đúng `(272, 348, 648)` (trừ 12px handles: `1280-272-348-12=648`).
  - `clamp_enforces_min_max_and_rejects_nan`.
  - `effective_widths_shrinks_inbox_then_sidebar_to_keep_chat_min` — ví dụ window 760 → inbox co tới 240 trước, rồi sidebar co nhưng không dưới 200; chat ≥ 360 nếu cửa sổ ≥ 812.
  - `resize_drag_delta_and_clamp_for_both_columns`.
  - `double_click_resets_width_to_default`.
  - `shell_layout_load_save_roundtrip_and_sanitizes_invalid_json` (kẹp biên, NaN, thiếu field, mảng collapsed sai độ dài → mặc định).
  - `collapsed_sections_toggle_and_persist`.
- `sidebar_view.rs` / `ui_kit.rs` (helper thuần):
  - `settings_indicator_reports_danger_active_none` — Failed → Danger; keep_awake/auto_approve/tunnel Running → Active; còn lại None.
  - `project_menu_model_hides_editor_and_finder_without_workspace_and_shows_check_when_auto_approve_on`.
  - `project_appearance_normalizes_keys_and_ignores_invalid_colors_icons` + roundtrip store.
  - `lifecycle_meta_en_maps_all_four_states_to_icons_and_tokens` (Active/On Hold/Complete/Dropped).
  - `clamp_menu_position_keeps_menu_inside_viewport`.
  - `sidebar_row_bg_active_hover_idle_distinct`.
- `desktop_ux_view.rs` (cùng `shell_layout.rs`):
  - `compute_split_axis_span_px_uses_effective_column_widths` — với viewport 1560, sidebar 272, inbox 348, 2 gutter → span Column = 1560−272−348−12 = 928 (thay vì 1000 theo 240/320 cũ); khi sidebar thu gọn → 1560−348−6 = 1206; cập nhật các assert cũ ~dòng 2490.
  - `column_drag_takes_priority_over_split_drag_and_finishes_on_cleanup` (kiểm tra helper thuần nếu tách được; tối thiểu test hàm `resize_drag` từ chối khi đang split drag).
- `state.rs`:
  - `recently_finished_window_boundaries` — ts = now − 599_999 → true; now − 600_000 → false; tương lai +60_000 → true; +60_001 → false; status effective Running/WaitingPermission → false; thiếu `last_completed_at_ms` → false.
  - `recently_finished_and_running_are_mutually_exclusive_with_effective_status` — phiên raw Idle có pending permission hoặc streaming turn phải được tính vào `running_session_count`, không vào `recently_finished_count`, và không xuất hiện trong `filtered_sessions` khi `finished_only`.
  - `running_session_count_matches_only_active_filter_results` — số đếm == `filtered_sessions().len()` khi chỉ bật `only_active`.
  - `status_filter_flags_are_mutually_exclusive_and_roundtrip` — `set_status_filter(Running/RecentlyFinished/All)`, `only_active`/`finished_only` đúng; `toggle_only_active` tắt `finished_only`; `toggle_finished_only` tắt `only_active`.
  - `filtered_sessions_respects_recently_finished_and_other_filters` — lọc finished kết hợp project/label/lifecycle; `clear_filters` reset cả hai cờ; `has_active_filters` true khi `finished_only`.
  - Cập nhật các test cũ bị ảnh hưởng bởi `clear_filters`/`has_active_filters` nếu cần.
- `remote_access_state.rs` / `remote_access_view.rs`:
  - Test mới: `settings_tab_defaults_and_labels_cover_three_tabs`; cập nhật các test cũ đổi tên `RemoteAccessTab` → `SettingsTab` và chuỗi lỗi tiếng Anh.
- Kiểm tra biên dịch: `cargo test --workspace` vẫn xanh; test cũ của `view.rs`/`state.rs` không phụ thuộc helper Sidebar cũ (nếu có test tham chiếu label cũ, cập nhật có chủ đích).

**Smoke test tay trên macOS (sau khi build):**

1. Mở app: cửa sổ hiện với đèn giao thông nằm trên dải `bg_deep` của Sidebar; kéo cửa sổ bằng dải trên được (nếu không, áp dụng phương án dự phòng 4.5).
2. Sidebar đúng thứ tự & tiếng Anh; phím `⌘K` mở Spotlight; `Cmd+B` thu gọn/mở lại Sidebar (khi thu gọn đèn giao thông không đè nút lọc Inbox).
3. Kéo thanh giữa Cột 1/Cột 2 trong giới hạn min–max; double-click reset về 272/348; khởi động lại app vẫn giữ bề rộng đã kéo.
4. ⚙️ mở Settings tab Appearance; đổi đủ 8 bảng màu × Dark/Light: ở Dark, nền vỏ 3 cột + Sidebar + modal + popover đổi theo palette; ở Light, Sidebar/dải titlebar/thanh kéo/Settings chuyển sáng còn Cột 2/3 giữ nền tối hiện tại (đúng ngoại lệ đã chốt); chấm báo ⚙️ bật khi Keep Awake/Global Auto-Approve được bật; khởi động lại vẫn giữ theme.
5. Footer 1 dòng: click `node:port` mở Settings tab Remote Access; nút `⌘` mở bảng phím tắt; nút sun/moon đổi Dark/Light và lưu bền.
6. Menu `…` của dự án mở đúng vị trí, không bị cắt; các hành động Open in Editor / Finder / Groups / Auto-Approve / Color & Icon / Hide hoạt động; click ra ngoài/Esc đóng menu.
7. `Recently finished` lọc đúng phiên idle vừa hoàn thành (trong 10 phút), hết hạn thì rời danh sách khi render lại; `All sessions` / `Running sessions` / `Recently finished` loại trừ nhau.
8. Redesign không làm hỏng các tính năng Chặng 0–5: chat, composer, diff, split panes (kéo thanh split pane vẫn hoạt động), workflows, extensions, gitforge, voice, remote access.

---

### 4.10. Rủi ro & giảm thiểu

| Rủi ro | Giảm thiểu |
| :--- | :--- |
| `gpui 0.2.2` trên macOS không hỗ trợ kéo cửa sổ ở dải titlebar trong suốt (`on_hit_test_window_control` no-op, `start_window_move` không override). | Kiểm tra ngay ở bước smoke test đầu; nếu không kéo được, quay lại `appears_transparent: false` (native titlebar) và ghi chú; không ảnh hưởng phần còn lại của thiết kế. |
| Đổi `ActiveModal::RemoteAccess` → `Settings` và `RemoteAccessTab` → `SettingsTab` sót chỗ. | Tìm toàn bộ `RemoteAccess`/`RemoteAccessTab` trước khi sửa; compiler bắt các match thiếu; chạy `cargo test --workspace`. |
| Theme mới ở Phần 1: Dark phủ vỏ 3 cột + Sidebar + Settings (nội dung Inbox/Chat vẫn màu cũ nên có thể lệch tông nhẹ); Light chỉ phủ Sidebar/titlebar/thanh kéo/Settings, Cột 2/3 giữ nền tối. | Đã ghi rõ Non-Goals + quy tắc `content_surfaces`; nội bộ Inbox/Chat chuyển dần ở Phần 2–3 rồi bỏ ngoại lệ Light; kiểm tra tương phản vỏ với từng palette. |
| Popover dự án bị cắt bởi vùng cuộn Sidebar hoặc nằm sau modal. | Render popover ở root overlay (ngoài vùng cuộn) với lớp phủ trong suốt; clamp trong viewport; đóng popover khi mở modal. |
| Kéo cột làm kẹt trạng thái khi nhả chuột ngoài cửa sổ. | Chốt drag trong cả `on_mouse_up` và `on_mouse_up_out` ở root; lưu `ShellLayout` một lần khi kết thúc. |
| Token chép sai so với `themes.css` (đặc biệt các palette ít dùng). | Test mẫu token cho default/gruvbox/catppuccin; khi port dùng script/đối chiếu trực tiếp `themes.css`; giữ nguyên tên biến CSS trong comment cạnh bảng palette. |
| Chuỗi tiếng Anh làm vỡ test cũ của modal Remote Access. | Gom toàn bộ thay đổi chuỗi vào một bước, chạy `cargo test --workspace` và cập nhật test có chủ đích. |
| Xung đột với thay đổi 5D-1 đang dang dở trên nhánh hiện tại. | Tạo nhánh/worktree `feat/ui-part1-design-system-sidebar` từ `main` sau khi 5D-1 merge (không commit đè lên thay đổi đang có). |

---

## 5. Cổng kiểm tra hoàn thành

Trong worktree/nhánh `feat/ui-part1-design-system-sidebar`:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```

- Cả 4 lệnh đạt **0 error, 0 warning** (trên macOS nếu `xcode-select` trỏ CommandLineTools thì đặt `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`; test socket/git/cargo cần timeout 60–120s và chạy lại với `BypassSandbox: true` nếu sandbox chặn).
- Chạy tay checklist mục 4.9 (đặc biệt mục 1, 3, 4, 6, 8).
- Cập nhật trạng thái Phần 1 trong `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md` khi hoàn thành.
- Không sửa `crates/core`, `crates/server`, `web/`, `../agent-manager`.

---

## 6. Tham chiếu

**Bản Go (`../agent-manager/web/src/`):**
- `styles.css`, `themes.css` — token màu 8 bảng × 2 chế độ; metric Sidebar (`.sidebar-row`, `.sidebar-head`, `.sidebar-foot`, `.btn-sidebar-settings`, `.btn-theme-toggle-sm`), cột desktop (`.app-workspace`, `.column-resize-handle`).
- `lib/theme.ts` — `COLOR_SCHEMES`, `ColorSchemeMeta`, `normalizeColorScheme`, `DEFAULT_COLOR_SCHEME`, `THEME_STORAGE_KEY`, `COLOR_SCHEME_STORAGE_KEY`.
- `lib/sessionLifecycle.ts` — `SESSION_LIFECYCLE_META` (label + icon + class màu).
- `lib/sessions.ts` — `RECENTLY_FINISHED_WINDOW_MS = 10 * 60 * 1000`, `RECENTLY_FINISHED_CLOCK_SKEW_MS = 60 * 1000`, `isRecentlyFinishedSession`.
- `lib/projectColors.ts`, `lib/projectIcons.ts` — màu dự án theo bảng màu label, `PROJECT_ICON_ORDER` (16 icon), nhãn icon.
- `components/DesktopSidebar.tsx` — cấu trúc Sidebar, header, nav, 3 section thu gọn, menu dự án, footer 1 dòng.
- `components/Icon.tsx` — bộ icon SVG 24×24, stroke 1.5, round.

**Codebase Rust hiện tại (`crates/app/src/`):**
- `view.rs` — `render_sidebar*` (dòng 8953–9900 cũ), `sidebar_filter_row`/`header_button`/`section_heading` (1160–1280), header Inbox (`render_inbox`, 10067–10086), root `Render for AgentDeskView` (20172), `render_active_modal` (~17874), các handler tái dùng: `toggle_keep_awake` (~3294), `toggle_auto_approve` (~3338), `open_spotlight_modal` (~3775), `open_label_manager_modal` (~4034), `open_group_manager_modal` (~4166), `handle_open_workflows`, `open_extensions_view`, `open_pull_requests_view`, `handle_open_project_in_editor`, `handle_open_folder`, `open_shortcuts_modal`.
- `desktop_ux_view.rs` — `SIDEBAR_WIDTH_PX`/`INBOX_WIDTH_PX` (33–34), `compute_split_axis_span_px` (54, dùng ở 1796, test 2490–2495), `on_root_mouse_move` (1524), `on_root_mouse_up` (1555).
- `state.rs` — `WorkspaceState` (~566), `ActiveModal` (~251), `filtered_sessions` (~1477), `has_active_filters` (~1306), `clear_filters` (~1973), `toggle_only_active` (~1962), `select_*_from_spotlight` (~1907–1938), `lifecycle_counts`, `label_counts`, `project_entries`.
- `remote_access_state.rs`, `remote_access_view.rs` — modal Remote Access & Server hiện tại (`render_remote_access_modal` ~441, `open_remote_access_modal` ~126).
- `main.rs` — `Application::new()` (~335), `WindowOptions`/`TitlebarOptions` (~452), `app_menus`, `app_keybindings`.
- `split_layout.rs:1096`, `shortcuts.rs:872` — mẫu test persistence `SettingsStore::open(dir.path().join("state.db"))` + `load_from_store`/`save_to_store` (bucket `"setting"`).
- `crates/core/src/settings_store.rs` — `SettingsStore::get_kv` / `set_kv`; `crates/core/src/models.rs` — `Session.last_completed_at_ms`, `EditorsSnapshot`, `Project`, `SessionGroup`, `SessionLabel`.
